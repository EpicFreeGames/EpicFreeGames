use std::time::Duration;

use reqwest::{StatusCode, header::HeaderMap};
use tokio::time::Instant;
use url::Url;

use super::store::MemoryStore;
use crate::{
    clock::Clock,
    discord::{
        AllowedMentions, AttemptOutcome, DiscordBotClient, DiscordClient, DiscordState, Message,
        RateLimitScope, RequestError,
        guard::{InvalidRequestGuard, SendDecision},
    },
    test_app::fake_discord::{Answer, FakeDiscord},
};

struct Clients {
    clock: Clock,
    discord: FakeDiscord,
    webhooks: DiscordClient,
    bot: DiscordBotClient,
    guard: InvalidRequestGuard,
    store: MemoryStore,
}

impl Clients {
    async fn start() -> Self {
        let clock = Clock::fake();
        let discord = FakeDiscord::start().await;
        let store = MemoryStore::new();
        let guard = InvalidRequestGuard::new(clock.clone());
        guard.load(&store).await.unwrap();
        let state = DiscordState::new(guard.clone(), clock.clone());
        Self {
            webhooks: DiscordClient::with_origin_and_state(discord.origin.clone(), state.clone()),
            bot: DiscordBotClient::with_origin_and_state(
                discord.origin.clone(),
                "test-token",
                state,
            ),
            clock,
            discord,
            guard,
            store,
        }
    }

    fn deadline(&self) -> Instant {
        self.clock.now() + Duration::from_secs(5)
    }

    async fn webhook(&self, webhook_id: &str) -> AttemptOutcome {
        self.webhooks
            .execute_webhook_once(webhook_id, "secret", None, &message(), self.deadline())
            .await
            .unwrap()
    }

    async fn bot_message(&self, channel_id: &str) -> AttemptOutcome {
        self.bot
            .create_message_once(channel_id, &message(), self.deadline())
            .await
            .unwrap()
    }

    async fn restarted_guard(&self) -> InvalidRequestGuard {
        self.guard.flush(&self.store).await.unwrap();
        let guard = InvalidRequestGuard::new(self.clock.clone());
        guard.load(&self.store).await.unwrap();
        guard
    }
}

fn message() -> Message {
    Message {
        content: Some("test".to_owned()),
        allowed_mentions: AllowedMentions::default(),
        flags: None,
        embeds: Vec::new(),
    }
}

fn blocked_until(outcome: AttemptOutcome) -> Instant {
    let AttemptOutcome::Blocked(SendDecision::WaitUntil(until)) = outcome else {
        panic!("expected the send to be blocked");
    };
    until
}

fn response_status(outcome: &AttemptOutcome) -> Option<StatusCode> {
    match outcome {
        AttemptOutcome::Response(response) => Some(response.status),
        AttemptOutcome::Blocked(_) => None,
    }
}

const MISSING_PERMISSIONS: &str = r#"{"code":50013,"message":"Missing permissions"}"#;
const UNAUTHORIZED: &str = r#"{"message":"401: Unauthorized","code":0}"#;

#[tokio::test]
async fn both_single_attempt_methods_return_short_429s_without_retrying() {
    let clients = Clients::start().await;
    let rate_limit = Answer::RateLimit {
        is_global: false,
        retry_after: 0.02,
    };
    clients.discord.answer("webhook-1", [rate_limit]);
    clients.discord.answer("channel-1", [rate_limit]);

    for outcome in [
        clients.webhook("webhook-1").await,
        clients.bot_message("channel-1").await,
    ] {
        let AttemptOutcome::Response(response) = outcome else {
            panic!("expected the actual 429 response")
        };
        assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.cooldown.unwrap().scope, RateLimitScope::Route);
    }
    assert_eq!(clients.discord.sent_count(), 2);
}

#[tokio::test]
async fn successful_response_headers_block_only_the_exhausted_route() {
    let clients = Clients::start().await;
    clients
        .discord
        .answer("webhook-1", [Answer::AcceptedWithCooldown(60.0)]);

    assert!(response_status(&clients.webhook("webhook-1").await).is_some());
    assert_eq!(
        blocked_until(clients.webhook("webhook-1").await),
        clients.clock.now() + Duration::from_secs(60)
    );
    assert!(response_status(&clients.webhook("webhook-2").await).is_some());
    assert_eq!(clients.discord.sent_count(), 2);
}

