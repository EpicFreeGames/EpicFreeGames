use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
};

use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};
use tokio::sync::Notify;
use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{
        Body, Router, StatusCode,
        content::Json,
        error::bad_request,
        path_param_segment,
        request::{headers, uri},
        response::{IntoResponse as _, Response},
        route, to_bytes,
    },
};
use url::Url;

pub const BOT_ID: &str = "bot-1";

pub const VIEW_CHANNEL: u64 = 1 << 10;
pub const SEND_MESSAGES: u64 = 1 << 11;
pub const EMBED_LINKS: u64 = 1 << 14;
pub const MENTION_EVERYONE: u64 = 1 << 17;
pub const MANAGE_WEBHOOKS: u64 = 1 << 29;
pub const SEND_MESSAGES_IN_THREADS: u64 = 1 << 38;

const GUILD_TEXT: u8 = 0;
const PUBLIC_THREAD: u8 = 11;

pub struct FakeDiscord {
    pub origin: Url,
    state: Arc<State>,
    server: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct State {
    world: Mutex<World>,
    changed: Notify,
}

#[derive(Default)]
struct World {
    roles: HashMap<String, Vec<(String, u64)>>,
    bot_roles: HashMap<String, Vec<String>>,
    channels: HashMap<String, Channel>,
    webhooks: Vec<Webhook>,
    next_webhook: u32,
    replies: HashMap<String, Value>,
    followups: HashMap<String, Vec<Value>>,
    sent: Vec<Sent>,
    answers: HashMap<String, VecDeque<Answer>>,
    held: HashSet<String>,
}

struct Channel {
    guild_id: String,
    kind: u8,
    parent_id: Option<String>,
    overwrites: Vec<(String, u64, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Webhook {
    pub id: String,
    pub token: String,
    pub channel_id: String,
    pub owner_id: String,
    pub name: Option<String>,
    pub avatar: Option<String>,
}

#[derive(Clone, Copy)]
pub enum Answer {
    Accepted,
    AcceptedWithCooldown(f64),
    Status(StatusCode, &'static str),
    Custom {
        status: StatusCode,
        headers: &'static [(&'static str, &'static str)],
        body: &'static str,
    },
    RateLimit {
        is_global: bool,
        retry_after: f64,
    },
}

#[derive(Clone, Debug)]
pub struct Sent {
    pub destination: String,
    pub thread_id: Option<String>,
    pub headers: HeaderMap,
    pub body: Value,
}

impl FakeDiscord {
    pub async fn start() -> Self {
        let state = Arc::new(State::default());
        let router = Router::builder()
            .app_context(Arc::clone(&state))
            .route(get_channel)
            .route(get_guild)
            .route(get_member)
            .route(get_webhooks)
            .route(create_webhook)
            .route(delete_webhook)
            .route(execute_webhook)
            .route(create_message)
            .route(edit_reply)
            .build();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            topcoat::serve(listener, router).await.unwrap();
        });
        Self {
            origin: Url::parse(&format!("http://{address}/api/v10/")).unwrap(),
            state,
            server,
        }
    }

    pub fn add_guild(&self, guild_id: &str, everyone_permissions: u64) {
        let mut world = self.state.world.lock().unwrap();
        world.roles.insert(
            guild_id.to_owned(),
            vec![(guild_id.to_owned(), everyone_permissions)],
        );
        world.bot_roles.insert(guild_id.to_owned(), Vec::new());
    }

    pub fn give_bot_role(&self, guild_id: &str, role_id: &str, permissions: u64) {
        let mut world = self.state.world.lock().unwrap();
        world
            .roles
            .get_mut(guild_id)
            .unwrap()
            .push((role_id.to_owned(), permissions));
        world
            .bot_roles
            .get_mut(guild_id)
            .unwrap()
            .push(role_id.to_owned());
    }

    pub fn add_channel(&self, guild_id: &str, channel_id: &str) {
        self.state.world.lock().unwrap().channels.insert(
            channel_id.to_owned(),
            Channel {
                guild_id: guild_id.to_owned(),
                kind: GUILD_TEXT,
                parent_id: None,
                overwrites: Vec::new(),
            },
        );
    }

    pub fn add_thread(&self, guild_id: &str, thread_id: &str, parent_id: &str) {
        self.state.world.lock().unwrap().channels.insert(
            thread_id.to_owned(),
            Channel {
                guild_id: guild_id.to_owned(),
                kind: PUBLIC_THREAD,
                parent_id: Some(parent_id.to_owned()),
                overwrites: Vec::new(),
            },
        );
    }

    pub fn overwrite(&self, channel_id: &str, target_id: &str, allow: u64, deny: u64) {
        self.state
            .world
            .lock()
            .unwrap()
            .channels
            .get_mut(channel_id)
            .unwrap()
            .overwrites
            .push((target_id.to_owned(), allow, deny));
    }

    pub fn add_webhook(&self, channel_id: &str, owner_id: &str) -> Webhook {
        self.state
            .world
            .lock()
            .unwrap()
            .add_webhook(channel_id, owner_id)
    }

    pub fn webhooks(&self, channel_id: &str) -> Vec<Webhook> {
        self.state
            .world
            .lock()
            .unwrap()
            .webhooks
            .iter()
            .filter(|webhook| webhook.channel_id == channel_id)
            .cloned()
            .collect()
    }

    pub fn answer(&self, destination: &str, answers: impl IntoIterator<Item = Answer>) {
        self.state
            .world
            .lock()
            .unwrap()
            .answers
            .insert(destination.to_owned(), answers.into_iter().collect());
    }

    pub fn hold(&self, destination: &str) {
        self.state
            .world
            .lock()
            .unwrap()
            .held
            .insert(destination.to_owned());
    }

    pub fn release(&self, destination: &str) {
        self.state.world.lock().unwrap().held.remove(destination);
        self.state.changed.notify_waiters();
    }

    pub fn sent_count(&self) -> usize {
        self.state.world.lock().unwrap().sent.len()
    }

    pub fn sent_to(&self, destination: &str) -> Vec<Sent> {
        self.state
            .world
            .lock()
            .unwrap()
            .sent
            .iter()
            .filter(|sent| sent.destination == destination)
            .cloned()
            .collect()
    }

    pub async fn sent(&self, index: usize) -> Sent {
        loop {
            let changed = self.state.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(message) = self.state.world.lock().unwrap().sent.get(index) {
                return message.clone();
            }
            changed.await;
        }
    }

    pub async fn reply(&self, interaction_token: &str) -> Value {
        loop {
            let changed = self.state.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(reply) = self
                .state
                .world
                .lock()
                .unwrap()
                .replies
                .get(interaction_token)
            {
                return reply.clone();
            }
            changed.await;
        }
    }

    pub async fn followup(&self, interaction_token: &str, index: usize) -> Value {
        loop {
            let changed = self.state.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(followup) = self
                .state
                .world
                .lock()
                .unwrap()
                .followups
                .get(interaction_token)
                .and_then(|entries| entries.get(index))
            {
                return followup.clone();
            }
            changed.await;
        }
    }

    pub async fn webhook_deleted(&self, webhook_id: &str) {
        loop {
            let changed = self.state.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let is_deleted = !self
                .state
                .world
                .lock()
                .unwrap()
                .webhooks
                .iter()
                .any(|webhook| webhook.id == webhook_id);
            if is_deleted {
                return;
            }
            changed.await;
        }
    }
}

impl World {
    fn add_webhook(&mut self, channel_id: &str, owner_id: &str) -> Webhook {
        self.add_named_webhook(channel_id, owner_id, None, None)
    }

