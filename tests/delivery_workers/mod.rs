mod claims;
mod client;
mod leases;
mod load;
mod messages;
mod simple;
mod store;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::{sync::Notify, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    broadcast::{BroadcastCandidate, StartBroadcast, StartBroadcastResult},
    dashboard::DashboardReadStore,
    data::Data,
    delivery::DELIVERY_TIMEOUT,
    discord::{DiscordBotClient, DiscordClient, DiscordState, guard::InvalidRequestGuard},
    game_review::{GameReview, review_game},
    imports::{Game, Import, Price},
    legacy_sender::{self, LegacyDeliveryStore},
    push::AdminNotificationStore,
    test_app::{TestApp, fake_discord::Answer},
    webhook_sender::{self, WebhookDeliveryStore},
};
use store::TestStore;

#[derive(Clone, Copy, Debug)]
enum Sender {
    Webhook,
    Message,
}

struct Worker {
    shutdown: CancellationToken,
    task: JoinHandle<()>,
}

impl Worker {
    fn start(sender: Sender, store: TestStore, origin: Url) -> Self {
        let shutdown = CancellationToken::new();
        let token = shutdown.clone();
        let task = tokio::spawn(async move {
            let guard = InvalidRequestGuard::new(store.data.clock().clone());
            guard.load(&store.data).await.unwrap();
            let state = DiscordState::new(guard.clone(), store.data.clock().clone());
            let checkpoint_shutdown = CancellationToken::new();
            let data = store.data.clone();
            let (_, checkpoint) = tokio::join!(
                async {
                    match sender {
                        Sender::Webhook => webhook_sender::run(
                            store,
                            DiscordClient::with_origin_and_state(origin, state),
                            token,
                        )
                        .await
                        .unwrap(),
                        Sender::Message => legacy_sender::run(
                            store,
                            DiscordBotClient::with_origin_and_state(origin, "test-token", state),
                            token,
                        )
                        .await
                        .unwrap(),
                    }
                    checkpoint_shutdown.cancel();
                },
                guard.persist_until(&data, checkpoint_shutdown.clone())
            );
            checkpoint.unwrap();
        });
        Self { shutdown, task }
    }

    async fn stop(mut self) {
        self.shutdown.cancel();
        (&mut self.task).await.unwrap();
    }

