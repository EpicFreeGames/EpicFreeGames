use std::{
    collections::BTreeMap,
    error::Error,
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::{DateTime, Timelike as _, Utc};
use reqwest::{StatusCode, header::HeaderMap};
use tokio::{sync::Notify, time::Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::clock::Clock;

const INVALID_REQUEST_THRESHOLD: i64 = 8_000;
const BUCKET_LIFETIME: chrono::Duration = chrono::Duration::minutes(11);
const UNKNOWN_BLOCK_DURATION: Duration = Duration::from_secs(10 * 60);
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(1);
const PEER_REFRESH_TICKS: u32 = 5;
const CHECKPOINT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_UNSAVED_AGE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendDecision {
    Allowed,
    WaitUntil(Instant),
    Paused,
}

#[derive(Clone)]
pub struct InvalidRequestGuard {
    clock: Clock,
    state: Arc<Mutex<State>>,
    checkpoint_requested: Arc<Notify>,
    run_id: String,
}

#[derive(Clone)]
pub struct InvalidRequestBucket {
    pub minute_started_at: DateTime<Utc>,
    pub invalid_count: i64,
}

pub struct GuardSnapshot {
    pub buckets: Vec<InvalidRequestBucket>,
    pub blocked_until: Option<DateTime<Utc>>,
}

pub struct GuardCheckpoint {
    pub run_id: String,
    pub buckets: Vec<InvalidRequestBucket>,
    pub blocked_until: Option<DateTime<Utc>>,
}

#[derive(Debug, thiserror::Error)]
#[error("could not persist Discord request protection")]
pub struct GuardStoreError(#[source] Box<dyn Error + Send + Sync>);

impl GuardStoreError {
    pub fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self(Box::new(source))
    }
}

pub trait GuardStore: Send + Sync {
    fn load_discord_guard(
        &self,
        exclude_run_id: Option<&str>,
    ) -> impl Future<Output = Result<GuardSnapshot, GuardStoreError>> + Send;
    fn save_discord_guard(
        &self,
        checkpoint: &GuardCheckpoint,
    ) -> impl Future<Output = Result<(), GuardStoreError>> + Send;
}

struct CurrentBucket {
    invalid_count: i64,
    saved_count: i64,
    dirty_since: Instant,
}

#[derive(Default)]
struct State {
    is_loaded: bool,
    is_standalone: bool,
    history: Vec<InvalidRequestBucket>,
    current: BTreeMap<DateTime<Utc>, CurrentBucket>,
    blocked_until: Option<DateTime<Utc>>,
    saved_blocked_until: Option<DateTime<Utc>>,
    block_dirty_since: Option<Instant>,
}

impl State {
    fn prune(&mut self, now: DateTime<Utc>) {
        self.history
            .retain(|bucket| bucket.minute_started_at + BUCKET_LIFETIME > now);
        self.current
            .retain(|started_at, _| *started_at + BUCKET_LIFETIME > now);
        if self.blocked_until.is_some_and(|deadline| deadline <= now) {
            self.blocked_until = None;
            self.saved_blocked_until = None;
            self.block_dirty_since = None;
        }
    }

    fn total_invalid_count(&self) -> u64 {
        let history: i64 = self.history.iter().map(|bucket| bucket.invalid_count).sum();
        let current: i64 = self
            .current
            .values()
            .map(|bucket| bucket.invalid_count)
            .sum();
        (history + current).max(0) as u64
    }
}

impl InvalidRequestGuard {
    pub fn new(clock: Clock) -> Self {
        Self {
            clock,
            state: Arc::new(Mutex::new(State::default())),
            checkpoint_requested: Arc::new(Notify::new()),
            run_id: Uuid::now_v7().to_string(),
        }
    }

    pub fn standalone(clock: Clock) -> Self {
        Self {
            clock,
            state: Arc::new(Mutex::new(State {
                is_loaded: true,
                is_standalone: true,
                ..State::default()
            })),
            checkpoint_requested: Arc::new(Notify::new()),
            run_id: Uuid::now_v7().to_string(),
        }
    }

    pub async fn load(&self, store: &impl GuardStore) -> Result<(), GuardStoreError> {
        let snapshot = self
            .clock
            .timeout(CHECKPOINT_TIMEOUT, store.load_discord_guard(None))
            .await
            .map_err(GuardStoreError::new)??;
        let mut state = self
            .state
            .lock()
            .expect("Discord guard lock is not poisoned");
        if state.is_loaded {
            return Ok(());
        }
        state.is_loaded = true;
        state.history = snapshot.buckets;
        state.blocked_until = snapshot.blocked_until;
        state.saved_blocked_until = snapshot.blocked_until;
        state.prune(self.clock.utc());
        Ok(())
    }

    pub async fn refresh(&self, store: &impl GuardStore) -> Result<(), GuardStoreError> {
        let snapshot = self
            .clock
            .timeout(
                CHECKPOINT_TIMEOUT,
                store.load_discord_guard(Some(&self.run_id)),
            )
            .await
            .map_err(GuardStoreError::new)??;
        let mut state = self
            .state
            .lock()
            .expect("Discord guard lock is not poisoned");
        if !state.is_loaded {
            return Ok(());
        }
        state.history = snapshot.buckets;
        if state.block_dirty_since.is_some() {
            state.blocked_until = state.blocked_until.max(snapshot.blocked_until);
        } else {
            state.blocked_until = snapshot.blocked_until;
        }
        state.saved_blocked_until = snapshot.blocked_until;
        state.prune(self.clock.utc());
        let total_invalid = state.total_invalid_count();
        let is_paused =
            state.blocked_until.is_some() || total_invalid >= INVALID_REQUEST_THRESHOLD as u64;
        crate::metrics::record_discord_guard(total_invalid, is_paused);
        Ok(())
    }

    pub fn decision(&self) -> SendDecision {
        let mut state = self
            .state
            .lock()
            .expect("Discord guard lock is not poisoned");
        state.prune(self.clock.utc());
        if !state.is_loaded {
            return SendDecision::Paused;
        }
        if !state.is_standalone {
            let now = self.clock.now();
            let has_stale_changes = state
                .current
                .values()
                .filter(|bucket| bucket.invalid_count > bucket.saved_count)
                .any(|bucket| now - bucket.dirty_since >= MAX_UNSAVED_AGE)
                || state
                    .block_dirty_since
                    .is_some_and(|since| now - since >= MAX_UNSAVED_AGE);
            if has_stale_changes {
                crate::metrics::record_discord_guard(state.total_invalid_count(), true);
                return SendDecision::Paused;
            }
        }
        let mut buckets = BTreeMap::<DateTime<Utc>, i64>::new();
        for bucket in &state.history {
            *buckets.entry(bucket.minute_started_at).or_default() += bucket.invalid_count;
        }
        for (started_at, bucket) in &state.current {
            *buckets.entry(*started_at).or_default() += bucket.invalid_count;
        }
        let mut count: i64 = buckets.values().sum();
        let total_invalid = count.max(0) as u64;
        let mut blocked_until = state.blocked_until;
        for (started_at, bucket_count) in buckets {
            if count < INVALID_REQUEST_THRESHOLD {
                break;
            }
            count -= bucket_count;
            blocked_until = blocked_until.max(Some(started_at + BUCKET_LIFETIME));
        }
        let decision = match blocked_until {
            Some(deadline) => SendDecision::WaitUntil(self.clock.instant_at(deadline)),
            None => SendDecision::Allowed,
        };
        crate::metrics::record_discord_guard(total_invalid, decision != SendDecision::Allowed);
        decision
    }

    pub fn record_response(&self, status: StatusCode, headers: &HeaderMap) {
        let is_shared_limit = status == StatusCode::TOO_MANY_REQUESTS
            && headers
                .get("x-ratelimit-scope")
                .is_some_and(|scope| scope == "shared");
        if is_shared_limit
            || !matches!(
                status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
            )
        {
            return;
        }
        let mut state = self
            .state
            .lock()
            .expect("Discord guard lock is not poisoned");
        let now = self.clock.utc();
        state.prune(now);
        if !state.is_loaded {
            return;
        }
        let before = state.total_invalid_count();
        let minute_started_at = now.with_second(0).unwrap().with_nanosecond(0).unwrap();
        let bucket = state
            .current
            .entry(minute_started_at)
            .or_insert(CurrentBucket {
                invalid_count: 0,
                saved_count: 0,
                dirty_since: self.clock.now(),
            });
        if bucket.invalid_count == bucket.saved_count {
            bucket.dirty_since = self.clock.now();
        }
        bucket.invalid_count += 1;
        let after = before + 1;
        let threshold = INVALID_REQUEST_THRESHOLD as u64;
        if before < threshold && after >= threshold {
            crate::metrics::record_discord_block("invalid_budget");
            self.checkpoint_requested.notify_one();
        }
        let is_paused = state.blocked_until.is_some() || after >= threshold;
        crate::metrics::record_discord_guard(after, is_paused);
    }

    pub fn record_ip_block(&self, retry_after: Option<Duration>) -> SendDecision {
        let mut state = self
            .state
            .lock()
            .expect("Discord guard lock is not poisoned");
        if !state.is_loaded {
            return SendDecision::Paused;
        }
        let delay = retry_after
            .filter(|delay| !delay.is_zero())
            .unwrap_or(UNKNOWN_BLOCK_DURATION);
        let now_utc = self.clock.utc();
        let now = self.clock.now();
        let blocked_until =
            now_utc + chrono::Duration::from_std(delay).expect("Discord retry delay fits a date");
        if state
            .blocked_until
            .is_none_or(|current| blocked_until > current)
        {
            state.blocked_until = Some(blocked_until);
            state.block_dirty_since.get_or_insert(now);
            self.checkpoint_requested.notify_one();
        }
        let effective = state.blocked_until.unwrap_or(blocked_until);
        crate::metrics::record_discord_guard(state.total_invalid_count(), true);
        let remaining = (effective - now_utc)
            .to_std()
            .unwrap_or(delay)
            .max(Duration::from_millis(1));
        SendDecision::WaitUntil(now + remaining)
    }

    pub async fn flush(&self, store: &impl GuardStore) -> Result<(), GuardStoreError> {
        let (checkpoint_started_at, checkpoint) = {
            let mut state = self
                .state
                .lock()
                .expect("Discord guard lock is not poisoned");
            state.prune(self.clock.utc());
            (
                self.clock.now(),
                GuardCheckpoint {
                    run_id: self.run_id.clone(),
                    buckets: state
                        .current
                        .iter()
                        .filter(|(_, bucket)| bucket.invalid_count > bucket.saved_count)
                        .map(|(started_at, bucket)| InvalidRequestBucket {
                            minute_started_at: *started_at,
                            invalid_count: bucket.invalid_count,
                        })
                        .collect(),
                    blocked_until: state.blocked_until.filter(|deadline| {
                        state
                            .saved_blocked_until
                            .is_none_or(|saved| *deadline > saved)
                    }),
                },
            )
        };
        if checkpoint.buckets.is_empty() && checkpoint.blocked_until.is_none() {
            return Ok(());
        }
        self.clock
            .timeout(CHECKPOINT_TIMEOUT, store.save_discord_guard(&checkpoint))
            .await
            .map_err(GuardStoreError::new)??;
        let mut state = self
            .state
            .lock()
            .expect("Discord guard lock is not poisoned");
        for saved in checkpoint.buckets {
            if let Some(bucket) = state.current.get_mut(&saved.minute_started_at) {
                bucket.saved_count = bucket.saved_count.max(saved.invalid_count);
                if bucket.invalid_count > bucket.saved_count {
                    bucket.dirty_since = bucket.dirty_since.max(checkpoint_started_at);
                }
            }
        }
        state.saved_blocked_until = state.saved_blocked_until.max(checkpoint.blocked_until);
        if state.saved_blocked_until >= state.blocked_until {
            state.block_dirty_since = None;
        } else if checkpoint.blocked_until.is_some()
            && let Some(since) = &mut state.block_dirty_since
        {
            *since = (*since).max(checkpoint_started_at);
        }
        Ok(())
    }

    pub async fn persist_until(
        &self,
        store: &impl GuardStore,
        shutdown: CancellationToken,
    ) -> Result<(), GuardStoreError> {
        let mut interval = self.clock.interval(CHECKPOINT_INTERVAL);
        let mut ticks = 0_u32;
        loop {
            let is_tick = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return self.flush(store).await,
                _ = self.checkpoint_requested.notified() => false,
                _ = interval.tick() => true,
            };
            let span = tracing::debug_span!("discord::guard_checkpoint");
            let step = async {
                if let Err(error) = self.flush(store).await {
                    tracing::error!(?error, "could not checkpoint Discord request protection");
                }
                if is_tick {
                    ticks = ticks.wrapping_add(1);
                    if ticks.is_multiple_of(PEER_REFRESH_TICKS)
                        && let Err(error) = self.refresh(store).await
                    {
                        tracing::error!(?error, "could not refresh Discord request protection");
                    }
                }
            };
            tracing::Instrument::instrument(step, span).await;
        }
    }
}