    fn add_named_webhook(
        &mut self,
        channel_id: &str,
        owner_id: &str,
        name: Option<String>,
        avatar: Option<String>,
    ) -> Webhook {
        self.next_webhook += 1;
        let webhook = Webhook {
            id: format!("webhook-{}", self.next_webhook),
            token: format!("webhook-token-{}", self.next_webhook),
            channel_id: channel_id.to_owned(),
            owner_id: owner_id.to_owned(),
            name,
            avatar,
        };
        self.webhooks.push(webhook.clone());
        webhook
    }
}

impl Webhook {
    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "token": self.token,
            "channel_id": self.channel_id,
            "user": {"id": self.owner_id},
        })
    }
}

impl Drop for FakeDiscord {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn state(cx: &Cx) -> &Arc<State> {
    app_context(cx)
}

fn ok(body: Value) -> Result<(StatusCode, Json<Value>)> {
    Ok((StatusCode::OK, Json(body)))
}

fn rejection(status: StatusCode, code: u32, message: &str) -> Result<(StatusCode, Json<Value>)> {
    Ok((status, Json(json!({"code": code, "message": message}))))
}

fn has_bot_auth(cx: &Cx) -> bool {
    headers(cx)
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .strip_prefix("Bot ")
                .is_some_and(|token| !token.is_empty())
        })
}

async fn json_body(body: Body) -> Result<Value> {
    let bytes = to_bytes(body, 1024 * 1024).await?;
    Ok(serde_json::from_slice(&bytes)
        .map_err(|error| bad_request(format!("invalid JSON: {error}")))?)
}