    async fn crash(mut self) {
        self.task.abort();
        assert!((&mut self.task).await.unwrap_err().is_cancelled());
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn test_store(
    data: &Data,
    lease_duration: Duration,
    delivery_timeout: Duration,
    failed_writes: usize,
) -> TestStore {
    TestStore {
        data: data.clone(),
        lease_duration,
        delivery_timeout,
        failed_writes: Arc::new(AtomicUsize::new(failed_writes)),
        failed_lock_acquires: Arc::new(AtomicUsize::new(0)),
        write_delay: Duration::ZERO,
        write_reply_delay: Duration::ZERO,
        claim_delay: Duration::ZERO,
        is_claiming: Arc::new(AtomicBool::new(true)),
        progress: Arc::new(Notify::new()),
        is_idle: Arc::new(AtomicBool::new(false)),
        saved_count: Arc::new(AtomicUsize::new(0)),
        claim_calls: Arc::new(AtomicUsize::new(0)),
        write_calls: Arc::new(AtomicUsize::new(0)),
        lock_acquires: Arc::new(AtomicUsize::new(0)),
        is_write_reply_lost: Arc::new(AtomicBool::new(false)),
        lock_lost: Arc::new(Notify::new()),
    }
}

async fn start_broadcast(data: &Data) {
    let now = data.clock().utc();
    crate::imports::import_games(
        data,
        Import {
            games: vec![Game {
                name: "game".to_owned(),
                display_name: "A game".to_owned(),
                image_url: "https://images.example/game.jpg".to_owned(),
                path: "/p/game".to_owned(),
                starts_at: now - chrono::Duration::hours(1),
                ends_at: now + chrono::Duration::days(1),
                prices: vec![Price {
                    currency_code: "USD".to_owned(),
                    amount_minor: 2999,
                }],
            }],
        },
    )
    .await
    .unwrap();
    let notification = data
        .claim_admin_notification("setup")
        .await
        .unwrap()
        .unwrap();
    data.complete_admin_notification(&notification.id, "setup", None)
        .await
        .unwrap();
    let game = data.dashboard_games(None, 1).await.unwrap().games.remove(0);
    review_game(
        data,
        GameReview::ApproveGame {
            game_id: game.id.clone(),
        },
    )
    .await
    .unwrap();
    let result = crate::broadcast::start_broadcast(
        data,
        StartBroadcast {
            candidates: vec![BroadcastCandidate {
                game_id: game.id.clone(),
                content_version: game.content_version,
                giveaway_version: game.giveaway_version,
            }],
            game_ids: vec![game.id],
            approved_by: "admin".to_owned(),
        },
    )
    .await
    .unwrap();
    assert_eq!(result, StartBroadcastResult::Started);
}

async fn assert_completion(data: &Data, body: &str) {
    crate::broadcast::advance_broadcasts(data).await.unwrap();
    assert!(data.current_broadcast().await.unwrap().is_none());
    let notification = data
        .claim_admin_notification("completion")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(notification.body, body);
}

async fn claim_ids(data: &Data, sender: Sender) -> Vec<String> {
    let mut ids: Vec<String> = match sender {
        Sender::Webhook => data
            .claim_webhook_targets(
                "inspection",
                200,
                Duration::from_secs(60),
                DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .map_or_else(Vec::new, |batch| {
                batch
                    .targets
                    .into_iter()
                    .map(|target| target.guild_id)
                    .collect()
            }),
        Sender::Message => data
            .claim_message_targets(
                "inspection",
                200,
                Duration::from_secs(60),
                DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .map_or_else(Vec::new, |batch| {
                batch
                    .targets
                    .into_iter()
                    .map(|target| target.guild_id)
                    .collect()
            }),
    };
    ids.sort();
    ids
}

const STUCK: &str = "000";

fn stuck_rate_limit() -> Answer {
    Answer::RateLimit {
        is_global: false,
        retry_after: 3600.0,
    }
}

async fn wait_for_bot_sends(app: &TestApp, count: usize) {
    for window_end in (32..count).step_by(32) {
        app.discord.sent(window_end - 1).await;
        app.clock.advance(Duration::from_secs(1));
    }
    app.discord.sent(count - 1).await;
}

async fn is_legacy_lock_held(app: &TestApp) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND granted)",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap()
}

fn spawn_legacy_sender(
    app: &TestApp,
    store: TestStore,
    shutdown: CancellationToken,
) -> JoinHandle<Result<(), legacy_sender::LegacySenderError>> {
    tokio::spawn(legacy_sender::run(store, app.bot.clone(), shutdown))
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_worker_guilds.sql")
)]
async fn message_results_survive_crash_while_another_send_is_stuck(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.hold(STUCK);
    let store = test_store(&app.data, Duration::from_secs(2), DELIVERY_TIMEOUT, 1);
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

    app.discord.sent(3).await;
    let mut refills = 0;
    while store.saved_count.load(Ordering::SeqCst) < 16 {
        refills += 1;
        assert!(refills <= 20, "the stuck request blocked saving results");
        app.clock.advance(Duration::from_millis(100));
        app.clock
            .sleeping_until(app.clock.now() + Duration::from_millis(100))
            .await;
    }
    let saved = store.saved_count.load(Ordering::SeqCst);
    worker.crash().await;
    app.clock.advance(Duration::from_secs(2));

    let remaining = claim_ids(&app.data, Sender::Message).await;
    assert_eq!(remaining.len(), 105 - saved);
    assert!(remaining.contains(&format!("guild-{STUCK}")));
    assert_eq!(app.discord.sent_to(STUCK).len(), 1);
}

async fn rate_limits_do_not_stall_broadcasts(pool: sqlx::PgPool, sender: Sender) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(STUCK, [stuck_rate_limit()]);
    let store = test_store(
        &app.data,
        Duration::from_secs(60),
        Duration::from_secs(12),
        0,
    );
    let worker = Worker::start(sender, store.clone(), app.discord.origin.clone());

