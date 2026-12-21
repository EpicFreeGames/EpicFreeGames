use std::{sync::Arc, time::Duration};

use reqwest::StatusCode;
use thiserror::Error;
use tokio::{task::JoinSet, time::Instant};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;
use uuid::Uuid;

use crate::{
    clock::Clock,
    delivery::{DELIVERY_TIMEOUT, DeliveryGame, DeliveryStatus, SEND_TURN, STORE_TIMEOUT},
    discord::{AttemptOutcome, DiscordClient, RequestError, broadcast, guard::SendDecision},
};

mod store;
pub(crate) use store::{
    WebhookBatch, WebhookClaimResult, WebhookDeliveryError, WebhookDeliveryStore, WebhookTarget,
    WebhookTargetResult,
};

const CONCURRENCY: usize = 16;
const LEASE_DURATION: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const REFILL_INTERVAL: Duration = Duration::from_millis(100);
const RESULT_BATCH_SIZE: usize = 16;
const MAX_ATTEMPTS: i32 = 5;

#[derive(Debug, Error)]
pub enum WebhookSenderError {
    #[error("webhook send task failed")]
    Task(#[from] tokio::task::JoinError),
}

pub async fn run(
    data: impl WebhookDeliveryStore,
    client: DiscordClient,
    shutdown: CancellationToken,
) -> Result<(), WebhookSenderError> {
    let clock = client.clock().clone();
    let mut sends = JoinSet::new();
    let mut results = Vec::with_capacity(RESULT_BATCH_SIZE);
    let mut refill = clock.interval(REFILL_INTERVAL);
    let mut flush = clock.interval(Duration::from_secs(1));
    let mut next_claim_at = clock.now();
    let mut failure = None;

    loop {
        let is_stopping = shutdown.is_cancelled() || failure.is_some();
        if is_stopping && sends.is_empty() {
            break;
        }
        let free_slots = CONCURRENCY - sends.len();

        tokio::select! {
            biased;
            _ = shutdown.cancelled(), if !is_stopping => {}
            completed = sends.join_next(), if !sends.is_empty() => {
                match completed.expect("a send is active") {
                    Ok(result) => results.push(result),
                    Err(error) => {
                        if !error.is_cancelled() {
                            if failure.is_none() {
                                failure = Some(WebhookSenderError::Task(error));
                            }
                            sends.abort_all();
                        }
                    }
                }
                if results.len() >= RESULT_BATCH_SIZE || sends.is_empty() {
                    flush_results(&clock, &data, &mut results).await;
                }
                if sends.is_empty() {
                    refill.reset_immediately();
                }
            }
            _ = flush.tick() => flush_results(&clock, &data, &mut results).await,
            _ = refill.tick(), if !is_stopping && free_slots > 0 => {
                if clock.now() < next_claim_at {
                    continue;
                }
                let claim_started_at = clock.now();
                let decision = client.send_decision().await;
                let only_expired = decision != SendDecision::Allowed;
                let blocked_until = match decision {
                    SendDecision::Allowed => None,
                    SendDecision::Paused => Some(claim_started_at + POLL_INTERVAL),
                    SendDecision::WaitUntil(until) => {
                        Some(until.min(claim_started_at + POLL_INTERVAL))
                    }
                };
                if let Some(until) = blocked_until {
                    next_claim_at = until;
                }
                let lease_owner = Uuid::now_v7().to_string();
                let claimed = clock.timeout(
                    STORE_TIMEOUT,
                    data.claim_webhook_targets(
                        &lease_owner,
                        free_slots as i64,
                        LEASE_DURATION,
                        DELIVERY_TIMEOUT,
                        only_expired,
                    ),
                )
                .await
                .map_err(WebhookDeliveryError::new)
                .and_then(|result| result);
                let batch = match claimed {
                    Ok(Some(batch)) => batch,
                    Ok(None) => {
                        next_claim_at = blocked_until.unwrap_or(claim_started_at + POLL_INTERVAL);
                        continue;
                    }
                    Err(error) => {
                        tracing::error!(?error, "could not claim webhook targets");
                        next_claim_at = claim_started_at + POLL_INTERVAL;
                        continue;
                    }
                };
                if shutdown.is_cancelled() {
                    if let Err(error) = clock.timeout(
                        STORE_TIMEOUT,
                        data.release_webhook_targets(&batch.lease_owner),
                    )
                    .await
                    .map_err(WebhookDeliveryError::new)
                    .and_then(|result| result)
                    {
                        tracing::warn!(?error, "could not release unstarted webhook targets");
                    }
                    continue;
                }
                let games: Arc<[DeliveryGame]> = batch.games.into();
                for target in batch.targets {
                    let client = client.clone();
                    let games = Arc::clone(&games);
                    let lease_owner = batch.lease_owner.clone();
                    let span = tracing::info_span!(
                        "webhook::send_turn",
                        broadcast_id = %target.broadcast_id,
                        guild_id = %target.guild_id,
                    );
                    sends.spawn(
                        async move {
                            let _in_flight = crate::metrics::track_delivery_in_flight("webhook");
                            let result =
                                send_target(&client, target, &games, batch.lease_deadline).await;
                            crate::metrics::record_delivery_result("webhook", result.status);
                            WebhookClaimResult {
                                lease_owner,
                                result,
                            }
                        }
                        .instrument(span),
                    );
                }
            }
        }
    }
    flush_results(&clock, &data, &mut results).await;
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

async fn flush_results(
    clock: &Clock,
    data: &impl WebhookDeliveryStore,
    results: &mut Vec<WebhookClaimResult>,
) {
    if results.is_empty() {
        return;
    }
    for attempt in 1..=2 {
        match clock
            .timeout(STORE_TIMEOUT, data.finish_webhook_claims(results))
            .await
            .map_err(WebhookDeliveryError::new)
            .and_then(|result| result)
        {
            Ok(updated) => {
                if updated != results.len() as u64 {
                    tracing::warn!(
                        updated,
                        expected = results.len(),
                        "webhook claims already saved or no longer owned"
                    );
                }
                results.clear();
                return;
            }
            Err(error) => tracing::error!(?error, attempt, "could not save webhook results"),
        }
    }
    tracing::warn!(
        target_count = results.len(),
        "leaving unsaved webhook claims to expire; delivery may repeat"
    );
    results.clear();
}

async fn send_target(
    client: &DiscordClient,
    mut target: WebhookTarget,
    games: &[DeliveryGame],
    lease_deadline: Instant,
) -> WebhookTargetResult {
    let clock = client.clock();
    if clock.now() >= target.deadline {
        return request_error(target, RequestError::Deadline, clock.now(), lease_deadline);
    }
    let deadline = target
        .deadline
        .min(clock.now() + SEND_TURN)
        .min(lease_deadline);
    let mut accepted_status = StatusCode::NO_CONTENT;
    let start_index = usize::try_from(target.next_message_index).unwrap_or(0);
    for message in broadcast::messages(
        games,
        target.role_id.as_deref(),
        &target.language_code,
        &target.currency_code,
        clock.utc(),
    )
    .into_iter()
    .skip(start_index)
    {
        let outcome = clock
            .timeout_at(
                deadline,
                client.execute_webhook_once(
                    &target.webhook_id,
                    &target.webhook_token,
                    target.thread_id.as_deref(),
                    &message,
                    deadline,
                ),
            )
            .await
            .unwrap_or(Err(RequestError::Deadline));
        match outcome {
            Ok(AttemptOutcome::Response(response)) if response.status.is_success() => {
                accepted_status = response.status;
                target.next_message_index += 1;
            }
            Ok(AttemptOutcome::Response(response))
                if response.status == StatusCode::TOO_MANY_REQUESTS =>
            {
                return request_error(
                    target,
                    RequestError::RateLimited {
                        retry_after: response
                            .cooldown
                            .expect("429 has a cooldown")
                            .retry_at
                            .saturating_duration_since(clock.now()),
                        status: Some(response.status),
                    },
                    clock.now(),
                    lease_deadline,
                );
            }
            Ok(AttemptOutcome::Response(response)) => {
                return http_result(target, response.status, response.error);
            }
            Ok(AttemptOutcome::Blocked(SendDecision::WaitUntil(retry_at))) => {
                return request_error(
                    target,
                    RequestError::RateLimited {
                        retry_after: retry_at.saturating_duration_since(clock.now()),
                        status: None,
                    },
                    clock.now(),
                    lease_deadline,
                );
            }
            Ok(AttemptOutcome::Blocked(SendDecision::Paused)) => {
                return result(
                    target,
                    DeliveryStatus::Deferred,
                    None,
                    "Discord requests are paused".to_owned(),
                    POLL_INTERVAL,
                );
            }
            Ok(AttemptOutcome::Blocked(SendDecision::Allowed)) => {
                return result(
                    target,
                    DeliveryStatus::Deferred,
                    None,
                    "Discord requests are paused".to_owned(),
                    POLL_INTERVAL,
                );
            }
            Err(error) => return request_error(target, error, clock.now(), lease_deadline),
        }
    }
    result(
        target,
        DeliveryStatus::Succeeded,
        Some(accepted_status),
        "Discord accepted the webhook".to_owned(),
        Duration::ZERO,
    )
}

fn request_error(
    target: WebhookTarget,
    error: RequestError,
    now: Instant,
    lease_deadline: Instant,
) -> WebhookTargetResult {
    if now >= target.deadline {
        let detail = match target.last_error.as_deref() {
            Some(last) => format!("Delivery deadline exceeded (last: {last})"),
            None => "Delivery deadline exceeded".to_owned(),
        };
        return result(target, DeliveryStatus::Failed, None, detail, Duration::ZERO);
    }
    match error {
        RequestError::RateLimited {
            retry_after,
            status,
        } => result(
            target,
            DeliveryStatus::Deferred,
            status,
            "Waiting for Discord rate limit".to_owned(),
            retry_after,
        ),
        RequestError::Deadline if now >= lease_deadline => result(
            target,
            DeliveryStatus::Deferred,
            None,
            "Send turn ended".to_owned(),
            Duration::from_secs(1),
        ),
        RequestError::Deadline => {
            retry_result(target, None, "Discord request timed out".to_owned())
        }
        RequestError::Network(error) => {
            retry_result(target, None, format!("Discord request failed: {error}"))
        }
        RequestError::InvalidBotToken => unreachable!("webhook requests do not use bot tokens"),
    }
}

fn http_result(
    target: WebhookTarget,
    status: StatusCode,
    error: Option<String>,
) -> WebhookTargetResult {
    let is_discord_error = error.is_some();
    let detail = match error {
        Some(error) => format!("Discord returned HTTP {}: {error}", status.as_u16()),
        None => format!("Discord returned HTTP {}", status.as_u16()),
    };
    if matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ) {
        if is_discord_error {
            return result(
                target,
                DeliveryStatus::Disabled,
                Some(status),
                detail,
                Duration::ZERO,
            );
        }
        return retry_result(target, Some(status), detail);
    }
    if status.is_server_error() {
        return retry_result(target, Some(status), detail);
    }
    result(
        target,
        DeliveryStatus::Failed,
        Some(status),
        detail,
        Duration::ZERO,
    )
}

fn retry_result(
    target: WebhookTarget,
    status: Option<StatusCode>,
    detail: String,
) -> WebhookTargetResult {
    if target.attempt_count + 1 >= MAX_ATTEMPTS {
        return result(
            target,
            DeliveryStatus::Failed,
            status,
            detail,
            Duration::ZERO,
        );
    }
    let exponent = target.attempt_count.clamp(0, 6) as u32;
    let retry_after = Duration::from_secs(5 * 2_u64.pow(exponent));
    result(target, DeliveryStatus::Pending, status, detail, retry_after)
}

fn result(
    target: WebhookTarget,
    status: DeliveryStatus,
    status_code: Option<StatusCode>,
    detail: String,
    retry_after: Duration,
) -> WebhookTargetResult {
    WebhookTargetResult {
        attempt_id: Uuid::now_v7().to_string(),
        broadcast_id: target.broadcast_id,
        guild_id: target.guild_id,
        webhook_id: target.webhook_id,
        webhook_token: target.webhook_token,
        status,
        next_message_index: target.next_message_index,
        status_code: status_code.map(|status| i32::from(status.as_u16())),
        detail,
        retry_after,
    }
}