#[route(GET "/api/v10/channels/{channel_id}")]
async fn get_channel(cx: &Cx) -> Result<(StatusCode, Json<Value>)> {
    if !has_bot_auth(cx) {
        return rejection(StatusCode::UNAUTHORIZED, 0, "401: Unauthorized");
    }
    let channel_id = path_param_segment(cx, "channel_id");
    let world = state(cx).world.lock().unwrap();
    let Some(channel) = world.channels.get(channel_id) else {
        return rejection(StatusCode::NOT_FOUND, 10003, "Unknown Channel");
    };
    ok(json!({
        "id": channel_id,
        "type": channel.kind,
        "guild_id": channel.guild_id,
        "parent_id": channel.parent_id,
        "permission_overwrites": channel
            .overwrites
            .iter()
            .map(|(id, allow, deny)| json!({
                "id": id,
                "allow": allow.to_string(),
                "deny": deny.to_string(),
            }))
            .collect::<Vec<_>>(),
    }))
}

#[route(GET "/api/v10/guilds/{guild_id}")]
async fn get_guild(cx: &Cx) -> Result<(StatusCode, Json<Value>)> {
    if !has_bot_auth(cx) {
        return rejection(StatusCode::UNAUTHORIZED, 0, "401: Unauthorized");
    }
    let guild_id = path_param_segment(cx, "guild_id");
    let world = state(cx).world.lock().unwrap();
    let Some(roles) = world.roles.get(guild_id) else {
        return rejection(StatusCode::NOT_FOUND, 10004, "Unknown Guild");
    };
    ok(json!({
        "id": guild_id,
        "roles": roles
            .iter()
            .map(|(id, permissions)| json!({"id": id, "permissions": permissions.to_string()}))
            .collect::<Vec<_>>(),
    }))
}

#[route(GET "/api/v10/guilds/{guild_id}/members/{user_id}")]
async fn get_member(cx: &Cx) -> Result<(StatusCode, Json<Value>)> {
    if !has_bot_auth(cx) {
        return rejection(StatusCode::UNAUTHORIZED, 0, "401: Unauthorized");
    }
    let guild_id = path_param_segment(cx, "guild_id");
    let user_id = path_param_segment(cx, "user_id");
    let world = state(cx).world.lock().unwrap();
    match world.bot_roles.get(guild_id) {
        Some(roles) if user_id == BOT_ID => ok(json!({"user": {"id": BOT_ID}, "roles": roles})),
        _ => rejection(StatusCode::NOT_FOUND, 10007, "Unknown Member"),
    }
}

#[route(GET "/api/v10/channels/{channel_id}/webhooks")]
async fn get_webhooks(cx: &Cx) -> Result<(StatusCode, Json<Value>)> {
    if !has_bot_auth(cx) {
        return rejection(StatusCode::UNAUTHORIZED, 0, "401: Unauthorized");
    }
    let channel_id = path_param_segment(cx, "channel_id");
    let world = state(cx).world.lock().unwrap();
    ok(world
        .webhooks
        .iter()
        .filter(|webhook| webhook.channel_id == channel_id)
        .map(Webhook::json)
        .collect())
}

#[route(POST "/api/v10/channels/{channel_id}/webhooks")]
async fn create_webhook(cx: &Cx, body: Body) -> Result<(StatusCode, Json<Value>)> {
    if !has_bot_auth(cx) {
        return rejection(StatusCode::UNAUTHORIZED, 0, "401: Unauthorized");
    }
    let body = json_body(body).await?;
    let name = body["name"].as_str().map(str::to_owned);
    let avatar = body["avatar"].as_str().map(str::to_owned);
    assert!(name.is_some());
    assert!(
        avatar
            .as_deref()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    let channel_id = path_param_segment(cx, "channel_id");
    let webhook = state(cx)
        .world
        .lock()
        .unwrap()
        .add_named_webhook(channel_id, BOT_ID, name, avatar);
    ok(webhook.json())
}

#[route(DELETE "/api/v10/webhooks/{webhook_id}/{webhook_token}")]
async fn delete_webhook(cx: &Cx) -> Result<StatusCode> {
    let webhook_id = path_param_segment(cx, "webhook_id");
    let webhook_token = path_param_segment(cx, "webhook_token");
    let state = state(cx);
    let removed = {
        let mut world = state.world.lock().unwrap();
        let before = world.webhooks.len();
        world
            .webhooks
            .retain(|webhook| webhook.id != webhook_id || webhook.token != webhook_token);
        world.webhooks.len() < before
    };
    state.changed.notify_waiters();
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Ok(StatusCode::NOT_FOUND)
    }
}

