pub(crate) mod broadcast;
pub mod guard;
mod rate_limit;

use std::{num::NonZeroUsize, time::Duration};

use thiserror::Error;
use tokio::time::Instant;

use reqwest::{
    StatusCode,
    header::{AUTHORIZATION, HeaderMap, HeaderValue, InvalidHeaderValue},
};
use serde::Serialize;
use serde_json::{Value, json};
use url::Url;

use guard::{InvalidRequestGuard, SendDecision};

use crate::clock::Clock;
use rate_limit::{
    AcquireError, Observation, Permit, RateLimiter, RouteKey, duration, reported_retry_after,
};

const DISCORD_API_ORIGIN: &str = "https://discord.com/api/v10/";
const MAX_CONCURRENT_REQUESTS: usize = 32;

#[derive(Debug, Serialize)]
pub struct Message {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    pub allowed_mentions: AllowedMentions,
    pub embeds: Vec<Embed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flags: Option<u32>,
}

pub const EVERYONE: &str = "1";

pub fn role_mention(role_id: &str) -> String {
    if role_id == EVERYONE {
        "@everyone".to_owned()
    } else {
        format!("<@&{role_id}>")
    }
}

#[derive(Debug, Default, Serialize)]
pub struct AllowedMentions {
    pub parse: Vec<String>,
    pub roles: Vec<String>,
}

