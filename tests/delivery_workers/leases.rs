use std::{sync::atomic::Ordering, time::Duration};

use reqwest::StatusCode;

use super::{Sender, Worker, assert_completion, claim_ids, start_broadcast, test_store};
use crate::{
    data::Data,
    delivery::{DELIVERY_TIMEOUT, DeliveryStatus},
    legacy_sender::{LegacyDeliveryStore, MessageClaimResult, MessageTarget, MessageTargetResult},
    test_app::{TestApp, fake_discord::Answer},
};

const THREAD: &str = "500000000000000020";
const STUCK: &str = "000";

async fn inspect_one(data: &Data) -> MessageTarget {
    data.claim_message_targets(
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

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_worker_guilds.sql")
)]
async fn message_refills_free_slots_while_one_request_is_stuck(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.hold(STUCK);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

    app.discord.sent(3).await;
    let mut refills = 0;
    while app.discord.sent_count() < 25 {
        refills += 1;
        assert!(refills <= 20, "the stuck request blocked refills");
        app.clock.advance(Duration::from_millis(100));
        app.clock
            .sleeping_until(app.clock.now() + Duration::from_millis(100))
            .await;
    }
    app.clock.advance(Duration::from_secs(1));
    store.wait_for_saved(24).await;
    worker.crash().await;

    assert!(store.write_calls.load(Ordering::SeqCst) < 10);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_sender_guild.sql")
)]
async fn message_short_429_is_saved_without_an_internal_retry(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(
        THREAD,
        [Answer::RateLimit {
            is_global: false,
            retry_after: 0.25,
        }],
    );
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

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
    fixtures("../fixtures/message_sender_guild.sql")
)]
async fn message_failed_writes_are_bounded_and_leave_claims_for_recovery(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let store = test_store(
        &app.data,
        Duration::from_secs(4),
        DELIVERY_TIMEOUT,
        usize::MAX,
    );
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

    store.wait_for_writes(2).await;
    store.idle().await;
    worker.stop().await;
    assert_eq!(store.write_calls.load(Ordering::SeqCst), 2);
    assert_eq!(store.saved_count.load(Ordering::SeqCst), 0);
    assert!(claim_ids(&app.data, Sender::Message).await.is_empty());

    app.clock.advance(Duration::from_secs(4));
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());
    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_count(), 2);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_sender_guild.sql")
)]
async fn message_lease_expiry_stops_http_without_renewal(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    super::messages::start_eleven_games(&app.data).await;
    app.discord.hold(THREAD);
    let store = test_store(
        &app.data,
        Duration::from_millis(500),
        DELIVERY_TIMEOUT,
        usize::MAX,
    );
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

    app.discord.sent(0).await;
    store.is_claiming.store(false, Ordering::SeqCst);
    app.clock.advance(Duration::from_secs(1));
    let batch = app
        .data
        .claim_message_targets(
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
    app.discord.release(THREAD);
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
    fixtures("../fixtures/message_sender_guild.sql")
)]
async fn message_non_discord_404_retries_without_disabling_the_guild(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(
        THREAD,
        [
            Answer::Status(StatusCode::NOT_FOUND, "<html>Proxy 404</html>"),
            Answer::Accepted,
        ],
    );
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    store.advance(Duration::from_secs(5)).await;
    store.wait_for_saved(2).await;
    worker.stop().await;

    assert_eq!(app.discord.sent_to(THREAD).len(), 2);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_worker_guilds.sql")
)]
async fn due_message_retry_is_not_starved_behind_fresh_targets(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let first = app
        .data
        .claim_message_targets("first", 1, Duration::from_secs(60), DELIVERY_TIMEOUT, false)
        .await
        .unwrap()
        .unwrap();
    let target = first.targets.into_iter().next().unwrap();
    let retried_guild = target.guild_id.clone();
    app.clock.advance(Duration::from_secs(5));
    app.data
        .finish_message_claims(&[MessageClaimResult {
            lease_owner: "first".to_owned(),
            result: MessageTargetResult {
                attempt_id: uuid::Uuid::now_v7().to_string(),
                broadcast_id: target.broadcast_id,
                guild_id: target.guild_id,
                channel_id: target.channel_id,
                thread_id: target.thread_id,
                next_message_index: target.next_message_index,
                status: DeliveryStatus::Deferred,
                status_code: None,
                detail: "Waiting for Discord rate limit".to_owned(),
                retry_after: Duration::ZERO,
            },
        }])
        .await
        .unwrap();

    let next = app
        .data
        .claim_message_targets("next", 4, Duration::from_secs(60), DELIVERY_TIMEOUT, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.targets.len(), 4);
    assert!(
        next.targets
            .iter()
            .any(|target| target.guild_id == retried_guild),
        "a due retry must not wait behind all fresh targets"
    );
}
