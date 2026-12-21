use std::{sync::atomic::Ordering, time::Duration};

use reqwest::StatusCode;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{Sender, Worker, assert_completion, claim_ids, start_broadcast, test_store};
use crate::{
    data::Data,
    delivery::{DELIVERY_TIMEOUT, DeliveryStatus, SEND_TURN},
    discord::{DiscordClient, DiscordState, guard::InvalidRequestGuard},
    test_app::{TestApp, fake_discord::Answer},
    webhook_sender::{
        WebhookClaimResult, WebhookDeliveryStore, WebhookTarget, WebhookTargetResult,
    },
};

const WEBHOOK: &str = "600000000000000010";
const STUCK: &str = "000";

fn destinations() -> impl Iterator<Item = String> {
    (0..105).map(|id| format!("{id:03}"))
}

fn hold_all(app: &TestApp) {
    for destination in destinations() {
        app.discord.hold(&destination);
    }
}

fn release_all(app: &TestApp) {
    for destination in destinations() {
        app.discord.release(&destination);
    }
}

fn answer_all(app: &TestApp, answer: Answer) {
    for destination in destinations() {
        app.discord.answer(&destination, [answer]);
    }
}

fn rate_limit(is_global: bool, retry_after: f64) -> Answer {
    Answer::RateLimit {
        is_global,
        retry_after,
    }
}

fn reached_destinations(app: &TestApp) -> usize {
    destinations()
        .filter(|destination| !app.discord.sent_to(destination).is_empty())
        .count()
}

async fn inspect_one(data: &Data) -> WebhookTarget {
    data.claim_webhook_targets(
        "inspection",
        1,
        Duration::from_secs(60),
        DELIVERY_TIMEOUT,
        false,
    )
    .await
    .unwrap()
    .unwrap()
    .targets
    .remove(0)
}

