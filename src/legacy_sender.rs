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
    discord::{AttemptOutcome, DiscordBotClient, RequestError, broadcast, guard::SendDecision},
};

mod store;
pub(crate) use store::{
    LegacyDeliveryError, LegacyDeliveryStore, LegacySenderLock, MessageBatch, MessageClaimResult,
    MessageTarget, MessageTargetResult,
};

const CONCURRENCY: usize = 4;
const LEASE_DURATION: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const REFILL_INTERVAL: Duration = Duration::from_millis(100);
const RESULT_BATCH_SIZE: usize = 16;
const MAX_ATTEMPTS: i32 = 5;

#[derive(Debug, Error)]
pub enum LegacySenderError {
    #[error("legacy send task failed")]
    Task(#[from] tokio::task::JoinError),
    #[error("Discord rejected the bot token")]
    InvalidBotToken,
}

pub async fn run(
    data: impl LegacyDeliveryStore,
    client: DiscordBotClient,
    shutdown: CancellationToken,
) -> Result<(), LegacySenderError> {
    let clock = client.clock();
    while !shutdown.is_cancelled() {
        let sender_lock = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return Ok(()),
            result = data.acquire_legacy_sender_lock() => match result {
                Ok(lock) => lock,
                Err(error) => {
                    tracing::error!(?error, "could not acquire legacy sender lock");
                    tokio::select! {
                        _ = shutdown.cancelled() => return Ok(()),
                        () = clock.sleep(POLL_INTERVAL) => continue,
                    }
                }
            },
        };
        let stop = shutdown.child_token();
        let is_done = CancellationToken::new();
        let sending = async {
            let result = send_loop(&data, &client, &stop).await;
            is_done.cancel();
            result
        };
        let holding = async {
            let result = tokio::select! {
                biased;
                _ = is_done.cancelled() => Ok(()),
                result = sender_lock.hold() => result,
            };
            stop.cancel();
            result
        };
        let (send_result, lock_result) = tokio::join!(sending, holding);
        send_result?;
        if let Err(error) = lock_result {
            tracing::warn!(?error, "lost legacy sender lock; retrying");
            tokio::select! {
                _ = shutdown.cancelled() => return Ok(()),
                () = clock.sleep(POLL_INTERVAL) => {}
            }
        }
    }
    Ok(())
}

async fn send_loop(
    data: &impl LegacyDeliveryStore,
    client: &DiscordBotClient,
    shutdown: &CancellationToken,
) -> Result<(), LegacySenderError> {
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
                    Ok(Ok(result)) => results.push(result),
                    Ok(Err(error)) => {
                        if failure.is_none() {
                            failure = Some(error);
                        }
                        sends.abort_all();
                    }
                    Err(error) if !error.is_cancelled() => {
                        if failure.is_none() {
                            failure = Some(LegacySenderError::Task(error));
                        }
                        sends.abort_all();
                    }
                    Err(_) => {}
                }
                if results.len() >= RESULT_BATCH_SIZE || sends.is_empty() {
                    flush_results(&clock, data, &mut results).await;
                }
                if sends.is_empty() {
                    refill.reset_immediately();
                }
            }
            _ = flush.tick() => flush_results(&clock, data, &mut results).await,
            _ = refill.tick(), if !is_stopping && free_slots > 0 => {
                if clock.now() < next_claim_at {
                    continue;
                }
                let claim_started_at = clock.now();
                let decision = client.send_decision().await;
                let is_only_expired = decision != SendDecision::Allowed;
                let blocked_until = match decision {
                    SendDecision::Allowed => None,
                    SendDecision::WaitUntil(until) => {
                        Some(until.min(claim_started_at + POLL_INTERVAL))
                    }
                    SendDecision::Paused => Some(claim_started_at + POLL_INTERVAL),
                };
                if let Some(until) = blocked_until {
                    next_claim_at = until;
                }
                let lease_owner = Uuid::now_v7().to_string();
                let claimed = clock
                    .timeout(
                        STORE_TIMEOUT,
                        data.claim_message_targets(
                            &lease_owner,
                            free_slots as i64,
                            LEASE_DURATION,
                            DELIVERY_TIMEOUT,
                            is_only_expired,
                        ),
                    )
                    .await
                    .map_err(LegacyDeliveryError::new)
                    .and_then(|result| result);
                let batch = match claimed {
                    Ok(Some(batch)) => batch,
                    Ok(None) => {
                        next_claim_at = blocked_until.unwrap_or(claim_started_at + POLL_INTERVAL);
                        continue;
                    }
                    Err(error) => {
                        tracing::error!(?error, "could not claim legacy message targets");
                        next_claim_at = claim_started_at + POLL_INTERVAL;
                        continue;
                    }
                };
                if shutdown.is_cancelled() {
                    if let Err(error) = clock
                        .timeout(
                            STORE_TIMEOUT,
                            data.release_message_targets(&batch.lease_owner),
                        )
                        .await
                        .map_err(LegacyDeliveryError::new)
                        .and_then(|result| result)
                    {
                        tracing::warn!(?error, "could not release unstarted legacy targets");
                    }
                    continue;
                }
                let games: Arc<[DeliveryGame]> = batch.games.into();
                for target in batch.targets {
                    let client = client.clone();
                    let games = Arc::clone(&games);
                    let lease_owner = batch.lease_owner.clone();
                    let span = tracing::info_span!(
                        "legacy::send_turn",
                        broadcast_id = %target.broadcast_id,
                        guild_id = %target.guild_id,
                    );
                    sends.spawn(
                        async move {
                            let _in_flight = crate::metrics::track_delivery_in_flight("message");
                            let result =
                                send_target(&client, target, &games, batch.lease_deadline).await?;
                            crate::metrics::record_delivery_result("message", result.status);
                            Ok(MessageClaimResult {
                                lease_owner,
                                result,
                            })
                        }
                        .instrument(span),
                    );
                }
            }
        }
    }
    flush_results(&clock, data, &mut results).await;
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

