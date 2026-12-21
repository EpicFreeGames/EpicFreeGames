use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::sync::Notify;

use crate::{
    data::Data,
    legacy_sender::{
        LegacyDeliveryError, LegacyDeliveryStore, LegacySenderLock, MessageBatch,
        MessageClaimResult,
    },
    webhook_sender::{
        WebhookBatch, WebhookClaimResult, WebhookDeliveryError, WebhookDeliveryStore,
    },
};

#[derive(Clone)]
pub struct TestStore {
    pub data: Data,
    pub lease_duration: Duration,
    pub delivery_timeout: Duration,
    pub failed_writes: Arc<AtomicUsize>,
    pub failed_lock_acquires: Arc<AtomicUsize>,
    pub write_delay: Duration,
    pub write_reply_delay: Duration,
    pub claim_delay: Duration,
    pub is_claiming: Arc<AtomicBool>,
    pub progress: Arc<Notify>,
    pub is_idle: Arc<AtomicBool>,
    pub saved_count: Arc<AtomicUsize>,
    pub claim_calls: Arc<AtomicUsize>,
    pub write_calls: Arc<AtomicUsize>,
    pub lock_acquires: Arc<AtomicUsize>,
    pub is_write_reply_lost: Arc<AtomicBool>,
    pub lock_lost: Arc<Notify>,
}

pub struct TestLock {
    lock: <Data as LegacyDeliveryStore>::SenderLock,
    lost: Arc<Notify>,
}

impl LegacySenderLock for TestLock {
    async fn hold(self) -> Result<(), LegacyDeliveryError> {
        tokio::select! {
            result = self.lock.hold() => result,
            () = self.lost.notified() => Err(LegacyDeliveryError::new(LockLost)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("test storage write failed")]
struct WriteFailed;

#[derive(Debug, thiserror::Error)]
#[error("test lock connection lost")]
struct LockLost;

#[derive(Debug, thiserror::Error)]
#[error("test lock acquire failed")]
struct LockAcquireFailed;

impl TestStore {
    pub async fn wait_for_saved(&self, count: usize) {
        self.wait_until(|| self.saved_count.load(Ordering::SeqCst) >= count)
            .await;
    }

    pub async fn wait_for_writes(&self, count: usize) {
        self.wait_until(|| self.write_calls.load(Ordering::SeqCst) >= count)
            .await;
    }

    pub async fn wait_for_lock_acquires(&self, count: usize) {
        self.wait_until(|| self.lock_acquires.load(Ordering::SeqCst) >= count)
            .await;
    }

    pub async fn idle(&self) {
        self.wait_until(|| self.is_idle.load(Ordering::SeqCst))
            .await;
    }

    pub async fn advance(&self, duration: Duration) {
        self.idle().await;
        self.is_idle.store(false, Ordering::SeqCst);
        self.data.clock().advance(duration);
    }

    async fn wait_until(&self, is_done: impl Fn() -> bool) {
        loop {
            let progress = self.progress.notified();
            tokio::pin!(progress);
            progress.as_mut().enable();
            if is_done() {
                return;
            }
            progress.await;
        }
    }

    fn claimed(&self, is_empty: bool) {
        self.is_idle.store(is_empty, Ordering::SeqCst);
        self.progress.notify_waiters();
    }

    fn writing(&self) {
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        self.is_idle.store(false, Ordering::SeqCst);
        self.progress.notify_waiters();
    }

    async fn webhook_write_reply(&self, count: u64) -> Result<u64, WebhookDeliveryError> {
        self.data.clock().sleep(self.write_reply_delay).await;
        self.saved_count.fetch_add(count as usize, Ordering::SeqCst);
        self.progress.notify_waiters();
        if self.is_write_reply_lost.swap(false, Ordering::SeqCst) {
            return Err(WebhookDeliveryError::new(WriteFailed));
        }
        Ok(count)
    }

    fn should_fail_write(&self) -> bool {
        self.failed_writes
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
    }

    fn should_fail_lock_acquire(&self) -> bool {
        self.failed_lock_acquires
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
    }
}

impl WebhookDeliveryStore for TestStore {
    async fn claim_webhook_targets(
        &self,
        owner: &str,
        limit: i64,
        _lease: Duration,
        _timeout: Duration,
        only_expired: bool,
    ) -> Result<Option<WebhookBatch>, WebhookDeliveryError> {
        self.claim_calls.fetch_add(1, Ordering::SeqCst);
        if !self.is_claiming.load(Ordering::SeqCst) {
            self.claimed(true);
            return Ok(None);
        }
        let batch = self
            .data
            .claim_webhook_targets(
                owner,
                limit,
                self.lease_duration,
                self.delivery_timeout,
                only_expired,
            )
            .await?;
        self.data.clock().sleep(self.claim_delay).await;
        self.claimed(batch.is_none());
        Ok(batch)
    }

    async fn release_webhook_targets(&self, owner: &str) -> Result<(), WebhookDeliveryError> {
        self.data.release_webhook_targets(owner).await
    }

    async fn finish_webhook_claims(
        &self,
        results: &[WebhookClaimResult],
    ) -> Result<u64, WebhookDeliveryError> {
        self.writing();
        self.data.clock().sleep(self.write_delay).await;
        if self.should_fail_write() {
            return Err(WebhookDeliveryError::new(WriteFailed));
        }
        let count = self.data.finish_webhook_claims(results).await?;
        self.webhook_write_reply(count).await
    }
}

impl LegacyDeliveryStore for TestStore {
    type SenderLock = TestLock;

    async fn acquire_legacy_sender_lock(&self) -> Result<Self::SenderLock, LegacyDeliveryError> {
        if self.should_fail_lock_acquire() {
            return Err(LegacyDeliveryError::new(LockAcquireFailed));
        }
        let lock = self.data.acquire_legacy_sender_lock().await?;
        self.lock_acquires.fetch_add(1, Ordering::SeqCst);
        self.progress.notify_waiters();
        Ok(TestLock {
            lock,
            lost: Arc::clone(&self.lock_lost),
        })
    }

    async fn claim_message_targets(
        &self,
        owner: &str,
        limit: i64,
        _lease: Duration,
        _timeout: Duration,
        only_expired: bool,
    ) -> Result<Option<MessageBatch>, LegacyDeliveryError> {
        self.claim_calls.fetch_add(1, Ordering::SeqCst);
        if !self.is_claiming.load(Ordering::SeqCst) {
            self.claimed(true);
            return Ok(None);
        }
        let batch = self
            .data
            .claim_message_targets(
                owner,
                limit,
                self.lease_duration,
                self.delivery_timeout,
                only_expired,
            )
            .await?;
        self.data.clock().sleep(self.claim_delay).await;
        self.claimed(batch.is_none());
        Ok(batch)
    }

    async fn release_message_targets(&self, owner: &str) -> Result<(), LegacyDeliveryError> {
        self.data.release_message_targets(owner).await
    }

    async fn finish_message_claims(
        &self,
        results: &[MessageClaimResult],
    ) -> Result<u64, LegacyDeliveryError> {
        self.writing();
        self.data.clock().sleep(self.write_delay).await;
        if self.should_fail_write() {
            return Err(LegacyDeliveryError::new(WriteFailed));
        }
        let count = self.data.finish_message_claims(results).await?;
        self.data.clock().sleep(self.write_reply_delay).await;
        self.saved_count.fetch_add(count as usize, Ordering::SeqCst);
        self.progress.notify_waiters();
        if self.is_write_reply_lost.swap(false, Ordering::SeqCst) {
            return Err(LegacyDeliveryError::new(WriteFailed));
        }
        Ok(count)
    }
}
