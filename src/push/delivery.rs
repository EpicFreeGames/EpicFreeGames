use std::{collections::HashSet, sync::Arc};

use serde::Serialize;
use thiserror::Error;
use tokio::{sync::Semaphore, task::JoinSet};
use tracing::Instrument as _;

use super::{
    PushSubscriptionStore, PushSubscriptionStoreError,
    client::{Push, SendOutcome},
};

const SEND_CONCURRENCY: usize = 8;

#[derive(Debug, Serialize)]
struct Notification<'a> {
    title: &'a str,
    body: &'a str,
    #[serde(rename = "url")]
    path: &'a str,
    tag: String,
}

#[derive(Debug)]
pub struct SendSummary {
    pub retryable: usize,
    pub rejected: usize,
    pub local_errors: usize,
    pub delivered: Vec<String>,
    pub retry_after_seconds: Option<u64>,
    pub retry_without_delay: bool,
}

impl SendSummary {
    pub(super) fn retry_delay(&self, attempt_count: i32) -> u64 {
        let normal_delay = retry_delay(attempt_count);
        let delay = if self.retry_without_delay {
            self.retry_after_seconds.unwrap_or(0).max(normal_delay)
        } else {
            self.retry_after_seconds.unwrap_or(normal_delay)
        };
        delay.clamp(5, 24 * 60 * 60)
    }
}

#[derive(Debug, Error)]
pub enum SendNotificationError {
    #[error(transparent)]
    Invalid(#[from] NotificationValidationError),
    #[error("could not encode push notification")]
    Encode(#[source] serde_json::Error),
    #[error(transparent)]
    Subscriptions(#[from] PushSubscriptionStoreError),
    #[error("push send task failed")]
    Task(#[from] tokio::task::JoinError),
}

#[derive(Debug, Error)]
pub enum NotificationValidationError {
    #[error("push notification ID must contain 1 to 100 bytes")]
    Id,
    #[error("push title must contain 1 to 100 bytes")]
    Title,
    #[error("push body must contain 1 to 500 bytes")]
    Body,
    #[error("push path must be a local absolute path")]
    Path,
}

#[tracing::instrument(
    name = "push::send_notification",
    level = "info",
    skip_all,
    fields(
        notification.id = id,
        notification.title = title,
        notification.path = path,
        push.subscriptions = tracing::field::Empty,
        push.accepted = tracing::field::Empty,
        push.expired = tracing::field::Empty,
        push.retryable = tracing::field::Empty,
        push.rejected = tracing::field::Empty
    )
)]
pub async fn send_notification(
    data: &impl PushSubscriptionStore,
    push: &Push,
    id: &str,
    title: &str,
    body: &str,
    path: &str,
    already_delivered: &[String],
) -> Result<SendSummary, SendNotificationError> {
    if id.is_empty() || id.len() > 100 {
        return Err(NotificationValidationError::Id.into());
    }
    if title.is_empty() || title.len() > 100 {
        return Err(NotificationValidationError::Title.into());
    }
    if body.is_empty() || body.len() > 500 {
        return Err(NotificationValidationError::Body.into());
    }
    if !path.starts_with('/') || path.starts_with("//") || path.len() > 2048 {
        return Err(NotificationValidationError::Path.into());
    }

    let notification = Notification {
        title,
        body,
        path,
        tag: id.to_owned(),
    };
    let payload =
        Arc::new(serde_json::to_vec(&notification).map_err(SendNotificationError::Encode)?);
    let already_delivered = already_delivered
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let subscriptions = data.push_subscriptions().await?;
    let mut revoked = Vec::new();
    let mut active_subscriptions = Vec::with_capacity(subscriptions.len());
    for subscription in subscriptions {
        if !push.is_admin(&subscription.discord_user_id) {
            revoked.push(subscription.endpoint);
        } else if !already_delivered.contains(subscription.endpoint.as_str()) {
            active_subscriptions.push(subscription);
        }
    }
    let subscription_count = active_subscriptions.len();
    tracing::Span::current().record("push.subscriptions", subscription_count);
    let semaphore = Arc::new(Semaphore::new(SEND_CONCURRENCY));
    let mut sends = JoinSet::new();
    let parent = tracing::Span::current();
    for subscription in active_subscriptions {
        let push = push.clone();
        let payload = Arc::clone(&payload);
        let semaphore = Arc::clone(&semaphore);
        sends.spawn(
            async move {
                let _permit = semaphore.acquire_owned().await.expect("semaphore is open");
                let outcome = push.send_one(&subscription, &payload).await;
                (subscription.endpoint, outcome)
            }
            .instrument(parent.clone()),
        );
    }

    let mut accepted = Vec::new();
    let mut expired = Vec::new();
    let mut delivered = Vec::new();
    let mut retryable = 0;
    let mut rejected = 0;
    let mut local_errors = 0;
    let mut retry_after_seconds = None;
    let mut retry_without_delay = false;
    while let Some(result) = sends.join_next().await {
        let (endpoint, outcome) = result?;
        match outcome {
            SendOutcome::Accepted => {
                delivered.push(endpoint.clone());
                accepted.push(endpoint);
            }
            SendOutcome::Expired => expired.push(endpoint),
            SendOutcome::Retryable(retry_after) => {
                retryable += 1;
                retry_without_delay |= retry_after.is_none();
                retry_after_seconds = retry_after_seconds.max(retry_after);
            }
            SendOutcome::Rejected => {
                delivered.push(endpoint);
                rejected += 1;
            }
            SendOutcome::LocalError => {
                delivered.push(endpoint);
                local_errors += 1;
            }
        }
    }
    let mut to_delete = expired.clone();
    to_delete.extend(revoked);
    data.finish_push_sends(&accepted, &to_delete).await?;
    crate::metrics::record_push_sends(
        accepted.len() as u64,
        expired.len() as u64,
        (retryable + rejected + local_errors) as u64,
    );
    let span = tracing::Span::current();
    span.record("push.accepted", accepted.len());
    span.record("push.expired", expired.len());
    span.record("push.retryable", retryable);
    span.record("push.rejected", rejected);

    Ok(SendSummary {
        retryable,
        rejected,
        local_errors,
        delivered,
        retry_after_seconds,
        retry_without_delay,
    })
}

pub(super) fn retry_delay(attempt_count: i32) -> u64 {
    let exponent = u32::try_from(attempt_count.saturating_sub(1).min(7)).unwrap_or(0);
    5 * 2_u64.pow(exponent)
}
