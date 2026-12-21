use std::{collections::HashSet, sync::atomic::Ordering, time::Duration};

use reqwest::StatusCode;
use serde_json::json;

use super::{Sender, Worker, assert_completion, start_broadcast, test_store};
use crate::{
    broadcast::{BroadcastCandidate, StartBroadcast, StartBroadcastResult},
    dashboard::DashboardReadStore,
    data::Data,
    delivery::DELIVERY_TIMEOUT,
    game_review::{GameReview, review_game},
    imports::{Game, Import, Price},
    push::AdminNotificationStore,
    test_app::{
        TestApp,
        fake_discord::{Answer, Sent},
    },
};

pub(super) async fn start_eleven_games(data: &Data) {
    let starts_at = data.clock().utc() - chrono::Duration::hours(1);
    crate::imports::import_games(
        data,
        Import {
            games: (0..11)
                .map(|index| Game {
                    name: format!("game-{index:02}"),
                    display_name: format!("Game {index:02}"),
                    image_url: format!("https://images.example/{index}.jpg"),
                    path: format!("/p/game-{index}"),
                    starts_at,
                    ends_at: starts_at + chrono::Duration::days(1),
                    prices: vec![Price {
                        currency_code: "USD".to_owned(),
                        amount_minor: 2999,
                    }],
                })
                .collect(),
        },
    )
    .await
    .unwrap();
    let import = data.pending_game_imports().await.unwrap().remove(0);
    review_game(
        data,
        GameReview::ApproveImport {
            import_id: import.id,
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
    let games = data.eligible_broadcast_games().await.unwrap();
    assert_eq!(
        crate::broadcast::start_broadcast(
            data,
            StartBroadcast {
                candidates: games
                    .iter()
                    .map(|game| BroadcastCandidate {
                        game_id: game.id.clone(),
                        content_version: game.content_version,
                        giveaway_version: game.giveaway_version,
                    })
                    .collect(),
                game_ids: games.into_iter().map(|game| game.id).collect(),
                approved_by: "admin".to_owned(),
            }
        )
        .await
        .unwrap(),
        StartBroadcastResult::Started
    );
}

const WEBHOOK: &str = "600000000000000010";
const THREAD: &str = "500000000000000020";

fn destination(sender: Sender) -> &'static str {
    match sender {
        Sender::Webhook => WEBHOOK,
        Sender::Message => THREAD,
    }
}

fn assert_eleven_games_in_two_messages(messages: &[Sent]) {
    let [first, second] = messages else {
        panic!("expected two messages, got {}", messages.len());
    };
    assert_eq!(first.body["embeds"].as_array().unwrap().len(), 10);
    assert!(first.body["content"].as_str().unwrap().starts_with("<@&"));
    assert_eq!(
        first.body["allowed_mentions"]["roles"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(second.body["embeds"].as_array().unwrap().len(), 1);
    assert!(second.body["content"].is_null());
    assert_eq!(
        second.body["allowed_mentions"],
        json!({"parse": [], "roles": []})
    );
    let titles: HashSet<_> = messages
        .iter()
        .flat_map(|message| message.body["embeds"].as_array().unwrap())
        .map(|embed| embed["title"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        titles,
        (0..11).map(|index| format!("Game {index:02}")).collect()
    );
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn webhook_cooldown_resumes_at_the_next_message(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_eleven_games(&app.data).await;
    app.discord
        .answer(WEBHOOK, [Answer::AcceptedWithCooldown(6.0)]);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    store.advance(Duration::from_secs(5)).await;
    store.idle().await;
    assert_eq!(app.discord.sent_to(WEBHOOK).len(), 1);
    store.advance(Duration::from_secs(1)).await;
    store.wait_for_saved(2).await;
    worker.stop().await;

    assert_eleven_games_in_two_messages(&app.discord.sent_to(WEBHOOK));
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_sender_guild.sql")
)]
async fn message_cooldown_resumes_at_the_next_message(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_eleven_games(&app.data).await;
    app.discord
        .answer(THREAD, [Answer::AcceptedWithCooldown(6.0)]);
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    store.advance(Duration::from_secs(5)).await;
    store.idle().await;
    assert_eq!(app.discord.sent_to(THREAD).len(), 1);
    store.advance(Duration::from_secs(1)).await;
    store.wait_for_saved(2).await;
    worker.stop().await;

    assert_eleven_games_in_two_messages(&app.discord.sent_to(THREAD));
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

async fn later_server_error_does_not_repeat_the_first_message(pool: sqlx::PgPool, sender: Sender) {
    let app = TestApp::start(pool).await;
    start_eleven_games(&app.data).await;
    app.discord.answer(
        destination(sender),
        [
            Answer::Accepted,
            Answer::Status(StatusCode::BAD_GATEWAY, ""),
            Answer::Accepted,
        ],
    );
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(sender, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    store.advance(Duration::from_secs(5)).await;
    store.wait_for_saved(2).await;
    worker.stop().await;

    let sent = app.discord.sent_to(destination(sender));
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[1].body, sent[2].body);
    assert_eleven_games_in_two_messages(&[sent[0].clone(), sent[2].clone()]);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn webhook_later_server_error_does_not_repeat_the_first_message(pool: sqlx::PgPool) {
    later_server_error_does_not_repeat_the_first_message(pool, Sender::Webhook).await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_sender_guild.sql")
)]
async fn message_later_server_error_does_not_repeat_the_first_message(pool: sqlx::PgPool) {
    later_server_error_does_not_repeat_the_first_message(pool, Sender::Message).await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn webhook_retries_one_failed_write_at_once(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 1);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(store.write_calls.load(Ordering::SeqCst), 2);
    assert_eq!(app.discord.sent_to(WEBHOOK).len(), 1);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_sender_guild.sql")
)]
async fn message_retries_one_failed_write_at_once(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 1);
    let worker = Worker::start(Sender::Message, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    worker.stop().await;

    assert_eq!(store.write_calls.load(Ordering::SeqCst), 2);
    assert_eq!(app.discord.sent_to(THREAD).len(), 1);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}

async fn an_everyone_role_mentions_everyone(pool: sqlx::PgPool, sender: Sender) {
    let app = TestApp::start(pool).await;
    sqlx::query("UPDATE discord_guilds SET role_id = '1'")
        .execute(&app.pool)
        .await
        .unwrap();
    start_eleven_games(&app.data).await;
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(sender, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    worker.stop().await;

    let first = app.discord.sent(0).await;
    assert_eq!(first.body["content"], "@everyone");
    assert_eq!(
        first.body["allowed_mentions"],
        json!({"parse": ["everyone"], "roles": []})
    );
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn webhook_everyone_role_mentions_everyone(pool: sqlx::PgPool) {
    an_everyone_role_mentions_everyone(pool, Sender::Webhook).await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_sender_guild.sql")
)]
async fn message_everyone_role_mentions_everyone(pool: sqlx::PgPool) {
    an_everyone_role_mentions_everyone(pool, Sender::Message).await;
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_sender_guild.sql")
)]
async fn deferred_webhook_rate_limits_do_not_record_delivery_attempts(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    start_broadcast(&app.data).await;
    app.discord.answer(
        WEBHOOK,
        [
            Answer::RateLimit {
                is_global: false,
                retry_after: 4.0,
            },
            Answer::Accepted,
        ],
    );
    let store = test_store(&app.data, Duration::from_secs(60), DELIVERY_TIMEOUT, 0);
    let worker = Worker::start(Sender::Webhook, store.clone(), app.discord.origin.clone());

    store.wait_for_saved(1).await;
    let attempts_after_defer: i64 =
        sqlx::query_scalar("SELECT count(*) FROM broadcast_delivery_attempts")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(attempts_after_defer, 0);

    store.advance(Duration::from_secs(4)).await;
    store.wait_for_saved(2).await;
    worker.stop().await;

    let attempts_after_success: i64 =
        sqlx::query_scalar("SELECT count(*) FROM broadcast_delivery_attempts")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(attempts_after_success, 1);
    assert_completion(&app.data, "1 succeeded, 0 failed, 0 disabled").await;
}
