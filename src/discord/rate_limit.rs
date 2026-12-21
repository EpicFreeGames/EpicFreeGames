use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    num::{NonZeroU16, NonZeroUsize},
    time::Duration,
};

use chrono::{DateTime, Utc};
use reqwest::header::HeaderMap;
use sha2::{Digest as _, Sha256};
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

use super::{RateLimit, RateLimitScope, guard::SendDecision};
use crate::clock::Clock;

const MAX_RATE_LIMIT_DELAY: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquireError {
    RateLimited(Duration),
    Deadline,
}

#[derive(Clone)]
pub struct RateLimiter {
    commands: mpsc::UnboundedSender<Command>,
    clock: Clock,
}

impl RateLimiter {
    pub fn new(max_in_flight: NonZeroUsize, clock: Clock) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        tokio::spawn(run(receiver, max_in_flight, clock.clone()));
        Self { commands, clock }
    }

    pub async fn try_acquire(&self, route: RouteKey) -> Result<Permit, SendDecision> {
        let (ready, receiver) = oneshot::channel();
        self.commands
            .send(Command::TryAcquire { route, ready })
            .expect("rate limiter is running");
        receiver.await.expect("rate limiter is running")
    }

    pub async fn global_decision(&self, is_bot: bool) -> SendDecision {
        let (ready, receiver) = oneshot::channel();
        let global = if is_bot {
            GlobalKey::bot()
        } else {
            GlobalKey::webhook()
        };
        self.commands
            .send(Command::GlobalDecision { global, ready })
            .expect("rate limiter is running");
        receiver.await.expect("rate limiter is running")
    }

    pub async fn acquire_until(
        &self,
        route: RouteKey,
        deadline: Instant,
    ) -> Result<Permit, AcquireError> {
        let (ready, receiver) = oneshot::channel();
        self.commands
            .send(Command::AcquireUntil {
                route: route.clone(),
                deadline,
                ready,
            })
            .expect("rate limiter is running");
        match self.clock.timeout_at(deadline, receiver).await {
            Ok(Ok(Ok(permit))) => Ok(permit),
            Ok(Ok(Err(retry_after))) => Err(AcquireError::RateLimited(
                retry_after.max(Duration::from_millis(10)),
            )),
            _ => {
                let (ready, receiver) = oneshot::channel();
                self.commands
                    .send(Command::RetryDelay { route, ready })
                    .expect("rate limiter is running");
                let retry_after = receiver.await.expect("rate limiter is running");
                if retry_after.is_zero() {
                    Err(AcquireError::Deadline)
                } else {
                    Err(AcquireError::RateLimited(
                        retry_after.max(Duration::from_millis(10)),
                    ))
                }
            }
        }
    }

    #[cfg(test)]
    pub async fn acquire(&self, route: RouteKey) -> Permit {
        let (ready, receiver) = oneshot::channel();
        self.commands
            .send(Command::Acquire(Pending {
                route,
                ready: PendingSender::Unbounded(ready),
            }))
            .expect("rate limiter is running");
        receiver.await.expect("rate limiter is running")
    }
}

pub struct Permit {
    route: Option<RouteKey>,
    completions: mpsc::UnboundedSender<Completion>,
}

impl Permit {
    pub fn block_global(&self, retry_at: Instant) {
        let route = self.route.as_ref().expect("permit is incomplete");
        if let Some(global) = &route.global {
            let _ = self.completions.send(Completion::BlockGlobal {
                global: *global,
                retry_at,
            });
        }
    }