async fn flush_results(
    clock: &Clock,
    data: &impl LegacyDeliveryStore,
    results: &mut Vec<MessageClaimResult>,
) {
    if results.is_empty() {
        return;
    }
    for attempt in 1..=2 {
        match clock
            .timeout(STORE_TIMEOUT, data.finish_message_claims(results))
            .await
            .map_err(LegacyDeliveryError::new)
            .and_then(|result| result)
        {
            Ok(updated) => {
                if updated != results.len() as u64 {
                    tracing::warn!(
                        updated,
                        expected = results.len(),
                        "legacy message claims already saved or no longer owned"
                    );
                }
                results.clear();
                return;
            }
            Err(error) => tracing::error!(?error, attempt, "could not save legacy results"),
        }
    }
    tracing::warn!(
        target_count = results.len(),
        "leaving unsaved legacy claims to expire; delivery may repeat"
    );
    results.clear();
}

async fn send_target(
    client: &DiscordBotClient,
    mut target: MessageTarget,
    games: &[DeliveryGame],
    lease_deadline: Instant,
) -> Result<MessageTargetResult, LegacySenderError> {
    let clock = client.clock();
    if clock.now() >= target.deadline {
        return request_error(target, RequestError::Deadline, clock.now(), lease_deadline);
    }
    let deadline = target
        .deadline
        .min(clock.now() + SEND_TURN)
        .min(lease_deadline);
    let mut accepted_status = StatusCode::OK;
    let destination = target.thread_id.as_deref().unwrap_or(&target.channel_id);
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
                client.create_message_once(destination, &message, deadline),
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
                return Ok(http_result(target, response.status, response.error));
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
            Ok(AttemptOutcome::Blocked(SendDecision::Paused | SendDecision::Allowed)) => {
                return Ok(result(
                    target,
                    DeliveryStatus::Deferred,
                    None,
                    "Discord requests are paused".to_owned(),
                    POLL_INTERVAL,
                ));
            }
            Err(error) => return request_error(target, error, clock.now(), lease_deadline),
        }
    }

    Ok(result(
        target,
        DeliveryStatus::Succeeded,
        Some(accepted_status),
        "Discord accepted the message".to_owned(),
        Duration::ZERO,
    ))
}

fn request_error(
    target: MessageTarget,
    error: RequestError,
    now: Instant,
    lease_deadline: Instant,
) -> Result<MessageTargetResult, LegacySenderError> {
    if matches!(error, RequestError::InvalidBotToken) {
        return Err(LegacySenderError::InvalidBotToken);
    }
    if now >= target.deadline {
        let detail = match target.last_error.as_deref() {
            Some(last) => format!("Delivery deadline exceeded (last: {last})"),
            None => "Delivery deadline exceeded".to_owned(),
        };
        return Ok(result(
            target,
            DeliveryStatus::Failed,
            None,
            detail,
            Duration::ZERO,
        ));
    }
    Ok(match error {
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
        RequestError::InvalidBotToken => unreachable!(),
    })
}