async fn global_limits_stay_separate(is_bot: bool) {
    let clients = Clients::start().await;
    clients.discord.answer(
        "limited",
        [Answer::RateLimit {
            is_global: true,
            retry_after: 60.0,
        }],
    );

    let outcome = if is_bot {
        clients.bot_message("limited").await
    } else {
        clients.webhook("limited").await
    };
    let AttemptOutcome::Response(response) = outcome else {
        panic!("expected a response")
    };
    assert_eq!(response.cooldown.unwrap().scope, RateLimitScope::Global);
    let (limited, other) = if is_bot {
        (
            clients.bot.send_decision().await,
            clients.webhooks.send_decision().await,
        )
    } else {
        (
            clients.webhooks.send_decision().await,
            clients.bot.send_decision().await,
        )
    };
    assert!(matches!(limited, SendDecision::WaitUntil(_)));
    assert_eq!(other, SendDecision::Allowed);
    let (limited, other) = if is_bot {
        (
            clients.bot_message("next").await,
            clients.webhook("other").await,
        )
    } else {
        (
            clients.webhook("next").await,
            clients.bot_message("other").await,
        )
    };
    assert!(response_status(&limited).is_none());
    assert!(response_status(&other).is_some());
    assert_eq!(clients.discord.sent_count(), 2);
}

#[tokio::test]
async fn a_bot_global_429_does_not_stop_webhooks() {
    global_limits_stay_separate(true).await;
}

#[tokio::test]
async fn an_unauthenticated_global_429_does_not_stop_bot_requests() {
    global_limits_stay_separate(false).await;
}

#[tokio::test]
async fn simultaneous_invalid_responses_pause_both_clients() {
    let clients = Clients::start().await;
    for _ in 0..7_995 {
        clients
            .guard
            .record_response(StatusCode::FORBIDDEN, &HeaderMap::new());
    }
    clients.guard.flush(&clients.store).await.unwrap();
    let destinations: Vec<_> = (0..8).map(|index| index.to_string()).collect();
    for destination in &destinations {
        clients.discord.answer(
            destination,
            [Answer::Status(StatusCode::FORBIDDEN, MISSING_PERMISSIONS)],
        );
        clients.discord.hold(destination);
    }

    let mut requests = tokio::task::JoinSet::new();
    for (index, destination) in destinations.iter().cloned().enumerate() {
        let webhooks = clients.webhooks.clone();
        let bot = clients.bot.clone();
        let deadline = clients.deadline();
        requests.spawn(async move {
            if index % 2 == 0 {
                webhooks
                    .execute_webhook_once(&destination, "secret", None, &message(), deadline)
                    .await
            } else {
                bot.create_message_once(&destination, &message(), deadline)
                    .await
            }
        });
    }
    clients.discord.sent(7).await;
    for destination in &destinations {
        clients.discord.release(destination);
    }
    while let Some(result) = requests.join_next().await {
        assert_eq!(
            response_status(&result.unwrap().unwrap()),
            Some(StatusCode::FORBIDDEN)
        );
    }

    assert!(matches!(
        clients.webhooks.send_decision().await,
        SendDecision::WaitUntil(_)
    ));
    assert!(matches!(
        clients.bot.send_decision().await,
        SendDecision::WaitUntil(_)
    ));
    assert!(response_status(&clients.webhook("next").await).is_none());
    assert!(response_status(&clients.bot_message("next").await).is_none());
    assert_eq!(clients.discord.sent_count(), 8);
}