#[route(POST "/api/v10/webhooks/{webhook_id}/{webhook_token}")]
async fn execute_webhook(cx: &Cx, body: Body) -> Result<Response> {
    let webhook_id = path_param_segment(cx, "webhook_id");
    let webhook_token = path_param_segment(cx, "webhook_token");
    if webhook_id == BOT_ID {
        let body = json_body(body).await?;
        let token = webhook_token.to_owned();
        let state = state(cx);
        state
            .world
            .lock()
            .unwrap()
            .followups
            .entry(token)
            .or_default()
            .push(body.clone());
        state.changed.notify_waiters();
        return (StatusCode::OK, Json(body)).into_response(cx);
    }
    let is_token_mismatch = {
        let world = state(cx).world.lock().unwrap();
        world
            .webhooks
            .iter()
            .find(|webhook| webhook.id == webhook_id)
            .is_some_and(|webhook| webhook.token != webhook_token)
    };
    if is_token_mismatch {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"code": 50027, "message": "Invalid Webhook Token"})),
        )
            .into_response(cx);
    }
    let thread_id = uri(cx)
        .query()
        .and_then(|query| query.strip_prefix("thread_id="))
        .map(str::to_owned);
    deliver(cx, webhook_id, thread_id, body, false).await
}

#[route(POST "/api/v10/channels/{channel_id}/messages")]
async fn create_message(cx: &Cx, body: Body) -> Result<Response> {
    if !has_bot_auth(cx) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"code": 0, "message": "401: Unauthorized"})),
        )
            .into_response(cx);
    }
    deliver(cx, path_param_segment(cx, "channel_id"), None, body, true).await
}

async fn deliver(
    cx: &Cx,
    destination: &str,
    thread_id: Option<String>,
    body: Body,
    is_bot_message: bool,
) -> Result<Response> {
    let body = json_body(body).await?;
    let state = state(cx);
    state.world.lock().unwrap().sent.push(Sent {
        destination: destination.to_owned(),
        thread_id,
        headers: headers(cx).clone(),
        body,
    });
    state.changed.notify_waiters();
    let answer = loop {
        let changed = state.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        {
            let mut world = state.world.lock().unwrap();
            if !world.held.contains(destination) {
                let answers = world.answers.entry(destination.to_owned()).or_default();
                break if answers.len() > 1 {
                    answers.pop_front()
                } else {
                    answers.front().copied()
                }
                .unwrap_or(Answer::Accepted);
            }
        }
        changed.await;
    };
    match answer {
        Answer::Accepted => {
            if is_bot_message {
                (StatusCode::OK, Json(json!({"id": "msg-1"}))).into_response(cx)
            } else {
                StatusCode::NO_CONTENT.into_response(cx)
            }
        }
        Answer::AcceptedWithCooldown(reset_after) => {
            let mut headers = HeaderMap::new();
            headers.insert("x-ratelimit-bucket", HeaderValue::from_static("bucket"));
            headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
            headers.insert(
                "x-ratelimit-reset-after",
                reset_after.to_string().parse().unwrap(),
            );
            if is_bot_message {
                (StatusCode::OK, headers, Json(json!({"id": "msg-1"}))).into_response(cx)
            } else {
                (StatusCode::NO_CONTENT, headers).into_response(cx)
            }
        }
        Answer::Status(status, body) => (status, body).into_response(cx),
        Answer::Custom {
            status,
            headers,
            body,
        } => {
            let headers: HeaderMap = headers
                .iter()
                .map(|(name, value)| (name.parse().unwrap(), HeaderValue::from_static(value)))
                .collect();
            (status, headers, body).into_response(cx)
        }
        Answer::RateLimit {
            is_global,
            retry_after,
        } => {
            let mut headers = HeaderMap::new();
            headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
            headers.insert("retry-after", retry_after.to_string().parse().unwrap());
            if is_global {
                headers.insert("x-ratelimit-global", HeaderValue::from_static("true"));
            } else {
                headers.insert("x-ratelimit-bucket", HeaderValue::from_static("bucket"));
                headers.insert(
                    "x-ratelimit-reset-after",
                    retry_after.to_string().parse().unwrap(),
                );
            }
            let body = json!({"retry_after": retry_after, "global": is_global}).to_string();
            (StatusCode::TOO_MANY_REQUESTS, headers, body).into_response(cx)
        }
    }
}

#[route(PATCH "/api/v10/webhooks/{application_id}/{interaction_token}/messages/@original")]
async fn edit_reply(cx: &Cx, body: Body) -> Result<(StatusCode, Json<Value>)> {
    assert_eq!(path_param_segment(cx, "application_id"), BOT_ID);
    let body = json_body(body).await?;
    let token = path_param_segment(cx, "interaction_token").to_owned();
    let state = state(cx);
    state
        .world
        .lock()
        .unwrap()
        .replies
        .insert(token, body.clone());
    state.changed.notify_waiters();
    ok(body)
}