    pub fn complete(mut self, observation: Observation) {
        let route = self.route.take().expect("permit is incomplete");
        let _ = self
            .completions
            .send(Completion::Complete { route, observation });
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Some(route) = self.route.take() {
            let _ = self.completions.send(Completion::Failed { route });
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct RouteKey {
    route: Route,
    major: Major,
    global: Option<GlobalKey>,
}

impl RouteKey {
    pub fn execute_webhook(webhook_id: &str, webhook_token: &str) -> Self {
        Self {
            route: Route::ExecuteWebhook,
            major: Major::Webhook {
                webhook_id: webhook_id.to_owned(),
                token_hash: Sha256::digest(webhook_token.as_bytes()).into(),
            },
            global: Some(GlobalKey::webhook()),
        }
    }

    pub fn create_message(channel_id: &str) -> Self {
        Self {
            route: Route::CreateMessage,
            major: Major::Channel(channel_id.to_owned()),
            global: Some(GlobalKey::bot()),
        }
    }

    pub fn get_channel(channel_id: &str) -> Self {
        Self {
            route: Route::Named("GET /channels/{channel.id}"),
            major: Major::Channel(channel_id.to_owned()),
            global: Some(GlobalKey::bot()),
        }
    }

    pub fn list_channel_webhooks(channel_id: &str) -> Self {
        Self {
            route: Route::Named("GET /channels/{channel.id}/webhooks"),
            major: Major::Channel(channel_id.to_owned()),
            global: Some(GlobalKey::bot()),
        }
    }

    pub fn create_webhook(channel_id: &str) -> Self {
        Self {
            route: Route::Named("POST /channels/{channel.id}/webhooks"),
            major: Major::Channel(channel_id.to_owned()),
            global: Some(GlobalKey::bot()),
        }
    }

    pub fn get_guild(guild_id: &str) -> Self {
        Self {
            route: Route::Named("GET /guilds/{guild.id}"),
            major: Major::Guild(guild_id.to_owned()),
            global: Some(GlobalKey::bot()),
        }
    }

    pub fn get_guild_member(guild_id: &str) -> Self {
        Self {
            route: Route::Named("GET /guilds/{guild.id}/members/{user.id}"),
            major: Major::Guild(guild_id.to_owned()),
            global: Some(GlobalKey::bot()),
        }
    }

    pub fn register_global_commands(application_id: &str) -> Self {
        Self {
            route: Route::Named("PUT /applications/{application.id}/commands"),
            major: Major::Guild(application_id.to_owned()),
            global: Some(GlobalKey::bot()),
        }
    }

    pub fn delete_webhook(webhook_id: &str, webhook_token: &str) -> Self {
        Self {
            route: Route::Named("DELETE /webhooks/{webhook.id}/{webhook.token}"),
            major: Major::Webhook {
                webhook_id: webhook_id.to_owned(),
                token_hash: Sha256::digest(webhook_token.as_bytes()).into(),
            },
            global: Some(GlobalKey::webhook()),
        }
    }

    pub fn edit_interaction_reply(application_id: &str, interaction_token: &str) -> Self {
        Self {
            route: Route::Named(
                "PATCH /webhooks/{application.id}/{interaction.token}/messages/@original",
            ),
            major: Major::Webhook {
                webhook_id: application_id.to_owned(),
                token_hash: Sha256::digest(interaction_token.as_bytes()).into(),
            },
            global: None,
        }
    }

    pub fn create_interaction_followup(application_id: &str, interaction_token: &str) -> Self {
        Self {
            route: Route::Named("POST /webhooks/{application.id}/{interaction.token}"),
            major: Major::Webhook {
                webhook_id: application_id.to_owned(),
                token_hash: Sha256::digest(interaction_token.as_bytes()).into(),
            },
            global: None,
        }
    }

    #[cfg(test)]
    fn test(route: u16, global_limit: Option<u16>) -> Self {
        Self::test_with_major(route, route, global_limit)
    }

    #[cfg(test)]
    fn test_with_major(route: u16, major: u16, global_limit: Option<u16>) -> Self {
        Self {
            route: Route::Test(route),
            major: Major::Test(major),
            global: global_limit.map(|limit| GlobalKey {
                identity: GlobalIdentity::Test,
                limit: Some(NonZeroU16::new(limit).expect("test limit is non-zero")),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
enum Route {
    ExecuteWebhook,
    CreateMessage,
    Named(&'static str),
    #[cfg(test)]
    Test(u16),
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum Major {
    Webhook {
        webhook_id: String,
        token_hash: [u8; 32],
    },
    Channel(String),
    Guild(String),
    #[cfg(test)]
    Test(u16),
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
enum GlobalIdentity {
    WebhookIp,
    BotToken,
    #[cfg(test)]
    Test,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct GlobalKey {
    identity: GlobalIdentity,
    limit: Option<NonZeroU16>,
}

impl GlobalKey {
    fn webhook() -> Self {
        Self {
            identity: GlobalIdentity::WebhookIp,
            limit: None,
        }
    }

    fn bot() -> Self {
        Self {
            identity: GlobalIdentity::BotToken,
            limit: NonZeroU16::new(32),
        }
    }
}

#[derive(Clone, Default)]
pub struct Observation {
    bucket_id: Option<String>,
    remaining: Option<u16>,
    reset_after: Option<Duration>,
    retry_after: Option<Duration>,
    globally_limited: bool,
    is_shared: bool,
}

impl Observation {
    pub fn from_headers(headers: &HeaderMap, now: DateTime<Utc>) -> Self {
        let remaining =
            header(headers, "x-ratelimit-remaining").and_then(|value| value.parse().ok());
        let mut reset_after = header_duration(headers, "x-ratelimit-reset-after")
            .or_else(|| reset_at_duration(headers, now));
        if remaining == Some(0) && reset_after.is_none() {
            reset_after = Some(Duration::from_secs(1));
        }
        Self {
            bucket_id: header(headers, "x-ratelimit-bucket").map(str::to_owned),
            remaining,
            reset_after,
            retry_after: header_duration(headers, "retry-after"),
            globally_limited: header(headers, "x-ratelimit-global") == Some("true")
                || header(headers, "x-ratelimit-scope") == Some("global"),
            is_shared: header(headers, "x-ratelimit-scope") == Some("shared"),
        }
    }

    pub fn global_retry_after(&self) -> Option<Duration> {
        if self.globally_limited {
            self.retry_after.or(self.reset_after)
        } else {
            None
        }
    }

    pub fn is_global(&self) -> bool {
        self.globally_limited
    }

    pub fn cooldown(&self, now: Instant) -> Option<RateLimit> {
        (self.remaining == Some(0)).then(|| RateLimit {
            retry_at: now + self.retry_delay(),
            scope: if self.globally_limited {
                RateLimitScope::Global
            } else if self.is_shared {
                RateLimitScope::Shared
            } else {
                RateLimitScope::Route
            },
        })
    }

    pub fn retry_delay(&self) -> Duration {
        self.reset_after.unwrap_or(Duration::from_secs(1))
    }

    pub fn rate_limited(&mut self, retry_after: Option<Duration>, global: bool) {
        self.remaining = Some(0);
        self.reset_after = retry_after
            .or(self.retry_after)
            .or(self.reset_after)
            .or(Some(Duration::from_secs(1)));
        self.globally_limited |= global;
    }
}

pub fn reported_retry_after(headers: &HeaderMap, now: DateTime<Utc>) -> Option<Duration> {
    let reset_after = header_duration(headers, "x-ratelimit-reset-after")
        .or_else(|| reset_at_duration(headers, now));
    let retry_after = header_duration(headers, "retry-after");
    match (reset_after, retry_after) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub fn duration(seconds: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(seconds)
        .ok()
        .map(|value| value.min(MAX_RATE_LIMIT_DELAY))
}

fn timer_delay(value: Duration) -> Duration {
    value.min(MAX_RATE_LIMIT_DELAY)
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn header_duration(headers: &HeaderMap, name: &str) -> Option<Duration> {
    header(headers, name)
        .and_then(|value| value.parse().ok())
        .and_then(duration)
}

fn reset_at_duration(headers: &HeaderMap, now: DateTime<Utc>) -> Option<Duration> {
    let reset_at = header(headers, "x-ratelimit-reset")?.parse::<f64>().ok()?;
    if !reset_at.is_finite() {
        return None;
    }
    let now = now.timestamp_micros() as f64 / 1_000_000.0;
    duration((reset_at - now).max(0.0))
}

enum Command {
    #[cfg(test)]
    Acquire(Pending),
    AcquireUntil {
        route: RouteKey,
        deadline: Instant,
        ready: oneshot::Sender<Result<Permit, Duration>>,
    },
    TryAcquire {
        route: RouteKey,
        ready: oneshot::Sender<Result<Permit, SendDecision>>,
    },
    GlobalDecision {
        global: GlobalKey,
        ready: oneshot::Sender<SendDecision>,
    },
    RetryDelay {
        route: RouteKey,
        ready: oneshot::Sender<Duration>,
    },
}

enum Completion {
    BlockGlobal {
        global: GlobalKey,
        retry_at: Instant,
    },
    Complete {
        route: RouteKey,
        observation: Observation,
    },
    Failed {
        route: RouteKey,
    },
}

enum PendingSender {
    #[cfg(test)]
    Unbounded(oneshot::Sender<Permit>),
    Bounded(oneshot::Sender<Result<Permit, Duration>>),
}

impl PendingSender {
    fn send_permit(self, permit: Permit) -> bool {
        let failed = match self {
            #[cfg(test)]
            Self::Unbounded(sender) => sender.send(permit).err(),
            Self::Bounded(sender) => sender
                .send(Ok(permit))
                .err()
                .map(|result| result.expect("bounded sender always wraps permit")),
        };
        if let Some(mut permit) = failed {
            permit.route = None;
            false
        } else {
            true
        }
    }
}

struct Pending {
    route: RouteKey,
    ready: PendingSender,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum QueueKey {
    Route(RouteKey),
    Bucket {
        id: String,
        major: Major,
        global: Option<GlobalKey>,
    },
}

#[derive(Default)]
struct Queue {
    in_flight: bool,
    pending: VecDeque<Pending>,
    remaining: Option<u16>,
    reset: Option<TimerKey>,
}

struct Global {
    remaining: u16,
    reset: Option<TimerKey>,
}

impl Global {
    fn new(key: &GlobalKey) -> Self {
        Self {
            remaining: key.limit.map_or(u16::MAX, NonZeroU16::get),
            reset: None,
        }
    }
}

enum Timer {
    Queue(QueueKey),
    Global(GlobalKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TimerKey {
    deadline: Instant,
    id: u64,
}

#[derive(Default)]
struct Timers {
    next_id: u64,
    entries: BTreeMap<TimerKey, Timer>,
}

impl Timers {
    fn insert_at(&mut self, timer: Timer, deadline: Instant) -> TimerKey {
        self.next_id += 1;
        let key = TimerKey {
            deadline,
            id: self.next_id,
        };
        self.entries.insert(key, timer);
        key
    }

    fn reset_at(&mut self, key: TimerKey, deadline: Instant) -> TimerKey {
        let timer = self.entries.remove(&key).expect("timer is scheduled");
        self.insert_at(timer, deadline)
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.entries.first_key_value().map(|(key, _)| key.deadline)
    }

    fn pop_expired(&mut self, now: Instant) -> Option<Timer> {
        let (key, _) = self.entries.first_key_value()?;
        if key.deadline > now {
            return None;
        }
        self.entries.pop_first().map(|(_, timer)| timer)
    }
}

struct State {
    clock: Clock,
    max_in_flight: usize,
    in_flight: usize,
    completions: mpsc::UnboundedSender<Completion>,
    routes: HashMap<RouteKey, String>,
    bucket_routes: HashMap<QueueKey, Vec<RouteKey>>,
    queues: HashMap<QueueKey, Queue>,
    runnable: VecDeque<QueueKey>,
    runnable_set: HashSet<QueueKey>,
    globals: HashMap<GlobalKey, Global>,
    timers: Timers,
}

impl State {
    fn new(
        max_in_flight: NonZeroUsize,
        clock: Clock,
        completions: mpsc::UnboundedSender<Completion>,
    ) -> Self {
        Self {
            clock,
            max_in_flight: max_in_flight.get(),
            in_flight: 0,
            completions,
            routes: HashMap::new(),
            bucket_routes: HashMap::new(),
            queues: HashMap::new(),
            runnable: VecDeque::new(),
            runnable_set: HashSet::new(),
            globals: HashMap::new(),
            timers: Timers::default(),
        }
    }

    fn expire_timers(&mut self) {
        while let Some(timer) = self.timers.pop_expired(self.clock.now()) {
            self.timer(timer);
        }
    }

    fn queue_key(&self, route: &RouteKey) -> QueueKey {
        self.routes.get(route).map_or_else(
            || QueueKey::Route(route.clone()),
            |id| QueueKey::Bucket {
                id: id.clone(),
                major: route.major.clone(),
                global: route.global,
            },
        )
    }

    fn retry_delay(&self, route: &RouteKey) -> Duration {
        let queue_reset = self
            .queues
            .get(&self.queue_key(route))
            .filter(|queue| queue.remaining == Some(0))
            .and_then(|queue| queue.reset.as_ref());
        let global_reset = route
            .global
            .as_ref()
            .and_then(|key| self.globals.get(key))
            .filter(|global| global.remaining == 0)
            .and_then(|global| global.reset.as_ref());
        queue_reset
            .into_iter()
            .chain(global_reset)
            .map(|key| key.deadline.saturating_duration_since(self.clock.now()))
            .max()
            .unwrap_or_default()
    }

    fn global_decision(&self, key: &GlobalKey) -> SendDecision {
        self.globals
            .get(key)
            .filter(|global| global.remaining == 0)
            .and_then(|global| global.reset.as_ref())
            .filter(|reset| reset.deadline > self.clock.now())
            .map_or(SendDecision::Allowed, |reset| {
                SendDecision::WaitUntil(reset.deadline)
            })
    }

    fn try_acquire(&mut self, route: RouteKey) -> Result<Permit, SendDecision> {
        let retry_after = self.retry_delay(&route);
        if !retry_after.is_zero() {
            return Err(SendDecision::WaitUntil(self.clock.now() + retry_after));
        }
        let key = self.queue_key(&route);
        let is_busy = self.in_flight >= self.max_in_flight
            || self.queues.get(&key).is_some_and(|queue| {
                queue.in_flight || !queue.pending.is_empty() || queue.remaining == Some(0)
            })
            || route.global.as_ref().is_some_and(|global| {
                !matches!(self.global_decision(global), SendDecision::Allowed)
            });
        if is_busy {
            return Err(SendDecision::WaitUntil(
                self.clock.now() + Duration::from_millis(10),
            ));
        }
        let queue = self.queues.entry(key).or_default();
        queue.in_flight = true;
        if let Some(remaining) = queue.remaining.as_mut() {
            *remaining = remaining.saturating_sub(1);
        }
        self.in_flight += 1;
        if let Some(global) = &route.global {
            self.consume_global(*global);
        }
        Ok(Permit {
            route: Some(route),
            completions: self.completions.clone(),
        })
    }

    fn acquire(&mut self, pending: Pending) {
        let key = self.queue_key(&pending.route);
        self.queues
            .entry(key.clone())
            .or_default()
            .pending
            .push_back(pending);
        self.schedule(key);
        self.drain();
    }

    fn acquire_until(
        &mut self,
        route: RouteKey,
        deadline: Instant,
        ready: oneshot::Sender<Result<Permit, Duration>>,
    ) {
        let retry_after = self.retry_delay(&route);
        if !retry_after.is_zero() && self.clock.now() + retry_after >= deadline {
            let _ = ready.send(Err(retry_after));
            return;
        }
        self.acquire(Pending {
            route,
            ready: PendingSender::Bounded(ready),
        });
    }

    fn complete(&mut self, route: RouteKey, observation: Option<Observation>) {
        self.in_flight = self
            .in_flight
            .checked_sub(1)
            .expect("a completed permit was in flight");
        let old_key = self.queue_key(&route);
        if let Some(queue) = self.queues.get_mut(&old_key) {
            queue.in_flight = false;
        }

        let Some(observation) = observation else {
            self.schedule(old_key.clone());
            self.remove_if_idle(&old_key);
            self.drain();
            return;
        };

        if observation.globally_limited {
            if let Some(global) = &route.global {
                self.block_global(
                    global,
                    self.clock.now() + timer_delay(observation.retry_delay()),
                );
            }
            self.schedule(old_key.clone());
            self.remove_if_idle(&old_key);
            self.drain();
            return;
        }

        let key = match observation.bucket_id {
            Some(bucket_id) => {
                let key = QueueKey::Bucket {
                    id: bucket_id.clone(),
                    major: route.major.clone(),
                    global: route.global,
                };
                if let Some(previous_bucket_id) = self.routes.insert(route.clone(), bucket_id) {
                    let previous_key = QueueKey::Bucket {
                        id: previous_bucket_id,
                        major: route.major.clone(),
                        global: route.global,
                    };
                    if previous_key != key
                        && let Some(entries) = self.bucket_routes.get_mut(&previous_key)
                    {
                        entries.retain(|existing| existing != &route);
                    }
                }
                let entries = self.bucket_routes.entry(key.clone()).or_default();
                if !entries.contains(&route) {
                    entries.push(route.clone());
                }
                if key != old_key {
                    self.move_pending(&route, &old_key, &key);
                }
                key
            }
            None => old_key.clone(),
        };

        let now = self.clock.now();
        let queue = self.queues.entry(key.clone()).or_default();
        if let Some(reset_after) = observation.reset_after.map(timer_delay) {
            queue.reset = Some(match queue.reset {
                Some(reset) => self.timers.reset_at(reset, now + reset_after),
                None => self
                    .timers
                    .insert_at(Timer::Queue(key.clone()), now + reset_after),
            });
        }
        if queue.reset.is_some() {
            if observation.remaining.is_some() {
                queue.remaining = observation.remaining;
            }
        } else {
            queue.remaining = None;
        }

        self.schedule(old_key.clone());
        if key != old_key {
            self.remove_if_idle(&old_key);
            self.schedule(key.clone());
        }
        self.remove_if_idle(&key);
        self.drain();
    }

    fn move_pending(&mut self, route: &RouteKey, old_key: &QueueKey, new_key: &QueueKey) {
        let Some(old_queue) = self.queues.get_mut(old_key) else {
            return;
        };
        let pending = std::mem::take(&mut old_queue.pending);
        let (mut moved, kept) = pending
            .into_iter()
            .partition(|pending| pending.route == *route);
        old_queue.pending = kept;
        self.queues
            .entry(new_key.clone())
            .or_default()
            .pending
            .append(&mut moved);
    }

    fn schedule(&mut self, key: QueueKey) {
        let ready = self.queues.get(&key).is_some_and(|queue| {
            !queue.in_flight && !queue.pending.is_empty() && queue.remaining != Some(0)
        });
        if ready && self.runnable_set.insert(key.clone()) {
            self.runnable.push_back(key);
        }
    }

    fn drain(&mut self) {
        if self.in_flight == self.max_in_flight {
            return;
        }
        let checks = self.runnable.len();
        for _ in 0..checks {
            if self.in_flight == self.max_in_flight {
                return;
            }
            let Some(key) = self.runnable.pop_front() else {
                return;
            };
            self.runnable_set.remove(&key);
            if self.can_grant(&key) {
                self.grant(&key);
                self.remove_if_idle(&key);
            } else if self.is_waiting_on_global(&key) && self.runnable_set.insert(key.clone()) {
                self.runnable.push_back(key);
            }
        }
    }

    fn is_waiting_on_global(&self, key: &QueueKey) -> bool {
        self.queues.get(key).is_some_and(|queue| {
            !queue.in_flight && !queue.pending.is_empty() && queue.remaining != Some(0)
        })
    }

    fn can_grant(&self, key: &QueueKey) -> bool {
        let Some(queue) = self.queues.get(key) else {
            return false;
        };
        if queue.in_flight || queue.pending.is_empty() || queue.remaining == Some(0) {
            return false;
        }
        queue
            .pending
            .front()
            .and_then(|pending| pending.route.global.as_ref())
            .is_none_or(|global| {
                self.globals
                    .get(global)
                    .is_none_or(|state| state.remaining > 0)
            })
    }

    fn grant(&mut self, key: &QueueKey) {
        loop {
            let Some(pending) = self
                .queues
                .get_mut(key)
                .and_then(|queue| queue.pending.pop_front())
            else {
                return;
            };
            let route = pending.route.clone();
            let permit = Permit {
                route: Some(route.clone()),
                completions: self.completions.clone(),
            };
            if !pending.ready.send_permit(permit) {
                continue;
            }

            let queue = self.queues.get_mut(key).expect("queue exists");
            queue.in_flight = true;
            if let Some(remaining) = queue.remaining.as_mut() {
                *remaining = remaining.saturating_sub(1);
            }
            self.in_flight += 1;
            if let Some(global) = route.global {
                self.consume_global(global);
            }
            return;
        }
    }

    fn consume_global(&mut self, key: GlobalKey) {
        if key.limit.is_none() {
            return;
        }
        let global = self.globals.entry(key).or_insert_with(|| Global::new(&key));
        if global.reset.is_none() {
            global.reset = Some(self.timers.insert_at(
                Timer::Global(key),
                self.clock.now() + Duration::from_secs(1),
            ));
        }
        global.remaining = global.remaining.saturating_sub(1);
    }

    fn block_global(&mut self, key: &GlobalKey, deadline: Instant) {
        let deadline = deadline.min(self.clock.now() + MAX_RATE_LIMIT_DELAY);
        let global = self.globals.entry(*key).or_insert_with(|| Global::new(key));
        global.remaining = 0;
        global.reset = Some(match global.reset {
            Some(reset) => self.timers.reset_at(reset, deadline.max(reset.deadline)),
            None => self.timers.insert_at(Timer::Global(*key), deadline),
        });
    }

    fn timer(&mut self, timer: Timer) {
        match timer {
            Timer::Queue(key) => {
                if let Some(queue) = self.queues.get_mut(&key) {
                    queue.reset = None;
                    queue.remaining = None;
                }
                self.schedule(key.clone());
                self.remove_if_idle(&key);
            }
            Timer::Global(key) => {
                self.globals.remove(&key);
            }
        }
        self.drain();
    }

    fn remove_if_idle(&mut self, key: &QueueKey) {
        let remove = self.queues.get(key).is_some_and(|queue| {
            !queue.in_flight && queue.pending.is_empty() && queue.reset.is_none()
        });
        if !remove {
            return;
        }
        self.queues.remove(key);
        if self.runnable_set.remove(key) {
            self.runnable.retain(|queued| queued != key);
        }
        if let Some(routes) = self.bucket_routes.remove(key) {
            for route in routes {
                self.routes.remove(&route);
            }
        }
    }
}

async fn run(
    mut commands: mpsc::UnboundedReceiver<Command>,
    max_in_flight: NonZeroUsize,
    clock: Clock,
) {
    let (completions_tx, mut completions) = mpsc::unbounded_channel();
    let mut state = State::new(max_in_flight, clock.clone(), completions_tx);
    let mut is_commands_closed = false;
    loop {
        state.expire_timers();
        if is_commands_closed && state.in_flight == 0 {
            break;
        }
        let next_timer = (!is_commands_closed)
            .then(|| state.timers.next_deadline())
            .flatten();
        tokio::select! {
            biased;
            Some(completion) = completions.recv() => {
                state.expire_timers();
                match completion {
                    Completion::BlockGlobal { global, retry_at } => {
                        state.block_global(&global, retry_at);
                    }
                    Completion::Complete { route, observation } => {
                        state.complete(route, Some(observation));
                    }
                    Completion::Failed { route } => state.complete(route, None),
                }
            }
            command = commands.recv(), if !is_commands_closed => match command {
                Some(command) => {
                    state.expire_timers();
                    match command {
                        #[cfg(test)]
                        Command::Acquire(pending) => state.acquire(pending),
                        Command::AcquireUntil {
                            route,
                            deadline,
                            ready,
                        } => state.acquire_until(route, deadline, ready),
                        Command::TryAcquire { route, ready } => {
                            let _ = ready.send(state.try_acquire(route));
                        }
                        Command::GlobalDecision { global, ready } => {
                            let _ = ready.send(state.global_decision(&global));
                        }
                        Command::RetryDelay { route, ready } => {
                            let _ = ready.send(state.retry_delay(&route));
                        }
                    }
                }
                None => is_commands_closed = true,
            },
            () = clock.sleep_until(next_timer.unwrap_or_else(|| clock.now())), if next_timer.is_some() => {}
            else => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroUsize, time::Duration};

    use reqwest::header::{HeaderMap, HeaderValue};

    use super::{Observation, RateLimiter, RouteKey};
    use crate::clock::Clock;

    fn limiter(max_in_flight: usize) -> (RateLimiter, Clock) {
        let clock = Clock::fake();
        (
            RateLimiter::new(NonZeroUsize::new(max_in_flight).unwrap(), clock.clone()),
            clock,
        )
    }

    #[tokio::test]
    async fn concurrency_counts_only_granted_requests() {
        let (limiter, _) = limiter(1);
        let first = limiter.acquire(RouteKey::test(1, None)).await;
        let waiting = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(RouteKey::test(2, None)).await }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());

        first.complete(Observation::default());
        waiting.await.unwrap().complete(Observation::default());
    }

    #[tokio::test]
    async fn cancelled_waiter_does_not_consume_a_slot() {
        let (limiter, _) = limiter(1);
        let first = limiter.acquire(RouteKey::test(1, None)).await;
        let cancelled = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(RouteKey::test(2, None)).await }
        });
        tokio::task::yield_now().await;
        cancelled.abort();
        first.complete(Observation::default());

        limiter
            .acquire(RouteKey::test(3, None))
            .await
            .complete(Observation::default());
    }

    #[tokio::test]
    async fn proactive_global_limit_waits_for_the_next_window() {
        let (limiter, clock) = limiter(2);
        let first = limiter.acquire(RouteKey::test(1, Some(1))).await;
        let waiting = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(RouteKey::test(2, Some(1))).await }
        });
        first.complete(Observation::default());
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());

        clock.advance(Duration::from_secs(1));
        waiting.await.unwrap().complete(Observation::default());
    }

    #[tokio::test]
    async fn global_429_stops_other_routes_until_reset() {
        let (limiter, clock) = limiter(2);
        let first = limiter.acquire(RouteKey::test(1, Some(10))).await;
        let mut observation = Observation::default();
        observation.rate_limited(Some(Duration::from_secs(2)), true);
        first.complete(observation);
        let waiting = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(RouteKey::test(2, Some(10))).await }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());

        clock.advance(Duration::from_secs(2));
        waiting.await.unwrap().complete(Observation::default());
    }

    #[tokio::test]
    async fn a_bounded_wait_returns_the_global_cooldown_for_another_route() {
        let (limiter, clock) = limiter(2);
        let started = clock.now();
        let first = limiter.acquire(RouteKey::test(1, Some(10))).await;
        let mut observation = Observation::default();
        observation.rate_limited(Some(Duration::from_secs(60)), true);
        first.complete(observation);
        clock
            .sleeping_until(started + Duration::from_secs(60))
            .await;

        let bounded = tokio::spawn({
            let limiter = limiter.clone();
            async move {
                limiter
                    .acquire_until(
                        RouteKey::test(2, Some(10)),
                        started + Duration::from_secs(1),
                    )
                    .await
            }
        });
        let remaining = bounded.await.unwrap().err().unwrap();
        assert_eq!(
            remaining,
            super::AcquireError::RateLimited(Duration::from_secs(60))
        );
        let waiting = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(RouteKey::test(2, Some(10))).await }
        });
        clock.advance(Duration::from_secs(59));
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        clock.advance(Duration::from_secs(1));
        waiting.await.unwrap().complete(Observation::default());
    }

    #[tokio::test]
    async fn exhausted_bucket_without_reset_headers_uses_a_fallback() {
        let (limiter, clock) = limiter(2);
        let route = RouteKey::test(1, None);
        let first = limiter.acquire(route.clone()).await;
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
        first.complete(Observation::from_headers(&headers, clock.utc()));
        let waiting = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(route).await }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());

        clock.advance(Duration::from_secs(1));
        waiting.await.unwrap().complete(Observation::default());
    }

    #[tokio::test]
    async fn remaining_without_a_reset_does_not_block_after_a_failed_request() {
        let (limiter, clock) = limiter(1);
        let route = RouteKey::test(1, None);
        let first = limiter.acquire(route.clone()).await;
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-remaining", HeaderValue::from_static("1"));
        first.complete(Observation::from_headers(&headers, clock.utc()));

        let second = limiter.acquire(route.clone()).await;
        drop(second);
        limiter
            .acquire(route)
            .await
            .complete(Observation::default());
    }

    #[tokio::test]
    async fn oversized_reset_is_capped() {
        let (limiter, clock) = limiter(1);
        let route = RouteKey::test(1, None);
        let first = limiter.acquire(route.clone()).await;
        first.complete(Observation {
            remaining: Some(0),
            reset_after: Some(Duration::MAX),
            ..Observation::default()
        });
        let waiting = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(route).await }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());

        clock.advance(super::MAX_RATE_LIMIT_DELAY);
        waiting.await.unwrap().complete(Observation::default());
    }

