use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use chrono::{DateTime, Utc};
use tokio::sync::Notify;

use crate::discord::guard::{
    GuardCheckpoint, GuardSnapshot, GuardStore, GuardStoreError, InvalidRequestBucket,
};

pub struct MemoryStore {
    counts: Mutex<BTreeMap<(String, DateTime<Utc>), i64>>,
    blocked_until: Mutex<Option<DateTime<Utc>>>,
    pub is_failing: AtomicBool,
    pub is_blocking_saves: AtomicBool,
    pub save_started: Notify,
    pub save_release: Notify,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self {
            counts: Mutex::new(BTreeMap::new()),
            blocked_until: Mutex::new(None),
            is_failing: AtomicBool::new(false),
            is_blocking_saves: AtomicBool::new(false),
            save_started: Notify::new(),
            save_release: Notify::new(),
        }
    }
}

impl GuardStore for MemoryStore {
    async fn load_discord_guard(
        &self,
        exclude_run_id: Option<&str>,
    ) -> Result<GuardSnapshot, GuardStoreError> {
        if self.is_failing.load(Ordering::SeqCst) {
            return Err(GuardStoreError::new(std::io::Error::other(
                "test store unavailable",
            )));
        }
        Ok(GuardSnapshot {
            buckets: self
                .counts
                .lock()
                .unwrap()
                .iter()
                .filter(|((run_id, _), _)| {
                    exclude_run_id.is_none_or(|excluded| run_id.as_str() != excluded)
                })
                .map(
                    |((_, minute_started_at), invalid_count)| InvalidRequestBucket {
                        minute_started_at: *minute_started_at,
                        invalid_count: *invalid_count,
                    },
                )
                .collect(),
            blocked_until: *self.blocked_until.lock().unwrap(),
        })
    }

    async fn save_discord_guard(
        &self,
        checkpoint: &GuardCheckpoint,
    ) -> Result<(), GuardStoreError> {
        if self.is_failing.load(Ordering::SeqCst) {
            return Err(GuardStoreError::new(std::io::Error::other(
                "test store unavailable",
            )));
        }
        if self.is_blocking_saves.load(Ordering::SeqCst) {
            self.save_started.notify_one();
            self.save_release.notified().await;
        }
        let mut counts = self.counts.lock().unwrap();
        for bucket in &checkpoint.buckets {
            let count = counts
                .entry((checkpoint.run_id.clone(), bucket.minute_started_at))
                .or_default();
            *count = (*count).max(bucket.invalid_count);
        }
        let mut blocked_until = self.blocked_until.lock().unwrap();
        *blocked_until = (*blocked_until).max(checkpoint.blocked_until);
        Ok(())
    }
}