async fn ip_rejection_blocks_every_client(answer: Answer, block: Duration) {
    let clients = Clients::start().await;
    clients.discord.answer("webhook-1", [answer]);

    assert_eq!(
        blocked_until(clients.webhook("webhook-1").await),
        clients.clock.now() + block,
        "an IP rejection must not be a destination failure"
    );
    assert!(response_status(&clients.bot_message("channel-1").await).is_none());
    assert!(matches!(
        clients
            .bot
            .create_message_with_retry("channel-1", &message(), clients.deadline())
            .await,
        Err(RequestError::RateLimited { status: None, .. })
    ));
    assert!(response_status(&clients.webhook("webhook-1").await).is_none());
    let restarted = DiscordClient::with_origin_and_state(
        clients.discord.origin.clone(),
        DiscordState::new(clients.restarted_guard().await, clients.clock.clone()),
    );
    assert!(matches!(
        restarted
            .execute_webhook_once("webhook-1", "secret", None, &message(), clients.deadline())
            .await
            .unwrap(),
        AttemptOutcome::Blocked(_)
    ));
    assert_eq!(clients.discord.sent_count(), 1);
}

#[tokio::test]
async fn an_unknown_403_pauses_both_clients_for_ten_minutes_and_survives_restart() {
    ip_rejection_blocks_every_client(
        Answer::Custom {
            status: StatusCode::FORBIDDEN,
            headers: &[("content-type", "text/html")],
            body: "<html>Cloudflare restriction</html>",
        },
        Duration::from_secs(600),
    )
    .await;
}

#[tokio::test]
async fn an_unknown_401_on_webhook_pauses_both_clients_for_ten_minutes_and_survives_restart() {
    ip_rejection_blocks_every_client(
        Answer::Custom {
            status: StatusCode::UNAUTHORIZED,
            headers: &[("content-type", "text/html")],
            body: "<html>Proxy auth required</html>",
        },
        Duration::from_secs(600),
    )
    .await;
}

#[tokio::test]
async fn an_unknown_401_on_bot_pauses_both_clients_instead_of_invalid_bot_token() {
    let clients = Clients::start().await;
    clients.discord.answer(
        "channel-1",
        [Answer::Custom {
            status: StatusCode::UNAUTHORIZED,
            headers: &[("content-type", "text/html")],
            body: "<html>Proxy auth required</html>",
        }],
    );

    assert_eq!(
        blocked_until(clients.bot_message("channel-1").await),
        clients.clock.now() + Duration::from_secs(600)
    );
    assert!(matches!(
        clients.webhooks.send_decision().await,
        SendDecision::WaitUntil(_)
    ));
    assert!(matches!(
        clients.bot.send_decision().await,
        SendDecision::WaitUntil(_)
    ));
    assert_eq!(clients.discord.sent_count(), 1);
}

#[tokio::test]
async fn a_401_with_rate_limit_markers_pauses_both_clients_for_retry_after() {
    let clients = Clients::start().await;
    clients.discord.answer(
        "channel-1",
        [Answer::Custom {
            status: StatusCode::UNAUTHORIZED,
            headers: &[("retry-after", "120")],
            body: UNAUTHORIZED,
        }],
    );

    assert_eq!(
        blocked_until(clients.bot_message("channel-1").await),
        clients.clock.now() + Duration::from_secs(120)
    );
    assert!(matches!(
        clients.webhooks.send_decision().await,
        SendDecision::WaitUntil(_)
    ));
    assert_eq!(clients.discord.sent_count(), 1);
}

#[tokio::test]
async fn an_unknown_429_with_a_retry_header_is_an_ip_block_not_a_route_limit() {
    ip_rejection_blocks_every_client(
        Answer::Custom {
            status: StatusCode::TOO_MANY_REQUESTS,
            headers: &[("content-type", "text/html"), ("retry-after", "120")],
            body: "<html>Cloudflare restriction</html>",
        },
        Duration::from_secs(120),
    )
    .await;
}

#[tokio::test]
async fn a_403_with_a_rate_limit_body_is_not_a_dead_destination() {
    let clients = Clients::start().await;
    clients.discord.answer(
        "channel-1",
        [Answer::Status(
            StatusCode::FORBIDDEN,
            r#"{"code":0,"message":"Temporarily blocked","retry_after":120,"global":true}"#,
        )],
    );

    assert_eq!(
        blocked_until(clients.bot_message("channel-1").await),
        clients.clock.now() + Duration::from_secs(120),
        "a temporary IP rejection must not disable the destination"
    );
    assert!(matches!(
        clients.webhooks.send_decision().await,
        SendDecision::WaitUntil(_)
    ));
    assert_eq!(clients.discord.sent_count(), 1);
}