    #[tokio::test]
    async fn explicit_retry_after_takes_precedence_over_headers() {
        let (limiter, clock) = limiter(1);
        let route = RouteKey::test(1, None);
        let first = limiter.acquire(route.clone()).await;
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("10"));
        headers.insert("x-ratelimit-reset-after", HeaderValue::from_static("1"));
        let mut observation = Observation::from_headers(&headers, clock.utc());
        observation.rate_limited(Some(Duration::from_secs(2)), false);
        first.complete(observation);
        let waiting = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(route).await }
        });
        tokio::task::yield_now().await;

        clock.advance(Duration::from_secs(1));
        assert!(!waiting.is_finished());
        clock.advance(Duration::from_secs(1));
        waiting.await.unwrap().complete(Observation::default());
    }

    #[tokio::test]
    async fn routes_with_the_same_major_merge_into_a_learned_bucket() {
        let (limiter, _) = limiter(1);
        let first_route = RouteKey::test_with_major(1, 9, None);
        let second_route = RouteKey::test_with_major(2, 9, None);
        let first = limiter.acquire(first_route.clone()).await;
        first.complete(Observation {
            bucket_id: Some("shared".to_owned()),
            remaining: Some(3),
            reset_after: Some(Duration::from_secs(60)),
            ..Observation::default()
        });

        let discovering_second = limiter.acquire(second_route.clone()).await;
        let waiting_first = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(first_route).await }
        });
        let waiting_second = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(second_route).await }
        });
        tokio::task::yield_now().await;
        discovering_second.complete(Observation {
            bucket_id: Some("shared".to_owned()),
            remaining: Some(2),
            reset_after: Some(Duration::from_secs(60)),
            ..Observation::default()
        });

        let first = waiting_first.await.unwrap();
        assert!(!waiting_second.is_finished());
        first.complete(Observation::default());
        waiting_second
            .await
            .unwrap()
            .complete(Observation::default());
    }

    #[tokio::test]
    async fn fifo_rotation_prevents_a_hot_route_from_starving_another_route() {
        let (limiter, clock) = limiter(1);
        let hot = RouteKey::test(1, Some(1));
        let cold = RouteKey::test(2, Some(1));
        let first = limiter.acquire(hot.clone()).await;
        let second_hot = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(hot).await }
        });
        let cold_request = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.acquire(cold).await }
        });
        tokio::task::yield_now().await;
        first.complete(Observation::default());

        clock.advance(Duration::from_secs(1));
        let cold = cold_request.await.unwrap();
        assert!(!second_hot.is_finished());
        cold.complete(Observation::default());

        clock.advance(Duration::from_secs(1));
        second_hot.await.unwrap().complete(Observation::default());
    }
}
