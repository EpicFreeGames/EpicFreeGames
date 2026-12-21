use std::time::Duration;

use tokio::time::Instant;

use super::{ready_state, stalled_body::Server};
use crate::{
    clock::Clock,
    discord::{
        AllowedMentions, AttemptOutcome, DiscordBotClient, DiscordClient, Message, RateLimitScope,
        guard::SendDecision,
    },
};

fn deadline(clock: &Clock) -> Instant {
    clock.now() + Duration::from_secs(5)
}

fn message() -> Message {
    Message {
        content: Some("test".to_owned()),
        allowed_mentions: AllowedMentions::default(),
        flags: None,
        embeds: Vec::new(),
    }
}

async fn global_429_headers_apply_without_the_body(is_bot: bool) {
    let headers = if is_bot {
        "Retry-After: 60\r\nX-RateLimit-Scope: global\r\n"
    } else {
        "Retry-After: 60\r\nX-RateLimit-Global: true\r\n"
    };
    let mut server = Server::start(headers, r#"{"retry_after":120,"global":true}"#).await;
    let clock = Clock::fake();
    let state = ready_state(clock.clone()).await;
    let webhooks = DiscordClient::with_origin_and_state(server.origin.clone(), state.clone());
    let bot = DiscordBotClient::with_origin_and_state(server.origin.clone(), "test-token", state);
    let result = if is_bot {
        bot.create_message_once("000", &message(), deadline(&clock))
            .await
    } else {
        webhooks
            .execute_webhook_once("000", "secret", None, &message(), deadline(&clock))
            .await
    }
    .unwrap();
    let AttemptOutcome::Response(response) = result else {
        panic!("a global 429 is a response, not a client block")
    };
    assert_eq!(response.cooldown.unwrap().scope, RateLimitScope::Global);
    server.headers_sent.cancelled().await;
    let blocked = if is_bot {
        bot.send_decision().await
    } else {
        webhooks.send_decision().await
    };
    assert!(matches!(blocked, SendDecision::WaitUntil(_)));
    let other = if is_bot {
        webhooks.send_decision().await
    } else {
        bot.send_decision().await
    };
    assert_eq!(other, SendDecision::Allowed);
    assert_eq!(server.requests.try_recv().unwrap(), "000");
    assert!(server.requests.try_recv().is_err());
}

#[tokio::test]
async fn bot_global_429_headers_apply_without_the_body() {
    global_429_headers_apply_without_the_body(true).await;
}

#[tokio::test]
async fn webhook_global_429_headers_apply_without_the_body() {
    global_429_headers_apply_without_the_body(false).await;
}

#[tokio::test]
async fn route_429_headers_apply_without_the_body() {
    let mut server = Server::start(
        "X-RateLimit-Bucket: bucket\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Reset-After: 60\r\n",
        r#"{"retry_after":60}"#,
    )
    .await;
    let clock = Clock::fake();
    let state = ready_state(clock.clone()).await;
    let client = DiscordClient::with_origin_and_state(server.origin.clone(), state);
    let result = client
        .execute_webhook_once("000", "secret", None, &message(), deadline(&clock))
        .await
        .unwrap();
    let AttemptOutcome::Response(response) = result else {
        panic!("expected the route 429")
    };
    assert_eq!(response.cooldown.unwrap().scope, RateLimitScope::Route);
    let blocked = client
        .execute_webhook_once("000", "secret", None, &message(), deadline(&clock))
        .await
        .unwrap();
    assert!(matches!(
        blocked,
        AttemptOutcome::Blocked(SendDecision::WaitUntil(_))
    ));
    assert_eq!(server.requests.try_recv().unwrap(), "000");
    assert!(server.requests.try_recv().is_err());
}