#[tokio::test]
async fn a_global_rejection_without_a_retry_time_uses_the_persisted_ten_minute_pause() {
    let clients = Clients::start().await;
    clients.discord.answer(
        "webhook-1",
        [Answer::Custom {
            status: StatusCode::TOO_MANY_REQUESTS,
            headers: &[("x-ratelimit-global", "true")],
            body: r#"{"global":true}"#,
        }],
    );

    assert_eq!(
        blocked_until(clients.webhook("webhook-1").await),
        clients.clock.now() + Duration::from_secs(600),
        "missing retry time must not cause a one-second retry loop"
    );
    assert!(matches!(
        clients.bot.send_decision().await,
        SendDecision::WaitUntil(_)
    ));
    assert!(matches!(
        clients.restarted_guard().await.decision(),
        SendDecision::WaitUntil(_)
    ));
    assert_eq!(clients.discord.sent_count(), 1);
}

#[tokio::test]
async fn a_shared_429_does_not_trip_the_shared_invalid_guard() {
    let clients = Clients::start().await;
    for _ in 0..7_999 {
        clients
            .guard
            .record_response(StatusCode::FORBIDDEN, &HeaderMap::new());
    }
    clients.guard.flush(&clients.store).await.unwrap();
    clients.discord.answer(
        "webhook-1",
        [Answer::Custom {
            status: StatusCode::TOO_MANY_REQUESTS,
            headers: &[
                ("x-ratelimit-scope", "shared"),
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset-after", "60"),
            ],
            body: r#"{"retry_after":60,"global":false}"#,
        }],
    );

    let AttemptOutcome::Response(response) = clients.webhook("webhook-1").await else {
        panic!("expected the shared 429")
    };
    assert_eq!(response.cooldown.unwrap().scope, RateLimitScope::Shared);
    assert_eq!(clients.bot.send_decision().await, SendDecision::Allowed);
    assert_eq!(
        clients.webhooks.send_decision().await,
        SendDecision::Allowed
    );
}

#[tokio::test]
async fn a_bot_401_stops_bot_sends_without_pausing_webhooks() {
    let clients = Clients::start().await;
    clients.discord.answer(
        "channel-1",
        [Answer::Status(StatusCode::UNAUTHORIZED, UNAUTHORIZED)],
    );

    assert!(matches!(
        clients
            .bot
            .create_message_once("channel-1", &message(), clients.deadline())
            .await,
        Err(RequestError::InvalidBotToken)
    ));
    assert_eq!(
        clients.webhooks.send_decision().await,
        SendDecision::Allowed
    );
}

#[tokio::test]
async fn a_webhook_401_disables_only_that_destination() {
    let clients = Clients::start().await;
    clients.discord.answer(
        "webhook-1",
        [Answer::Status(StatusCode::UNAUTHORIZED, UNAUTHORIZED)],
    );

    assert!(matches!(
        clients.webhook("webhook-1").await,
        AttemptOutcome::Response(response)
            if response.status == StatusCode::UNAUTHORIZED
                && response.error.as_deref() == Some("0 401: Unauthorized")
    ));
    assert_eq!(
        clients.webhooks.send_decision().await,
        SendDecision::Allowed
    );
    assert_eq!(clients.bot.send_decision().await, SendDecision::Allowed);
    assert_eq!(clients.discord.sent_count(), 1);
}

#[tokio::test]
async fn a_403_with_normal_bucket_headers_is_a_dead_destination() {
    let clients = Clients::start().await;
    clients.discord.answer(
        "webhook-1",
        [Answer::Custom {
            status: StatusCode::FORBIDDEN,
            headers: &[
                ("x-ratelimit-bucket", "bucket"),
                ("x-ratelimit-remaining", "5"),
                ("x-ratelimit-reset-after", "1"),
            ],
            body: MISSING_PERMISSIONS,
        }],
    );

    assert_eq!(
        response_status(&clients.webhook("webhook-1").await),
        Some(StatusCode::FORBIDDEN)
    );
    assert_eq!(
        clients.webhooks.send_decision().await,
        SendDecision::Allowed
    );
    assert_eq!(clients.discord.sent_count(), 1);
}