impl AllowedMentions {
    pub fn role(role_id: Option<&str>) -> Self {
        match role_id {
            Some(EVERYONE) => Self {
                parse: vec!["everyone".to_owned()],
                roles: Vec::new(),
            },
            Some(role_id) => Self {
                parse: Vec::new(),
                roles: vec![role_id.to_owned()],
            },
            None => Self::default(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Embed {
    pub title: String,
    pub description: String,
    pub color: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<EmbedImage>,
}

#[derive(Debug, Serialize)]
pub struct EmbedImage {
    pub url: String,
}

#[derive(Clone)]
pub struct DiscordState {
    clock: Clock,
    webhook_rate_limits: RateLimiter,
    bot_rate_limits: RateLimiter,
    invalid_requests: InvalidRequestGuard,
}

impl DiscordState {
    pub fn new(invalid_requests: InvalidRequestGuard, clock: Clock) -> Self {
        let max_in_flight = NonZeroUsize::new(MAX_CONCURRENT_REQUESTS).unwrap();
        Self {
            webhook_rate_limits: RateLimiter::new(max_in_flight, clock.clone()),
            bot_rate_limits: RateLimiter::new(max_in_flight, clock.clone()),
            clock,
            invalid_requests,
        }
    }

    fn rate_limits(&self, is_bot: bool) -> &RateLimiter {
        if is_bot {
            &self.bot_rate_limits
        } else {
            &self.webhook_rate_limits
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateLimitScope {
    Route,
    Shared,
    Global,
}

#[derive(Clone, Copy, Debug)]
pub struct RateLimit {
    pub retry_at: Instant,
    pub scope: RateLimitScope,
}

#[derive(Debug)]
pub struct DiscordResponse {
    pub status: StatusCode,
    pub cooldown: Option<RateLimit>,
    pub error_code: Option<i64>,
    pub error: Option<String>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum AttemptOutcome {
    Response(DiscordResponse),
    Blocked(SendDecision),
}

#[derive(Clone)]
pub struct DiscordClient {
    client: reqwest::Client,
    origin: Url,
    state: DiscordState,
}

#[derive(Clone)]
pub struct DiscordBotClient {
    client: DiscordClient,
    authorization: HeaderValue,
}

#[derive(Debug, Error)]
pub enum RequestError {
    #[error(transparent)]
    Network(reqwest::Error),
    #[error("Discord rejected the bot token")]
    InvalidBotToken,
    #[error("Discord rate limit wait exceeds this send turn")]
    RateLimited {
        retry_after: Duration,
        status: Option<StatusCode>,
    },
    #[error("Discord send turn deadline reached")]
    Deadline,
}

impl RequestError {
    fn network(error: reqwest::Error, now: Instant, deadline: Instant) -> Self {
        if now >= deadline {
            Self::Deadline
        } else {
            Self::Network(error.without_url())
        }
    }
}

impl DiscordClient {
    pub fn new(state: DiscordState) -> Self {
        Self::from_origin(
            Url::parse(DISCORD_API_ORIGIN).expect("Discord API URL is valid"),
            state,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_origin_and_state(origin: Url, state: DiscordState) -> Self {
        Self::from_origin(origin, state)
    }

    fn from_origin(origin: Url, state: DiscordState) -> Self {
        Self {
            client: reqwest::Client::builder()
                .user_agent(concat!(
                    "DiscordBot (https://epicfreegames.net, ",
                    env!("CARGO_PKG_VERSION"),
                    ")"
                ))
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(65))
                .build()
                .expect("Discord HTTP client configuration is valid"),
            origin,
            state,
        }
    }

    pub fn clock(&self) -> &Clock {
        &self.state.clock
    }

    pub async fn send_decision(&self) -> SendDecision {
        self.decision(false).await
    }

    async fn decision(&self, is_bot: bool) -> SendDecision {
        let invalid = self.state.invalid_requests.decision();
        if invalid == SendDecision::Paused {
            return invalid;
        }
        let global = self.state.rate_limits(is_bot).global_decision(is_bot).await;
        match (invalid, global) {
            (SendDecision::WaitUntil(first), SendDecision::WaitUntil(second)) => {
                SendDecision::WaitUntil(first.max(second))
            }
            (SendDecision::WaitUntil(_), _) => invalid,
            _ => global,
        }
    }

    #[tracing::instrument(name = "discord::execute_webhook_once", skip_all, fields(
        discord.route = "POST /webhooks/{webhook.id}/{webhook.token}",
        discord.webhook_id = webhook_id,
        http.response.status_code = tracing::field::Empty,
    ))]
    pub async fn execute_webhook_once(
        &self,
        webhook_id: &str,
        webhook_token: &str,
        thread_id: Option<&str>,
        message: &Message,
        deadline: Instant,
    ) -> Result<AttemptOutcome, RequestError> {
        if self.state.clock.now() >= deadline {
            return Err(RequestError::Deadline);
        }
        let decision = self.send_decision().await;
        if decision != SendDecision::Allowed {
            return Ok(AttemptOutcome::Blocked(decision));
        }
        let permit = match self
            .state
            .webhook_rate_limits
            .try_acquire(RouteKey::execute_webhook(webhook_id, webhook_token))
            .await
        {
            Ok(permit) => permit,
            Err(decision) => return Ok(AttemptOutcome::Blocked(decision)),
        };
        self.request_once(
            self.client
                .post(self.webhook_url(webhook_id, webhook_token, thread_id))
                .json(message),
            permit,
            deadline,
            false,
        )
        .await
    }

    async fn request_once(
        &self,
        request: reqwest::RequestBuilder,
        permit: Permit,
        deadline: Instant,
        is_bot: bool,
    ) -> Result<AttemptOutcome, RequestError> {
        let clock = &self.state.clock;
        if clock.now() >= deadline {
            return Err(RequestError::Deadline);
        }
        let decision = self.state.invalid_requests.decision();
        if decision != SendDecision::Allowed {
            return Ok(AttemptOutcome::Blocked(decision));
        }
        let started_at = clock.now();
        let response = match clock.timeout_at(deadline, request.send()).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                crate::metrics::record_discord_request(
                    is_bot,
                    "network",
                    clock.now().saturating_duration_since(started_at),
                );
                return Err(RequestError::network(error, clock.now(), deadline));
            }
            Err(_) => {
                crate::metrics::record_discord_request(
                    is_bot,
                    "timeout",
                    clock.now().saturating_duration_since(started_at),
                );
                return Err(RequestError::Deadline);
            }
        };
        let received_at = clock.now();
        let received_utc = clock.utc();
        let status = response.status();
        crate::metrics::record_discord_request(
            is_bot,
            status_metric_label(status),
            received_at.saturating_duration_since(started_at),
        );
        tracing::Span::current().record("http.response.status_code", i64::from(status.as_u16()));
        self.state
            .invalid_requests
            .record_response(status, response.headers());
        let mut observation = Observation::from_headers(response.headers(), received_utc);
        if status != StatusCode::TOO_MANY_REQUESTS
            && let Some(retry_after) = observation.global_retry_after()
        {
            permit.block_global(received_at + retry_after);
        }

        let (error_code, error, body) = match status {
            StatusCode::TOO_MANY_REQUESTS => {
                let headers = response.headers().clone();
                let header_retry = reported_retry_after(&headers, received_utc);
                let has_headers = has_rate_limit_headers(&headers);
                let (retry_after, is_body_global) = if has_headers && header_retry.is_some() {
                    (header_retry, false)
                } else {
                    let json = rejection_json(clock, deadline, response).await?;
                    let body_retry = json
                        .as_ref()
                        .and_then(|value| value.get("retry_after"))
                        .and_then(Value::as_f64)
                        .and_then(duration);
                    let is_body_global = json
                        .as_ref()
                        .and_then(|value| value.get("global"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let retry_after = match (header_retry, body_retry) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    (retry_after, is_body_global)
                };
                if !has_headers && !is_body_global {
                    return Ok(self.block("unknown_429", retry_after));
                }
                let Some(retry_after) = retry_after else {
                    return Ok(self.block("missing_retry_429", None));
                };
                let retry_after = if retry_after.is_zero() {
                    Duration::from_millis(100)
                } else {
                    retry_after
                };
                let is_global = observation.is_global() || is_body_global;
                if is_global {
                    crate::metrics::record_discord_block("global_429");
                }
                observation.rate_limited(Some(retry_after), is_global);
                (None, None, Vec::new())
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                let headers = response.headers().clone();
                let json = rejection_json(clock, deadline, response).await?;
                let json = json.as_ref();
                let has_block_markers = headers.contains_key("retry-after")
                    || headers.contains_key("x-ratelimit-global")
                    || headers.contains_key("x-ratelimit-scope")
                    || json.is_some_and(|value| {
                        value.get("retry_after").is_some() || value.get("global").is_some()
                    });
                if has_block_markers {
                    return Ok(self.block(
                        if status == StatusCode::UNAUTHORIZED {
                            "rate_limit_401"
                        } else {
                            "rate_limit_403"
                        },
                        block_retry_after(json, &headers),
                    ));
                }
                let Some((code, message)) = discord_error(json) else {
                    return Ok(self.block(
                        if status == StatusCode::UNAUTHORIZED {
                            "unknown_401"
                        } else {
                            "unknown_403"
                        },
                        None,
                    ));
                };
                if status == StatusCode::UNAUTHORIZED && is_bot {
                    return Err(RequestError::InvalidBotToken);
                }
                (Some(code), Some(message), Vec::new())
            }
            status if status.is_client_error() || status.is_server_error() => {
                let json = rejection_json(clock, deadline, response).await?;
                let (code, message) = match discord_error(json.as_ref()) {
                    Some((code, message)) => (Some(code), Some(message)),
                    None => (None, None),
                };
                (code, message, Vec::new())
            }
            _ => {
                let body = clock
                    .timeout_at(deadline, response.bytes())
                    .await
                    .map_err(|_| RequestError::Deadline)?
                    .map_err(|error| RequestError::network(error, clock.now(), deadline))?
                    .to_vec();
                (None, None, body)
            }
        };

        let cooldown = observation.cooldown(received_at);
        permit.complete(observation);
        Ok(AttemptOutcome::Response(DiscordResponse {
            status,
            cooldown,
            error_code,
            error,
            body,
        }))
    }

    async fn call(
        &self,
        route: RouteKey,
        deadline: Instant,
        is_bot: bool,
        request: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<DiscordResponse, RequestError> {
        let clock = &self.state.clock;
        let mut retry_count = 0_u32;
        loop {
            if clock.now() >= deadline {
                return Err(RequestError::Deadline);
            }
            let decision = self.state.invalid_requests.decision();
            if decision != SendDecision::Allowed {
                wait_for_retry(clock, AttemptOutcome::Blocked(decision), deadline).await?;
                continue;
            }
            let permit = self
                .state
                .rate_limits(is_bot)
                .acquire_until(route.clone(), deadline)
                .await
                .map_err(|error| match error {
                    AcquireError::RateLimited(retry_after) => RequestError::RateLimited {
                        retry_after,
                        status: None,
                    },
                    AcquireError::Deadline => RequestError::Deadline,
                })?;
            let outcome = self
                .request_once(request(), permit, deadline, is_bot)
                .await?;
            if let Some(response) = wait_for_retry(clock, outcome, deadline).await? {
                return Ok(response);
            }
            retry_count += 1;
            tracing::Span::current().record("discord.retry_count", retry_count);
        }
    }

    #[tracing::instrument(name = "discord::execute_webhook", level = "info", skip_all, fields(
        discord.route = "POST /webhooks/{webhook.id}/{webhook.token}",
        discord.webhook_id = webhook_id,
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn execute_webhook(
        &self,
        webhook_id: &str,
        webhook_token: &str,
        thread_id: Option<&str>,
        message: &Message,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self.webhook_url(webhook_id, webhook_token, thread_id);
        self.call(
            RouteKey::execute_webhook(webhook_id, webhook_token),
            deadline,
            false,
            || self.client.post(url.clone()).json(message),
        )
        .await
    }

    #[tracing::instrument(name = "discord::delete_webhook", level = "info", skip_all, fields(
        discord.route = "DELETE /webhooks/{webhook.id}/{webhook.token}",
        discord.webhook_id = webhook_id,
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn delete_webhook(
        &self,
        webhook_id: &str,
        webhook_token: &str,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self.webhook_url(webhook_id, webhook_token, None);
        self.call(
            RouteKey::delete_webhook(webhook_id, webhook_token),
            deadline,
            false,
            || self.client.delete(url.clone()),
        )
        .await
    }

    #[tracing::instrument(name = "discord::edit_interaction_reply", level = "info", skip_all, fields(
        discord.route = "PATCH /webhooks/{application.id}/{interaction.token}/messages/@original",
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn edit_interaction_reply(
        &self,
        application_id: &str,
        interaction_token: &str,
        message: &Message,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self.api_url(&[
            "webhooks",
            application_id,
            interaction_token,
            "messages",
            "@original",
        ]);
        self.call(
            RouteKey::edit_interaction_reply(application_id, interaction_token),
            deadline,
            false,
            || self.client.patch(url.clone()).json(message),
        )
        .await
    }

    #[tracing::instrument(name = "discord::create_interaction_followup", level = "info", skip_all, fields(
        discord.route = "POST /webhooks/{application.id}/{interaction.token}",
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn create_interaction_followup(
        &self,
        application_id: &str,
        interaction_token: &str,
        message: &Message,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self.api_url(&["webhooks", application_id, interaction_token]);
        self.call(
            RouteKey::create_interaction_followup(application_id, interaction_token),
            deadline,
            false,
            || self.client.post(url.clone()).json(message),
        )
        .await
    }

    fn block(&self, reason: &'static str, retry_after: Option<Duration>) -> AttemptOutcome {
        let decision = self.state.invalid_requests.record_ip_block(retry_after);
        crate::metrics::record_discord_block(reason);
        tracing::warn!(
            discord.rejection = reason,
            "pausing both clients until the rejection clears"
        );
        AttemptOutcome::Blocked(decision)
    }

    fn webhook_url(&self, webhook_id: &str, webhook_token: &str, thread_id: Option<&str>) -> Url {
        let mut url = self.api_url(&["webhooks", webhook_id, webhook_token]);
        if let Some(thread_id) = thread_id {
            url.query_pairs_mut().append_pair("thread_id", thread_id);
        }
        url
    }

    fn api_url(&self, path: &[&str]) -> Url {
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .expect("Discord API URL can hold path segments")
            .pop_if_empty()
            .extend(path);
        url
    }
}

impl DiscordBotClient {
    pub fn new(token: &str, state: DiscordState) -> Result<Self, InvalidHeaderValue> {
        Self::from_origin(
            Url::parse(DISCORD_API_ORIGIN).expect("Discord API URL is valid"),
            token,
            state,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_origin_and_state(origin: Url, token: &str, state: DiscordState) -> Self {
        Self::from_origin(origin, token, state).unwrap()
    }

    fn from_origin(
        origin: Url,
        token: &str,
        state: DiscordState,
    ) -> Result<Self, InvalidHeaderValue> {
        let mut authorization = HeaderValue::from_str(&format!("Bot {token}"))?;
        authorization.set_sensitive(true);
        Ok(Self {
            client: DiscordClient::from_origin(origin, state),
            authorization,
        })
    }

    pub fn clock(&self) -> &Clock {
        self.client.clock()
    }

    pub async fn send_decision(&self) -> SendDecision {
        self.client.decision(true).await
    }

    #[tracing::instrument(name = "discord::create_message_once", skip_all, fields(
        discord.route = "POST /channels/{channel.id}/messages",
        discord.channel_id = channel_id,
        http.response.status_code = tracing::field::Empty,
    ))]
    pub async fn create_message_once(
        &self,
        channel_id: &str,
        message: &Message,
        deadline: Instant,
    ) -> Result<AttemptOutcome, RequestError> {
        if self.client.state.clock.now() >= deadline {
            return Err(RequestError::Deadline);
        }
        let decision = self.send_decision().await;
        if decision != SendDecision::Allowed {
            return Ok(AttemptOutcome::Blocked(decision));
        }
        let permit = match self
            .client
            .state
            .bot_rate_limits
            .try_acquire(RouteKey::create_message(channel_id))
            .await
        {
            Ok(permit) => permit,
            Err(decision) => return Ok(AttemptOutcome::Blocked(decision)),
        };
        self.client
            .request_once(
                self.client
                    .client
                    .post(self.client.api_url(&["channels", channel_id, "messages"]))
                    .header(AUTHORIZATION, &self.authorization)
                    .json(message),
                permit,
                deadline,
                true,
            )
            .await
    }

    pub fn webhooks(&self) -> &DiscordClient {
        &self.client
    }

    #[tracing::instrument(name = "discord::get_channel", level = "info", skip_all, fields(
        discord.route = "GET /channels/{channel.id}",
        discord.channel_id = channel_id,
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn get_channel(
        &self,
        channel_id: &str,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self.client.api_url(&["channels", channel_id]);
        self.client
            .call(RouteKey::get_channel(channel_id), deadline, true, || {
                self.client
                    .client
                    .get(url.clone())
                    .header(AUTHORIZATION, &self.authorization)
            })
            .await
    }

    #[tracing::instrument(name = "discord::get_guild", level = "info", skip_all, fields(
        discord.route = "GET /guilds/{guild.id}",
        discord.guild_id = guild_id,
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn get_guild(
        &self,
        guild_id: &str,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self.client.api_url(&["guilds", guild_id]);
        self.client
            .call(RouteKey::get_guild(guild_id), deadline, true, || {
                self.client
                    .client
                    .get(url.clone())
                    .header(AUTHORIZATION, &self.authorization)
            })
            .await
    }

    #[tracing::instrument(name = "discord::get_guild_member", level = "info", skip_all, fields(
        discord.route = "GET /guilds/{guild.id}/members/{user.id}",
        discord.guild_id = guild_id,
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn get_guild_member(
        &self,
        guild_id: &str,
        user_id: &str,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self
            .client
            .api_url(&["guilds", guild_id, "members", user_id]);
        self.client
            .call(RouteKey::get_guild_member(guild_id), deadline, true, || {
                self.client
                    .client
                    .get(url.clone())
                    .header(AUTHORIZATION, &self.authorization)
            })
            .await
    }

    #[tracing::instrument(name = "discord::list_channel_webhooks", level = "info", skip_all, fields(
        discord.route = "GET /channels/{channel.id}/webhooks",
        discord.channel_id = channel_id,
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn list_channel_webhooks(
        &self,
        channel_id: &str,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self.client.api_url(&["channels", channel_id, "webhooks"]);
        self.client
            .call(
                RouteKey::list_channel_webhooks(channel_id),
                deadline,
                true,
                || {
                    self.client
                        .client
                        .get(url.clone())
                        .header(AUTHORIZATION, &self.authorization)
                },
            )
            .await
    }

    #[tracing::instrument(name = "discord::create_webhook", level = "info", skip_all, fields(
        discord.route = "POST /channels/{channel.id}/webhooks",
        discord.channel_id = channel_id,
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn create_webhook(
        &self,
        channel_id: &str,
        name: &str,
        avatar: &str,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self.client.api_url(&["channels", channel_id, "webhooks"]);
        let body = json!({ "name": name, "avatar": avatar });
        self.client
            .call(RouteKey::create_webhook(channel_id), deadline, true, || {
                self.client
                    .client
                    .post(url.clone())
                    .header(AUTHORIZATION, &self.authorization)
                    .json(&body)
            })
            .await
    }

    #[tracing::instrument(name = "discord::register_global_commands", level = "info", skip_all, fields(
        discord.route = "PUT /applications/{application.id}/commands",
        http.response.status_code = tracing::field::Empty,
        discord.retry_count = 0,
    ))]
    pub async fn register_global_commands(
        &self,
        application_id: &str,
        commands: &Value,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self
            .client
            .api_url(&["applications", application_id, "commands"]);
        self.client
            .call(
                RouteKey::register_global_commands(application_id),
                deadline,
                true,
                || {
                    self.client
                        .client
                        .put(url.clone())
                        .header(AUTHORIZATION, &self.authorization)
                        .json(commands)
                },
            )
            .await
    }

    #[cfg(test)]
    pub(crate) async fn create_message_with_retry(
        &self,
        channel_id: &str,
        message: &Message,
        deadline: Instant,
    ) -> Result<DiscordResponse, RequestError> {
        let url = self.client.api_url(&["channels", channel_id, "messages"]);
        self.client
            .call(RouteKey::create_message(channel_id), deadline, true, || {
                self.client
                    .client
                    .post(url.clone())
                    .header(AUTHORIZATION, &self.authorization)
                    .json(message)
            })
            .await
    }
}

async fn rejection_body(
    clock: &Clock,
    deadline: Instant,
    mut response: reqwest::Response,
) -> Result<Option<Vec<u8>>, RequestError> {
    let mut body = Vec::new();
    while let Some(chunk) = clock
        .timeout_at(deadline, response.chunk())
        .await
        .map_err(|_| RequestError::Deadline)?
        .map_err(|error| RequestError::network(error, clock.now(), deadline))?
    {
        if body.len() + chunk.len() > 16 * 1024 {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

async fn rejection_json(
    clock: &Clock,
    deadline: Instant,
    response: reqwest::Response,
) -> Result<Option<Value>, RequestError> {
    let Some(bytes) = rejection_body(clock, deadline, response).await? else {
        return Ok(None);
    };
    Ok(serde_json::from_slice(&bytes).ok())
}

fn discord_error(json: Option<&Value>) -> Option<(i64, String)> {
    let json = json?;
    let code = json.get("code")?.as_i64()?;
    let message = json.get("message")?.as_str()?;
    Some((code, format!("{code} {message}")))
}

async fn wait_for_retry(
    clock: &Clock,
    outcome: AttemptOutcome,
    retry_deadline: Instant,
) -> Result<Option<DiscordResponse>, RequestError> {
    let (retry_at, status) = match outcome {
        AttemptOutcome::Response(response) if response.status != StatusCode::TOO_MANY_REQUESTS => {
            return Ok(Some(response));
        }
        AttemptOutcome::Response(response) => (
            response.cooldown.expect("429 has a cooldown").retry_at,
            Some(response.status),
        ),
        AttemptOutcome::Blocked(SendDecision::WaitUntil(retry_at)) => (retry_at, None),
        AttemptOutcome::Blocked(SendDecision::Paused) => {
            return Err(RequestError::RateLimited {
                retry_after: Duration::from_secs(1),
                status: None,
            });
        }
        AttemptOutcome::Blocked(SendDecision::Allowed) => {
            return Err(RequestError::RateLimited {
                retry_after: Duration::from_secs(1),
                status: None,
            });
        }
    };
    if retry_at >= retry_deadline {
        return Err(RequestError::RateLimited {
            retry_after: retry_at.saturating_duration_since(clock.now()),
            status,
        });
    }
    clock.sleep_until(retry_at).await;
    Ok(None)
}

fn status_metric_label(status: StatusCode) -> &'static str {
    match status {
        StatusCode::UNAUTHORIZED => "401",
        StatusCode::FORBIDDEN => "403",
        StatusCode::NOT_FOUND => "404",
        StatusCode::TOO_MANY_REQUESTS => "429",
        status if status.is_success() => "2xx",
        status if status.is_client_error() => "4xx",
        status if status.is_server_error() => "5xx",
        _ => "other",
    }
}

fn has_rate_limit_headers(headers: &HeaderMap) -> bool {
    [
        "x-ratelimit-bucket",
        "x-ratelimit-global",
        "x-ratelimit-scope",
        "x-ratelimit-reset-after",
        "x-ratelimit-reset",
    ]
    .iter()
    .any(|name| headers.contains_key(*name))
}

fn block_retry_after(json: Option<&Value>, headers: &HeaderMap) -> Option<Duration> {
    json.and_then(|value| value.get("retry_after"))
        .and_then(Value::as_f64)
        .and_then(duration)
        .or_else(|| {
            headers
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok())
                .and_then(duration)
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use reqwest::header::{AUTHORIZATION, USER_AGENT};
    use serde_json::json;

    use super::{
        AllowedMentions, AttemptOutcome, DiscordBotClient, DiscordClient, Message, broadcast,
    };
    use crate::{
        clock::Clock,
        delivery::DeliveryGame,
        discord_guard_tests::ready_state,
        test_app::fake_discord::{Answer, FakeDiscord},
    };

    const USER_AGENT_VALUE: &str = concat!(
        "DiscordBot (https://epicfreegames.net, ",
        env!("CARGO_PKG_VERSION"),
        ")"
    );

    #[tokio::test]
    async fn broadcasts_allow_only_the_selected_role_in_the_first_message() {
        let clock = Clock::fake();
        let discord = FakeDiscord::start().await;
        let state = ready_state(clock.clone()).await;
        let webhook_client =
            DiscordClient::with_origin_and_state(discord.origin.clone(), state.clone());
        let bot_client =
            DiscordBotClient::with_origin_and_state(discord.origin.clone(), "bot-token", state);
        let games: Vec<_> = (0..11)
            .map(|index| DeliveryGame {
                id: format!("game-{index}"),
                display_name: "A Game".to_owned(),
                image_url: "https://images.example/game.jpg".to_owned(),
                starts_at: clock.utc(),
                ends_at: clock.utc(),
                prices: Vec::new(),
            })
            .collect();
        let mut messages =
            broadcast::messages(&games, Some("300000000000000010"), "en", "USD", clock.utc());
        messages.extend(broadcast::messages(
            &games[..1],
            None,
            "en",
            "USD",
            clock.utc(),
        ));

        for message in &messages {
            let deadline = clock.now() + Duration::from_secs(20);
            let outcome = webhook_client
                .execute_webhook_once("webhook-123", "secret-token", None, message, deadline)
                .await
                .unwrap();
            assert!(
                matches!(outcome, AttemptOutcome::Response(response) if response.status.is_success())
            );
            let outcome = bot_client
                .create_message_once("channel-123", message, deadline)
                .await
                .unwrap();
            assert!(
                matches!(outcome, AttemptOutcome::Response(response) if response.status.is_success())
            );
        }

        for destination in ["webhook-123", "channel-123"] {
            let sent = discord.sent_to(destination);
            assert_eq!(sent.len(), 3);
            assert_eq!(sent[0].body["content"], "<@&300000000000000010>");
            assert_eq!(
                sent[0].body["allowed_mentions"],
                json!({"parse": [], "roles": ["300000000000000010"]})
            );
            for later in &sent[1..] {
                assert!(later.body.get("content").is_none());
                assert_eq!(
                    later.body["allowed_mentions"],
                    json!({"parse": [], "roles": []})
                );
            }
            assert!(
                sent.iter()
                    .all(|sent| sent.headers[USER_AGENT] == USER_AGENT_VALUE)
            );
        }
        assert!(
            discord
                .sent_to("webhook-123")
                .iter()
                .all(|sent| !sent.headers.contains_key(AUTHORIZATION))
        );
        assert!(
            discord
                .sent_to("channel-123")
                .iter()
                .all(|sent| sent.headers[AUTHORIZATION] == "Bot bot-token")
        );
    }

    #[tokio::test]
    async fn bot_request_waits_out_a_429_then_sends_again() {
        let clock = Clock::fake();
        let discord = FakeDiscord::start().await;
        let client = DiscordBotClient::with_origin_and_state(
            discord.origin.clone(),
            "bot-token",
            ready_state(clock.clone()).await,
        );
        discord.answer(
            "channel-123",
            [
                Answer::RateLimit {
                    is_global: false,
                    retry_after: 0.25,
                },
                Answer::Accepted,
            ],
        );
        let message = Message {
            content: None,
            allowed_mentions: AllowedMentions::default(),
            flags: None,
            embeds: Vec::new(),
        };
        let deadline = clock.now() + Duration::from_secs(20);
        let send = tokio::spawn(async move {
            client
                .create_message_with_retry("channel-123", &message, deadline)
                .await
        });

        clock
            .sleeping_until(clock.now() + Duration::from_millis(250))
            .await;
        clock.advance(Duration::from_millis(250));

        assert!(send.await.unwrap().unwrap().status.is_success());
        assert_eq!(discord.sent_to("channel-123").len(), 2);
    }
}