fn http_result(
    target: MessageTarget,
    status: StatusCode,
    error: Option<String>,
) -> MessageTargetResult {
    let is_discord_error = error.is_some();
    let detail = match error {
        Some(error) => format!("Discord returned HTTP {}: {error}", status.as_u16()),
        None => format!("Discord returned HTTP {}", status.as_u16()),
    };
    if matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) {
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
    target: MessageTarget,
    status: Option<StatusCode>,
    detail: String,
) -> MessageTargetResult {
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
    result(
        target,
        DeliveryStatus::Pending,
        status,
        detail,
        Duration::from_secs(5 * 2_u64.pow(exponent)),
    )
}

fn result(
    target: MessageTarget,
    status: DeliveryStatus,
    status_code: Option<StatusCode>,
    detail: String,
    retry_after: Duration,
) -> MessageTargetResult {
    MessageTargetResult {
        attempt_id: Uuid::now_v7().to_string(),
        broadcast_id: target.broadcast_id,
        guild_id: target.guild_id,
        channel_id: target.channel_id,
        thread_id: target.thread_id,
        status,
        next_message_index: target.next_message_index,
        status_code: status_code.map(|status| i32::from(status.as_u16())),
        detail,
        retry_after,
    }
}

#[cfg(test)]
mod tests {
    use reqwest::StatusCode;
    use tokio_util::sync::CancellationToken;

    use super::{LegacySenderError, run};
    use crate::{
        broadcast::{BroadcastCandidate, StartBroadcast, StartBroadcastResult},
        clock::Clock,
        dashboard::{DashboardGame, DashboardReadStore},
        data::Data,
        discord::DiscordBotClient,
        discord_guard_tests::ready_state,
        game_review::{GameReview, review_game},
        imports::{Game as ImportedGame, Import as GameImport, Price as ImportedPrice},
        legacy_sender::LegacyDeliveryStore,
        test_app::fake_discord::{Answer, FakeDiscord},
    };

    const DESTINATION: &str = "500000000000000020";