#[tokio::test]
async fn uninitialized_guard_and_expired_deadlines_never_make_requests() {
    let clients = Clients::start().await;
    let client = DiscordClient::with_origin_and_state(
        clients.discord.origin.clone(),
        DiscordState::new(
            InvalidRequestGuard::new(clients.clock.clone()),
            clients.clock.clone(),
        ),
    );

    assert!(matches!(
        client
            .execute_webhook_once("webhook-1", "secret", None, &message(), clients.deadline())
            .await
            .unwrap(),
        AttemptOutcome::Blocked(SendDecision::Paused)
    ));
    assert!(matches!(
        clients
            .webhooks
            .execute_webhook_once("webhook-1", "secret", None, &message(), clients.clock.now())
            .await,
        Err(RequestError::Deadline)
    ));
    assert_eq!(clients.discord.sent_count(), 0);
}

#[tokio::test]
async fn a_busy_route_returns_without_queuing_another_http_request() {
    let clients = Clients::start().await;
    clients.discord.hold("webhook-1");
    let first = {
        let webhooks = clients.webhooks.clone();
        let deadline = clients.deadline();
        tokio::spawn(async move {
            webhooks
                .execute_webhook_once("webhook-1", "secret", None, &message(), deadline)
                .await
        })
    };

    clients.discord.sent(0).await;
    assert!(matches!(
        clients.webhook("webhook-1").await,
        AttemptOutcome::Blocked(SendDecision::WaitUntil(_))
    ));
    assert_eq!(clients.discord.sent_count(), 1);
    clients.discord.release("webhook-1");
    assert!(response_status(&first.await.unwrap().unwrap()).is_some());
}

#[tokio::test]
async fn a_network_error_does_not_expose_the_token() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!(
        "http://{}/api/v10/",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = tokio::spawn(async move {
        loop {
            drop(listener.accept().await.unwrap());
        }
    });
    let clients = Clients::start().await;
    let client = DiscordClient::with_origin_and_state(
        origin,
        DiscordState::new(clients.guard.clone(), clients.clock.clone()),
    );

    let error = client
        .execute_webhook_once(
            "webhook-1",
            "do-not-log-this-token",
            None,
            &message(),
            clients.deadline(),
        )
        .await
        .unwrap_err();

    assert!(matches!(error, RequestError::Network(_)));
    assert!(!format!("{error:?}").contains("do-not-log-this-token"));
    server.abort();
}

#[tokio::test]
async fn server_errors_and_request_timeouts_are_not_retried() {
    let clients = Clients::start().await;
    clients.discord.answer(
        "webhook-1",
        [Answer::Status(StatusCode::BAD_GATEWAY, "upstream failed")],
    );
    assert_eq!(
        response_status(&clients.webhook("webhook-1").await),
        Some(StatusCode::BAD_GATEWAY)
    );

    clients.discord.hold("channel-1");
    let bot = clients.bot.clone();
    let deadline = clients.clock.now() + Duration::from_millis(50);
    let timed_out = tokio::spawn(async move {
        bot.create_message_once("channel-1", &message(), deadline)
            .await
    });
    clients.discord.sent(1).await;
    clients.clock.sleeping_until(deadline).await;
    clients.clock.advance(Duration::from_millis(50));

    assert!(matches!(
        timed_out.await.unwrap(),
        Err(RequestError::Deadline)
    ));
    assert_eq!(clients.discord.sent_count(), 2);
}

#[tokio::test]
async fn retry_after_zero_on_ip_block_does_not_panic() {
    let clients = Clients::start().await;
    clients.discord.answer(
        "webhook-1",
        [Answer::Custom {
            status: StatusCode::TOO_MANY_REQUESTS,
            headers: &[("content-type", "text/html"), ("retry-after", "0")],
            body: "<html>blocked</html>",
        }],
    );

    assert_eq!(
        blocked_until(clients.webhook("webhook-1").await),
        clients.clock.now() + Duration::from_secs(600)
    );
}
