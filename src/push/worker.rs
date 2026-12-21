use std::{sync::Arc, time::Duration};

use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use super::{
    AdminNotificationStore, AdminNotificationStoreError, PushSubscriptionStore,
    client::Push,
    delivery::{SendNotificationError, retry_delay, send_notification},
};

const MAX_NOTIFICATION_ATTEMPTS: i32 = 24;

pub async fn run_admin_notification_worker(
    data: impl AdminNotificationStore + PushSubscriptionStore,
    push: Arc<Push>,
    shutdown: CancellationToken,
) {
    let clock = push.clock().clone();
    while !shutdown.is_cancelled() {
        let owner = uuid::Uuid::now_v7().to_string();
        let span = tracing::debug_span!("push::worker_tick");
        let wait = async {
            let outcome = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return None,
                outcome = clock.timeout(
                    Duration::from_secs(60),
                    send_next_admin_notification(&data, &push, &owner),
                ) => outcome,
            };
            match outcome {
                Ok(Ok(true)) => None,
                Ok(Ok(false)) => Some(Duration::from_secs(10)),
                Ok(Err(error)) => {
                    tracing::error!(?error, "admin notification worker failed");
                    Some(Duration::from_secs(5))
                }
                Err(_) => {
                    tracing::error!("admin notification worker timed out");
                    Some(Duration::from_secs(5))
                }
            }
        }
        .instrument(span)
        .await;
        let Some(wait) = wait else {
            continue;
        };
        tokio::select! {
            _ = shutdown.cancelled() => return,
            () = clock.sleep(wait) => {}
        }
    }
}

pub async fn send_next_admin_notification(
    data: &(impl AdminNotificationStore + PushSubscriptionStore),
    push: &Push,
    owner: &str,
) -> Result<bool, AdminNotificationStoreError> {
    let Some(notification) = data.claim_admin_notification(owner).await? else {
        return Ok(false);
    };
    let span = tracing::info_span!(
        "push::deliver_admin_notification",
        notification.id = %notification.id,
        notification.attempt = notification.attempt_count,
    );

    async {
        let send = send_notification(
            data,
            push,
            &notification.id,
            &notification.title,
            &notification.body,
            &notification.path,
            &notification.delivered_endpoints,
        )
        .await;
        let is_recorded = match send {
            Ok(summary) if summary.retryable == 0 => {
                let failures = summary.rejected + summary.local_errors;
                let error = (failures > 0)
                    .then(|| format!("{failures} subscription(s) could not be delivered"));
                data.complete_admin_notification(&notification.id, owner, error.as_deref())
                    .await?
            }
            Ok(summary) if notification.attempt_count >= MAX_NOTIFICATION_ATTEMPTS => {
                let error = format!(
                    "stopped retrying after {} attempts ({} subscription send(s) still failed)",
                    notification.attempt_count, summary.retryable
                );
                data.fail_admin_notification(&notification.id, owner, &error)
                    .await?
            }
            Ok(summary) => {
                let delay = summary.retry_delay(notification.attempt_count);
                let error = format!("{} subscription send(s) need retry", summary.retryable);
                data.retry_admin_notification(
                    &notification.id,
                    owner,
                    delay as i64,
                    &error,
                    &summary.delivered,
                )
                .await?
            }
            Err(error @ (SendNotificationError::Invalid(_) | SendNotificationError::Encode(_))) => {
                let message = error.to_string();
                data.fail_admin_notification(&notification.id, owner, &message)
                    .await?
            }
            Err(error) if notification.attempt_count >= MAX_NOTIFICATION_ATTEMPTS => {
                let message = error.to_string();
                data.fail_admin_notification(&notification.id, owner, &message)
                    .await?
            }
            Err(error) => {
                let delay = retry_delay(notification.attempt_count);
                data.retry_admin_notification(
                    &notification.id,
                    owner,
                    delay as i64,
                    &error.to_string(),
                    &[],
                )
                .await?
            }
        };
        if !is_recorded {
            tracing::warn!("admin notification lease expired before status was recorded");
        }

        Ok::<(), AdminNotificationStoreError>(())
    }
    .instrument(span)
    .await?;
    Ok(true)
}