fn outcome(target: WebhookTarget, owner: &str, status: DeliveryStatus) -> WebhookClaimResult {
    WebhookClaimResult {
        lease_owner: owner.to_owned(),
        result: WebhookTargetResult {
            attempt_id: uuid::Uuid::now_v7().to_string(),
            broadcast_id: target.broadcast_id,
            guild_id: target.guild_id,
            webhook_id: target.webhook_id,
            webhook_token: target.webhook_token,
            next_message_index: target.next_message_index,
            status,
            status_code: None,
            detail: "test outcome".to_owned(),
            retry_after: Duration::ZERO,
        },
    }
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn refills_free_slots_while_one_request_is_stuck(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.hold(STUCK);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    app.discord.sent(15).await;
    let mut refills = 0;
    while app.discord.sent_count() < 105 {
        refills += 1;
        assert!(refills <= 20, "the stuck request blocked refills");
        app.clock.advance(Duration::from_millis(100));
        app.clock
            .sleeping_until(app.clock.now() + Duration::from_millis(100))
            .await;
    }
    app.clock.advance(Duration::from_secs(1));
    store.wait_for_saved(104).await;
    worker.crash().await;

    assert!(store.write_calls.load(Ordering::SeqCst) < 20);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn claims_only_free_slots_and_saves_active_results_on_shutdown(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    hold_all(&app);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    app.discord.sent(15).await;
    assert_eq!(claim_ids(&app.data, Sender::Webhook).await.len(), 89);
    worker.shutdown.cancel();
    release_all(&app);
    worker.stop().await;

    assert_eq!(app.discord.sent_count(), 16);
    assert_eq!(store.saved_count.load(Ordering::SeqCst), 16);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn short_429_is_saved_without_an_internal_retry(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(WEBHOOK, [rate_limit(false, 0.25)]);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    worker.stop().await;
    assert_eq!(app.discord.sent_count(), 1);

    app.clock.advance(Duration::from_millis(250));
    let target = inspect_one(&app.data).await;
    assert_eq!(target.attempt_count, 0);
    assert_eq!(target.next_message_index, 0);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn global_cooldown_leaves_unexpired_targets_unclaimed_then_resumes(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    answer_all(&app, rate_limit(true, 0.5));
    hold_all(&app);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    app.discord.sent(15).await;
    release_all(&app);
    store.wait_for_saved(16).await;
    store.idle().await;
    assert_eq!(claim_ids(&app.data, Sender::Webhook).await.len(), 89);
    app.data
        .release_webhook_targets("inspection")
        .await
        .unwrap();
    assert_eq!(app.discord.sent_count(), 16);

    store.advance(Duration::from_secs(1)).await;
    app.discord.sent(16).await;
    worker.stop().await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn ip_block_leaves_unexpired_targets_unclaimed_without_disabling_them(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    answer_all(
        &app,
        Answer::Status(StatusCode::FORBIDDEN, "<html>IP blocked</html>"),
    );
    hold_all(&app);
    let store = test_store(
        &app.data,
        Duration::from_secs(60),
        Duration::from_secs(1),
        0,
    );
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    app.discord.sent(15).await;
    release_all(&app);
    store.wait_for_saved(16).await;
    store.idle().await;
    assert_eq!(claim_ids(&app.data, Sender::Webhook).await.len(), 89);
    app.data
        .release_webhook_targets("inspection")
        .await
        .unwrap();
    worker.stop().await;
    assert_eq!(app.discord.sent_count(), 16);

    app.clock.advance(Duration::from_secs(1));
    let batch = app
        .data
        .claim_webhook_targets(
            "inspection",
            200,
            Duration::from_secs(60),
            DELIVERY_TIMEOUT,
            false,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch.targets.len(), 105);
    assert!(batch.targets.iter().all(|target| target.attempt_count == 0));
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn discord_permission_error_disables_the_destination(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(
        WEBHOOK,
        [Answer::Status(
            StatusCode::FORBIDDEN,
            r#"{"code":50013,"message":"Missing permissions"}"#,
        )],
    );
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_count(), 1);
    assert_completion(&app.data, "0 succeeded, 0 failed, 1 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn non_discord_404_retries_without_disabling_the_webhook(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(
        WEBHOOK,
        [
            Answer::Status(StatusCode::NOT_FOUND, "<html>Proxy 404</html>"),
            Answer::Accepted,
        ],
    );
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    store.advance(Duration::from_secs(5)).await;
    store.wait_for_saved(2).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_to(WEBHOOK).len(), 2);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn non_discord_401_pauses_without_disabling_the_webhook(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(
        WEBHOOK,
        [
            Answer::Status(StatusCode::UNAUTHORIZED, "<html>Proxy 401</html>"),
            Answer::Accepted,
        ],
    );
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_to(WEBHOOK).len(), 1);
    app.clock.advance(Duration::from_secs(600));
    let target = inspect_one(&app.data).await;
    assert_eq!(target.attempt_count, 0);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn failed_writes_are_bounded_and_leave_claims_for_recovery(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let store = test_store(
        &app.data,
        Duration::from_secs(4),
        DELIVERY_TIMEOUT,
        usize::MAX,
    );
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_writes(2).await;
    store.idle().await;
    worker.stop().await;
    assert_eq!(store.write_calls.load(Ordering::SeqCst), 2);
    assert_eq!(store.saved_count.load(Ordering::SeqCst), 0);
    assert!(claim_ids(&app.data, Sender::Webhook).await.is_empty());

    app.clock.advance(Duration::from_secs(4));
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());
    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_count(), 2);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn lost_save_reply_does_not_repeat_delivery(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    store.is_write_reply_lost.store(true, Ordering::SeqCst);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(store.write_calls.load(Ordering::SeqCst), 2);
    assert_eq!(app.discord.sent_count(), 1);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn mixed_claim_results_reject_only_the_stale_owner_and_are_repeatable(pool: sqlx::PgPool) {
    let data = Data::from_pool(pool);
    start_broadcast(&data).await;
    let old = data
        .claim_webhook_targets("old", 105, Duration::ZERO, DELIVERY_TIMEOUT, false)
        .await
        .unwrap()
        .unwrap();
    let current = data
        .claim_webhook_targets(
            "current",
            1,
            Duration::from_secs(60),
            DELIVERY_TIMEOUT,
            false,
        )
        .await
        .unwrap()
        .unwrap();
    let fresh = data
        .claim_webhook_targets("fresh", 2, Duration::from_secs(60), DELIVERY_TIMEOUT, false)
        .await
        .unwrap()
        .unwrap();
    let stale = old
        .targets
        .into_iter()
        .find(|target| target.guild_id == current.targets[0].guild_id)
        .unwrap();
    let mut results = vec![outcome(stale, "old", DeliveryStatus::Succeeded)];
    results.extend(
        fresh
            .targets
            .into_iter()
            .map(|target| outcome(target, "fresh", DeliveryStatus::Succeeded)),
    );
    assert_eq!(data.finish_webhook_claims(&results).await.unwrap(), 2);
    assert_eq!(data.finish_webhook_claims(&results).await.unwrap(), 0);
    let result = outcome(
        current.targets[0].clone(),
        "current",
        DeliveryStatus::Succeeded,
    );
    assert_eq!(data.finish_webhook_claims(&[result]).await.unwrap(), 1);
    let remaining = claim_ids(&data, Sender::Webhook).await;
    assert_eq!(remaining.len(), 102);
    assert!(!remaining.contains(&current.targets[0].guild_id));
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn fifth_server_error_finishes_as_failed(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    for _ in 0..4 {
        let batch = app
            .data
            .claim_webhook_targets("setup", 1, Duration::from_secs(60), DELIVERY_TIMEOUT, false)
            .await
            .unwrap()
            .unwrap();
        let result = outcome(
            batch.targets.into_iter().next().unwrap(),
            "setup",
            DeliveryStatus::Pending,
        );
        app.data.finish_webhook_claims(&[result]).await.unwrap();
    }
    app.discord
        .answer(WEBHOOK, [Answer::Status(StatusCode::BAD_GATEWAY, "")]);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_count(), 1);
    assert_completion(&app.data, "0 succeeded, 1 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn lease_expiry_stops_http_without_renewal(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    super::messages::start_eleven_games(&app.data).await;
    app.discord.hold(WEBHOOK);
    let store = test_store(
        &app.data,
        Duration::from_millis(500),
        DELIVERY_TIMEOUT,
        usize::MAX,
    );
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    app.discord.sent(0).await;
    store.is_claiming.store(false, Ordering::SeqCst);
    app.clock.advance(Duration::from_secs(1));
    let batch = app
        .data
        .claim_webhook_targets(
            "takeover",
            1,
            Duration::from_secs(60),
            DELIVERY_TIMEOUT,
            false,
        )
        .await
        .unwrap()
        .expect("the worker must let its fixed lease expire");
    assert_eq!(batch.targets[0].next_message_index, 0);
    app.discord.release(WEBHOOK);
    worker.stop().await;

    assert_eq!(
        app.discord.sent_count(),
        1,
        "no second message may start after the lease ends"
    );
    assert_eq!(store.saved_count.load(Ordering::SeqCst), 0);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn connection_failure_schedules_a_retry_without_disabling(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!(
        "http://{}/api/v10/",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    drop(listener);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), origin);

    store.wait_for_saved(1).await;
    worker.stop().await;
    assert!(claim_ids(&app.data, Sender::Webhook).await.is_empty());

    app.clock.advance(Duration::from_secs(5));
    let target = inspect_one(&app.data).await;
    assert_eq!(target.attempt_count, 1);
    assert_eq!(target.next_message_index, 0);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn a_claim_returned_during_shutdown_is_released_without_http(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let mut store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    store.claim_delay = Duration::from_secs(2);
    let started = app.clock.now();
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    app.clock
        .sleeping_until(started + Duration::from_secs(2))
        .await;
    worker.shutdown.cancel();
    app.clock.advance(Duration::from_secs(2));
    worker.stop().await;

    assert_eq!(app.discord.sent_count(), 0);
    assert_eq!(store.saved_count.load(Ordering::SeqCst), 0);
    assert_eq!(claim_ids(&app.data, Sender::Webhook).await.len(), 105);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn stalled_result_writes_do_not_hold_shutdown_forever(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let mut store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    store.write_delay = Duration::from_secs(60);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_writes(1).await;
    worker.shutdown.cancel();
    app.clock.advance(Duration::from_secs(5));
    store.wait_for_writes(2).await;
    app.clock.advance(Duration::from_secs(5));
    worker.stop().await;

    assert_eq!(store.write_calls.load(Ordering::SeqCst), 2);
    assert_eq!(store.saved_count.load(Ordering::SeqCst), 0);
    assert!(claim_ids(&app.data, Sender::Webhook).await.is_empty());
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn short_retries_with_slow_save_replies_do_not_starve_healthy_targets(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    for destination in destinations().take(16) {
        app.discord.answer(&destination, [rate_limit(false, 0.25)]);
    }
    app.clock.advance(Duration::from_secs(1));
    let mut store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    store.write_reply_delay = Duration::from_millis(300);
    let worker = Worker::start(Sender::Webhook, store, app.discord.origin.clone());

    let mut rounds = 0;
    while reached_destinations(&app) < 105 {
        rounds += 1;
        assert!(rounds <= 7, "short retries starved healthy targets");
        app.clock
            .sleeping_until(app.clock.now() + Duration::from_millis(300))
            .await;
        app.clock.advance(Duration::from_millis(300));
    }
    worker.stop().await;

    app.clock.advance(Duration::from_secs(1));
    assert_eq!(
        claim_ids(&app.data, Sender::Webhook).await,
        (0..16)
            .map(|id| format!("guild-{id:03}"))
            .collect::<Vec<_>>()
    );
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn global_cooldown_does_not_block_delivery_expiry(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(WEBHOOK, [rate_limit(true, 60.0)]);
    let store = test_store(
        &app.data,
        Duration::from_secs(60),
        Duration::from_millis(500),
        0,
    );
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    store.advance(Duration::from_secs(1)).await;
    store.wait_for_saved(2).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_count(), 1);
    let last_error: String = sqlx::query_scalar("SELECT last_error FROM broadcast_targets")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        last_error,
        "Delivery deadline exceeded (last: Waiting for Discord rate limit)"
    );
    let attempt_result: String =
        sqlx::query_scalar("SELECT result FROM broadcast_delivery_attempts")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(
        attempt_result,
        "Delivery deadline exceeded (last: Waiting for Discord rate limit)"
    );
    assert_completion(&app.data, "0 succeeded, 1 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn due_webhook_retry_is_not_starved_behind_fresh_targets(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let first = app
        .data
        .claim_webhook_targets("first", 1, Duration::from_secs(60), DELIVERY_TIMEOUT, false)
        .await
        .unwrap()
        .unwrap();
    let retried_guild = first.targets[0].guild_id.clone();
    app.clock.advance(Duration::from_secs(5));
    app.data
        .finish_webhook_claims(&[outcome(
            first.targets.into_iter().next().unwrap(),
            "first",
            DeliveryStatus::Deferred,
        )])
        .await
        .unwrap();

    let next = app
        .data
        .claim_webhook_targets("next", 16, Duration::from_secs(60), DELIVERY_TIMEOUT, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.targets.len(), 16);
    assert!(
        next.targets
            .iter()
            .any(|target| target.guild_id == retried_guild),
        "a due retry must not wait behind all fresh targets"
    );
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn send_turn_timeout_logs_an_attempt_and_retries_with_backoff(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.hold(WEBHOOK);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    app.discord.sent(0).await;
    app.clock.advance(SEND_TURN);
    store.wait_for_saved(1).await;
    app.discord.release(WEBHOOK);

    let (result, success): (String, bool) =
        sqlx::query_as("SELECT result, success FROM broadcast_delivery_attempts")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(result, "Discord request timed out");
    assert!(!success);
    assert!(claim_ids(&app.data, Sender::Webhook).await.is_empty());

    app.clock.advance(Duration::from_secs(5));
    store.wait_for_saved(2).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_to(WEBHOOK).len(), 2);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn paused_guard_allows_expiry_but_leaves_unstarted_targets_alone(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let expired = app
        .data
        .claim_webhook_targets("expired", 1, Duration::ZERO, Duration::ZERO, false)
        .await
        .unwrap()
        .unwrap();
    let client = DiscordClient::with_origin_and_state(
        app.discord.origin.clone(),
        DiscordState::new(
            InvalidRequestGuard::new(app.clock.clone()),
            app.clock.clone(),
        ),
    );
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let shutdown = CancellationToken::new();
    let worker = Worker {
        shutdown: shutdown.clone(),
        task: tokio::spawn({
            let store = store.clone();
            async move {
                crate::webhook_sender::run(store, client, shutdown)
                    .await
                    .unwrap();
            }
        }),
    };

    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_count(), 0);
    assert_eq!(store.saved_count.load(Ordering::SeqCst), 1);
    let remaining = claim_ids(&app.data, Sender::Webhook).await;
    assert_eq!(remaining.len(), 104);
    assert!(!remaining.contains(&expired.targets[0].guild_id));
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn expiry_claims_preserve_an_active_lease(pool: sqlx::PgPool) {
    let data = Data::from_pool(pool);
    start_broadcast(&data).await;
    let owned = data
        .claim_webhook_targets("owner", 1, Duration::from_secs(60), Duration::ZERO, false)
        .await
        .unwrap()
        .unwrap();
    assert!(
        data.claim_webhook_targets(
            "cleanup",
            16,
            Duration::from_secs(60),
            DELIVERY_TIMEOUT,
            true
        )
        .await
        .unwrap()
        .is_none()
    );
    let result = outcome(
        owned.targets.into_iter().next().unwrap(),
        "owner",
        DeliveryStatus::Succeeded,
    );
    assert_eq!(data.finish_webhook_claims(&[result]).await.unwrap(), 1);
    assert_completion(&data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn a_stalled_429_body_does_not_stall_healthy_deliveries(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let server = crate::discord_guard_tests::stalled_body::Server::start(
        "X-RateLimit-Bucket: bucket\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Reset-After: 60\r\n",
        r#"{"retry_after":60}"#,
    )
    .await;
    let store = test_store(
        &app.data,
        Duration::from_secs(60),
        Duration::from_millis(500),
        0,
    );
    let worker = Worker::start(Sender::Webhook, store.clone(), server.origin.clone());

    store.wait_for_saved(105).await;
    store.advance(Duration::from_secs(1)).await;
    store.wait_for_saved(106).await;
    worker.stop().await;

    assert_completion(&app.data, "104 succeeded, 1 failed, 0 disabled").await;
}