    if let Sender::Message = sender {
        wait_for_bot_sends(&app, 105).await;
    }
    store.wait_for_saved(105).await;
    worker.stop().await;
    assert!(claim_ids(&app.data, sender).await.is_empty());

    app.clock.advance(Duration::from_secs(12));
    let expired = match sender {
        Sender::Webhook => {
            let batch = app
                .data
                .claim_webhook_targets(
                    "expired",
                    200,
                    Duration::from_secs(60),
                    DELIVERY_TIMEOUT,
                    false,
                )
                .await
                .unwrap()
                .unwrap();
            app.data.release_webhook_targets("expired").await.unwrap();
            batch
                .targets
                .iter()
                .map(|target| (target.attempt_count, target.deadline))
                .collect::<Vec<_>>()
        }
        Sender::Message => {
            let batch = app
                .data
                .claim_message_targets(
                    "expired",
                    200,
                    Duration::from_secs(60),
                    DELIVERY_TIMEOUT,
                    false,
                )
                .await
                .unwrap()
                .unwrap();
            app.data.release_message_targets("expired").await.unwrap();
            batch
                .targets
                .iter()
                .map(|target| (target.attempt_count, target.deadline))
                .collect::<Vec<_>>()
        }
    };
    let [(attempt_count, deadline)] = expired[..] else {
        panic!(
            "only the rate-limited target should be left, got {}",
            expired.len()
        );
    };
    assert_eq!(attempt_count, 0);
    assert!(deadline <= app.clock.now());

    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(sender, store.clone(), app.discord.origin.clone());
    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(
        app.discord.sent_count(),
        105,
        "expired targets must not send again"
    );
    assert_completion(&app.data, "104 succeeded, 1 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn webhook_rate_limit_is_deferred_then_expires_after_restart(pool: sqlx::PgPool) {
    rate_limits_do_not_stall_broadcasts(pool, Sender::Webhook).await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_worker_guilds.sql")
)]
async fn message_rate_limit_is_deferred_then_expires_after_restart(pool: sqlx::PgPool) {
    rate_limits_do_not_stall_broadcasts(pool, Sender::Message).await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_worker_guilds.sql")
)]
async fn message_shutdown_keeps_ownership_until_results_are_saved(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(STUCK, [stuck_rate_limit()]);
    app.discord.hold(STUCK);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

    app.discord.sent(3).await;
    worker.shutdown.cancel();
    assert!(is_legacy_lock_held(&app).await);
    app.discord.release(STUCK);
    worker.stop().await;

    drop(app.data.acquire_legacy_sender_lock().await.unwrap());
    assert_eq!(app.discord.sent_count(), 4);
    assert_eq!(store.saved_count.load(Ordering::SeqCst), 4);
    assert_eq!(claim_ids(&app.data, Sender::Message).await.len(), 101);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_worker_guilds.sql")
)]
async fn message_lost_lock_saves_results_and_recovers(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(STUCK, [stuck_rate_limit()]);
    app.discord.hold(STUCK);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let shutdown = CancellationToken::new();
    let sender = spawn_legacy_sender(&app, store.clone(), shutdown.clone());

    app.discord.sent(3).await;
    store.lock_lost.notify_one();
    drop(app.data.acquire_legacy_sender_lock().await.unwrap());
    app.discord.release(STUCK);
    store.wait_for_saved(4).await;

    app.clock
        .sleeping_until(app.clock.now() + Duration::from_secs(1))
        .await;
    app.clock.advance(Duration::from_secs(1));
    store.wait_for_lock_acquires(2).await;
    store.wait_for_saved(8).await;

    shutdown.cancel();
    sender.await.unwrap().unwrap();
    let status: String =
        sqlx::query_scalar("SELECT status FROM broadcast_targets WHERE guild_id = 'guild-000'")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_ne!(status, "sending");
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_sender_guild.sql")
)]
async fn message_failed_lock_acquire_recovers_without_stopping(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    store.failed_lock_acquires.store(2, Ordering::SeqCst);
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

    for _ in 0..2 {
        app.clock
            .sleeping_until(app.clock.now() + Duration::from_secs(1))
            .await;
        app.clock.advance(Duration::from_secs(1));
    }
    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(store.lock_acquires.load(Ordering::SeqCst), 1);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}
