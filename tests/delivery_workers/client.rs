use std::time::Duration;

use reqwest::StatusCode;
use tokio::task::JoinHandle;

use crate::{
    discord::{
        AllowedMentions, AttemptOutcome, DiscordResponse, Message, RequestError,
        guard::SendDecision,
    },
    test_app::{TestApp, fake_discord::Answer},
};

fn message() -> Message {
    Message {
        content: None,
        allowed_mentions: AllowedMentions::default(),
        flags: None,
        embeds: Vec::new(),
    }
}

fn rate_limit(retry_after: f64) -> Answer {
    Answer::RateLimit {
        is_global: false,
        retry_after,
    }
}

fn global_rate_limit(retry_after: f64) -> Answer {
    Answer::RateLimit {
        is_global: true,
        retry_after,
    }
}

fn send_message(
    app: &TestApp,
    channel_id: &'static str,
    timeout: Duration,
) -> JoinHandle<Result<DiscordResponse, RequestError>> {
    let bot = app.bot.clone();
    let deadline = app.clock.now() + timeout;
    let body = message();
    tokio::spawn(async move {
        bot.create_message_with_retry(channel_id, &body, deadline)
            .await
    })
}

#[sqlx::test(migrations = "./migrations")]
async fn a_webhook_429_is_returned_once_and_blocks_later_sends(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.discord.answer("webhook-1", [rate_limit(3600.0)]);
    let message = message();
    let send = |timeout| {
        app.bot.webhooks().execute_webhook_once(
            "webhook-1",
            "token",
            None,
            &message,
            app.clock.now() + timeout,
        )
    };

    let AttemptOutcome::Response(response) = send(Duration::from_secs(1)).await.unwrap() else {
        panic!("the first send must reach Discord");
    };
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    let AttemptOutcome::Blocked(SendDecision::WaitUntil(retry_at)) =
        send(Duration::from_secs(1)).await.unwrap()
    else {
        panic!("the cooldown must block the next send");
    };
    assert_eq!(retry_at, app.clock.now() + Duration::from_secs(3600));
    assert!(matches!(
        send(Duration::ZERO).await,
        Err(RequestError::Deadline)
    ));
    assert_eq!(app.discord.sent_to("webhook-1").len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_bot_message_gives_up_on_a_long_cooldown(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.discord.answer("channel-1", [rate_limit(3600.0)]);

    let first = send_message(&app, "channel-1", Duration::from_secs(1));
    assert!(matches!(
        first.await.unwrap(),
        Err(RequestError::RateLimited {
            status: Some(StatusCode::TOO_MANY_REQUESTS),
            ..
        })
    ));
    let second = send_message(&app, "channel-1", Duration::from_secs(2));
    let result = second.await.unwrap();
    let Err(RequestError::RateLimited {
        retry_after,
        status: None,
    }) = result
    else {
        panic!("the second send must report the remaining cooldown: {result:?}");
    };
    assert_eq!(retry_after, Duration::from_secs(3600));
    assert_eq!(app.discord.sent_to("channel-1").len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_bot_message_retries_short_cooldowns_until_its_deadline(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.discord.answer("channel-1", [rate_limit(0.25)]);

    let send = send_message(&app, "channel-1", Duration::from_secs(1));
    for _ in 0..3 {
        app.clock
            .sleeping_until(app.clock.now() + Duration::from_millis(250))
            .await;
        app.clock.advance(Duration::from_millis(250));
    }

    assert!(matches!(
        send.await.unwrap(),
        Err(RequestError::RateLimited {
            status: Some(StatusCode::TOO_MANY_REQUESTS),
            ..
        })
    ));
    assert_eq!(app.discord.sent_to("channel-1").len(), 4);
}

async fn overlapping_global_cooldowns(
    pool: sqlx::PgPool,
    first_wait: f64,
    second_wait: f64,
    gap: Duration,
) {
    let app = TestApp::start(pool).await;
    app.discord
        .answer("channel-1", [global_rate_limit(first_wait)]);
    app.discord
        .answer("channel-2", [global_rate_limit(second_wait)]);
    app.discord.hold("channel-1");
    app.discord.hold("channel-2");
    let started = app.clock.now();
    let first = send_message(&app, "channel-1", gap + Duration::from_millis(500));
    let second = send_message(&app, "channel-2", gap + Duration::from_millis(500));
    app.discord.sent(1).await;

    app.discord.release("channel-1");
    assert!(matches!(
        first.await.unwrap(),
        Err(RequestError::RateLimited {
            status: Some(_),
            ..
        })
    ));
    app.clock.advance(gap);
    app.discord.release("channel-2");
    assert!(matches!(
        second.await.unwrap(),
        Err(RequestError::RateLimited {
            status: Some(_),
            ..
        })
    ));

    let cooldown_ends_at = (started + Duration::from_secs_f64(first_wait))
        .max(started + gap + Duration::from_secs_f64(second_wait));
    let mut next = send_message(&app, "channel-3", Duration::from_secs(10));
    tokio::select! {
        () = app.clock.sleeping_until(cooldown_ends_at) => {}
        result = &mut next => panic!("sent during the global cooldown: {result:?}"),
    }
    app.clock.advance(cooldown_ends_at - app.clock.now());
    assert!(next.await.unwrap().unwrap().status.is_success());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_shorter_global_429_does_not_shorten_the_wait(pool: sqlx::PgPool) {
    overlapping_global_cooldowns(pool, 3.0, 1.0, Duration::from_millis(100)).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn a_longer_global_429_extends_the_wait(pool: sqlx::PgPool) {
    overlapping_global_cooldowns(pool, 1.0, 3.0, Duration::from_millis(100)).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn a_later_shorter_global_429_can_still_end_later(pool: sqlx::PgPool) {
    overlapping_global_cooldowns(pool, 3.0, 2.5, Duration::from_secs(1)).await;
}
