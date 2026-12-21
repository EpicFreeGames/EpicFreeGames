use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use reqwest::header::{HeaderMap, HeaderValue};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{
        Router, StatusCode, path_param_segment,
        response::{IntoResponse as _, Response},
        route,
    },
};
use url::Url;

use super::start_broadcast;
use crate::{
    data::Data,
    discord::{DiscordBotClient, DiscordClient, DiscordState, guard::InvalidRequestGuard},
    legacy_sender, webhook_sender,
};

struct LoadDiscord {
    requests: AtomicUsize,
    retried: Mutex<HashSet<u64>>,
}

#[route(POST "/api/v10/webhooks/{destination}/{token}")]
async fn load_webhook(cx: &Cx) -> Result<Response> {
    load_respond(cx, 10015, "Unknown Webhook", StatusCode::NOT_FOUND).await
}

#[route(POST "/api/v10/channels/{destination}/messages")]
async fn load_message(cx: &Cx) -> Result<Response> {
    load_respond(cx, 50013, "Missing Permissions", StatusCode::FORBIDDEN).await
}

async fn load_respond(
    cx: &Cx,
    error_code: i64,
    error_message: &str,
    error_status: StatusCode,
) -> Result<Response> {
    let fake: &Arc<LoadDiscord> = app_context(cx);
    fake.requests.fetch_add(1, Ordering::Relaxed);
    let destination = path_param_segment(cx, "destination");
    let number: u64 = destination.parse().unwrap();
    tokio::time::sleep(Duration::from_millis(150 + number * 37 % 200)).await;

    let mut headers = HeaderMap::new();
    headers.insert(
        "x-ratelimit-bucket",
        HeaderValue::try_from(format!("bucket-{destination}")).unwrap(),
    );
    headers.insert("x-ratelimit-limit", HeaderValue::from_static("5"));
    headers.insert("x-ratelimit-remaining", HeaderValue::from_static("4"));
    headers.insert("x-ratelimit-reset-after", HeaderValue::from_static("2"));
    if number.is_multiple_of(33) {
        return (
            error_status,
            headers,
            format!("{{\"code\":{error_code},\"message\":\"{error_message}\"}}"),
        )
            .into_response(cx);
    }
    if number.is_multiple_of(97) && fake.retried.lock().unwrap().insert(number) {
        return (StatusCode::BAD_GATEWAY, headers, "upstream error").into_response(cx);
    }
    if number.is_multiple_of(101) && fake.retried.lock().unwrap().insert(number) {
        headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
        headers.insert("x-ratelimit-reset-after", HeaderValue::from_static("0.5"));
        headers.insert("retry-after", HeaderValue::from_static("0.5"));
        return (
            StatusCode::TOO_MANY_REQUESTS,
            headers,
            r#"{"retry_after":0.5,"global":false}"#,
        )
            .into_response(cx);
    }
    (StatusCode::NO_CONTENT, headers).into_response(cx)
}

fn guild_count(name: &str, default: i64) -> i64 {
    std::env::var(name).map_or(default, |value| value.parse().unwrap())
}

#[ignore = "load test, run with --ignored --nocapture"]
#[sqlx::test(migrations = "./migrations")]
async fn load_one_game_broadcast(pool: sqlx::PgPool) {
    let webhook_guilds = guild_count("LOAD_WEBHOOK_GUILDS", 120_000);
    let message_guilds = guild_count("LOAD_MESSAGE_GUILDS", 10_000);
    let data = Data::from_pool(pool.clone());
    sqlx::query(
        "INSERT INTO discord_guilds (id, discord_id, role_id, webhook_id, webhook_token, channel_id, created_at)
         SELECT 'guild-' || id, 'discord-' || id, 'role-' || id,
                CASE WHEN id < $1 THEN id::text END,
                CASE WHEN id < $1 THEN 'secret' END,
                CASE WHEN id >= $1 THEN id::text END,
                now()
         FROM generate_series(0, $1 + $2 - 1) AS id",
    )
    .bind(webhook_guilds)
    .bind(message_guilds)
    .execute(&pool)
    .await
    .unwrap();

    let started_at = Instant::now();
    start_broadcast(&data).await;
    println!(
        "queued {webhook_guilds} webhook and {message_guilds} message targets in {:.1?}",
        started_at.elapsed()
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!(
        "http://{}/api/v10/",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let fake = Arc::new(LoadDiscord {
        requests: AtomicUsize::new(0),
        retried: Mutex::new(HashSet::new()),
    });
    let router = Router::builder()
        .app_context(Arc::clone(&fake))
        .route(load_webhook)
        .route(load_message)
        .build();
    let server = tokio::spawn(async move { topcoat::serve(listener, router).await.unwrap() });

    let guard = InvalidRequestGuard::new(crate::clock::Clock::System);
    guard.load(&data).await.unwrap();
    let state = DiscordState::new(guard.clone(), crate::clock::Clock::System);
    let shutdown = CancellationToken::new();
    let webhooks = tokio::spawn(webhook_sender::run(
        data.clone(),
        DiscordClient::with_origin_and_state(origin.clone(), state.clone()),
        shutdown.clone(),
    ));
    let messages = tokio::spawn(legacy_sender::run(
        data.clone(),
        DiscordBotClient::with_origin_and_state(origin, "test-token", state),
        shutdown.clone(),
    ));
    let checkpoint = tokio::spawn({
        let data = data.clone();
        let shutdown = shutdown.clone();
        async move { guard.persist_until(&data, shutdown).await }
    });

    let started_at = Instant::now();
    let mut last_requests = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT delivery_type, status, count(*)
             FROM broadcast_targets
             GROUP BY delivery_type, status
             ORDER BY delivery_type, status",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let requests = fake.requests.load(Ordering::Relaxed);
        let counts = rows
            .iter()
            .map(|(delivery_type, status, count)| format!("{delivery_type} {status} {count}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "{:>5.0}s  {:>4.0} req/s  {counts}",
            started_at.elapsed().as_secs_f64(),
            (requests - last_requests) as f64 / 10.0,
        );
        last_requests = requests;
        let is_done = rows
            .iter()
            .all(|(_, status, _)| status != "pending" && status != "sending");
        if is_done {
            assert!(
                rows.iter().all(|(_, status, _)| status != "failed"),
                "unexpected failed targets: {counts}"
            );
            break;
        }
    }

    let retried = fake.retried.lock().unwrap().len();
    let total_requests = fake.requests.load(Ordering::Relaxed);
    println!(
        "finished in {:.0?}, {total_requests} requests ({retried} retried)",
        started_at.elapsed()
    );
    assert_eq!(
        total_requests,
        (webhook_guilds + message_guilds) as usize + retried
    );
    shutdown.cancel();
    webhooks.await.unwrap().unwrap();
    messages.await.unwrap().unwrap();
    checkpoint.await.unwrap().unwrap();
    server.abort();
}