    #[sqlx::test(
        migrations = "./migrations",
        fixtures("../tests/fixtures/message_sender_guild.sql")
    )]
    async fn sends_a_claimed_target_and_completes_the_broadcast(pool: sqlx::PgPool) {
        let data = Data::new(pool, Clock::fake());
        let game = import_and_approve(&data, "legacy-game").await;
        assert_eq!(
            start_broadcast(&data, &game).await,
            StartBroadcastResult::Started
        );
        let (discord, client) = start_discord(&data, Answer::Accepted).await;

        send_once(&data, &discord, client).await;
        crate::broadcast::advance_broadcasts(&data).await.unwrap();

        assert!(data.current_broadcast().await.unwrap().is_none());
        assert!(
            data.claim_message_targets(
                "next-worker",
                10,
                std::time::Duration::from_secs(60),
                crate::delivery::DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .is_none()
        );
        let sent = discord.sent_to(DESTINATION);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].body["content"], "<@&300000000000000020>");
        assert_eq!(
            sent[0].body["allowed_mentions"],
            serde_json::json!({"parse": [], "roles": ["300000000000000020"]})
        );
        assert!(
            sent[0].body["embeds"][0]["description"]
                .as_str()
                .unwrap()
                .contains("Kostenlos!")
        );
    }

    #[sqlx::test(
        migrations = "./migrations",
        fixtures("../tests/fixtures/message_sender_guild.sql")
    )]
    async fn forbidden_channel_removes_the_live_destination(pool: sqlx::PgPool) {
        let data = Data::new(pool, Clock::fake());
        let game = import_and_approve(&data, "forbidden-game").await;
        assert_eq!(
            start_broadcast(&data, &game).await,
            StartBroadcastResult::Started
        );
        let (discord, client) = start_discord(
            &data,
            Answer::Status(
                StatusCode::FORBIDDEN,
                r#"{"code":50013,"message":"Missing permissions"}"#,
            ),
        )
        .await;

        send_once(&data, &discord, client).await;
        crate::broadcast::advance_broadcasts(&data).await.unwrap();

        let next_game = import_and_approve(&data, "next-game").await;
        assert_eq!(
            start_broadcast(&data, &next_game).await,
            StartBroadcastResult::NoDestinations
        );
    }

    #[sqlx::test(
        migrations = "./migrations",
        fixtures("../tests/fixtures/message_sender_guild.sql")
    )]
    async fn bad_bot_token_stops_the_sender(pool: sqlx::PgPool) {
        let data = Data::new(pool, Clock::fake());
        let game = import_and_approve(&data, "unauthorized-game").await;
        start_broadcast(&data, &game).await;
        let (_discord, client) = start_discord(
            &data,
            Answer::Status(
                StatusCode::UNAUTHORIZED,
                r#"{"code":0,"message":"401: Unauthorized"}"#,
            ),
        )
        .await;

        assert!(matches!(
            run(data.clone(), client, CancellationToken::new()).await,
            Err(LegacySenderError::InvalidBotToken)
        ));
        assert!(data.current_broadcast().await.unwrap().is_some());
    }

    #[sqlx::test(
        migrations = "./migrations",
        fixtures("../tests/fixtures/message_sender_guild.sql")
    )]
    async fn server_error_schedules_a_later_retry(pool: sqlx::PgPool) {
        let data = Data::new(pool, Clock::fake());
        let game = import_and_approve(&data, "retry-game").await;
        start_broadcast(&data, &game).await;
        let (discord, client) =
            start_discord(&data, Answer::Status(StatusCode::BAD_GATEWAY, "")).await;

        send_once(&data, &discord, client).await;

        assert!(data.current_broadcast().await.unwrap().is_some());
        assert!(
            data.claim_message_targets(
                "next-worker",
                1,
                std::time::Duration::from_secs(60),
                crate::delivery::DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .is_none()
        );
    }

    async fn send_once(data: &Data, discord: &FakeDiscord, client: DiscordBotClient) {
        let shutdown = CancellationToken::new();
        let worker = tokio::spawn(run(data.clone(), client, shutdown.clone()));
        discord.sent(0).await;
        shutdown.cancel();
        worker.await.unwrap().unwrap();
    }

    async fn start_discord(data: &Data, answer: Answer) -> (FakeDiscord, DiscordBotClient) {
        let discord = FakeDiscord::start().await;
        discord.answer(DESTINATION, [answer]);
        let client = DiscordBotClient::with_origin_and_state(
            discord.origin.clone(),
            "test-token",
            ready_state(data.clock().clone()).await,
        );
        (discord, client)
    }

    async fn import_and_approve(data: &Data, name: &str) -> DashboardGame {
        import_game(
            data,
            ImportedGame {
                name: name.to_owned(),
                display_name: name.to_owned(),
                image_url: format!("https://images.example/{name}.jpg"),
                path: format!("/p/{name}"),
                starts_at: data.clock().utc() - chrono::Duration::hours(1),
                ends_at: data.clock().utc() + chrono::Duration::days(1),
                prices: vec![ImportedPrice {
                    currency_code: "EUR".to_owned(),
                    amount_minor: 2499,
                }],
            },
        )
        .await;
        let game = data
            .dashboard_games(None, 1)
            .await
            .unwrap()
            .games
            .into_iter()
            .find(|game| game.name == name)
            .unwrap();
        approve_game(data, &game.id).await;
        game
    }

    async fn import_game(data: &Data, game: ImportedGame) {
        crate::imports::import_games(data, GameImport { games: vec![game] })
            .await
            .unwrap();
    }

    async fn approve_game(data: &Data, game_id: &str) {
        review_game(
            data,
            GameReview::ApproveGame {
                game_id: game_id.to_owned(),
            },
        )
        .await
        .unwrap();
    }

    async fn start_broadcast(data: &Data, game: &DashboardGame) -> StartBroadcastResult {
        crate::broadcast::start_broadcast(
            data,
            StartBroadcast {
                candidates: vec![BroadcastCandidate {
                    game_id: game.id.clone(),
                    content_version: game.content_version,
                    giveaway_version: game.giveaway_version,
                }],
                game_ids: vec![game.id.clone()],
                approved_by: "admin".to_owned(),
            },
        )
        .await
        .unwrap()
    }
}
