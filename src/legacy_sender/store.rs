use std::{error::Error, future::Future, time::Duration};

use thiserror::Error;
use tokio::time::Instant;

use crate::delivery::{DeliveryGame, DeliveryStatus};

#[derive(Clone)]
pub struct MessageTarget {
    pub broadcast_id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub thread_id: Option<String>,
    pub role_id: Option<String>,
    pub language_code: String,
    pub currency_code: String,
    pub attempt_count: i32,
    pub next_message_index: i32,
    pub last_error: Option<String>,
    pub deadline: Instant,
}

pub struct MessageBatch {
    pub lease_owner: String,
    pub lease_deadline: Instant,
    pub targets: Vec<MessageTarget>,
    pub games: Vec<DeliveryGame>,
}

pub struct MessageTargetResult {
    pub attempt_id: String,
    pub broadcast_id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub thread_id: Option<String>,
    pub status: DeliveryStatus,
    pub next_message_index: i32,
    pub status_code: Option<i32>,
    pub detail: String,
    pub retry_after: Duration,
}

pub struct MessageClaimResult {
    pub lease_owner: String,
    pub result: MessageTargetResult,
}

#[derive(Debug, Error)]
#[error("could not access legacy delivery data")]
pub struct LegacyDeliveryError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl LegacyDeliveryError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

pub(crate) trait LegacySenderLock: Send {
    fn hold(self) -> impl Future<Output = Result<(), LegacyDeliveryError>> + Send;
}

pub(crate) trait LegacyDeliveryStore: Send + Sync {
    type SenderLock: LegacySenderLock;

    fn acquire_legacy_sender_lock(
        &self,
    ) -> impl Future<Output = Result<Self::SenderLock, LegacyDeliveryError>> + Send;

    fn claim_message_targets(
        &self,
        lease_owner: &str,
        limit: i64,
        lease_duration: Duration,
        delivery_timeout: Duration,
        only_expired: bool,
    ) -> impl Future<Output = Result<Option<MessageBatch>, LegacyDeliveryError>> + Send;

    fn release_message_targets(
        &self,
        lease_owner: &str,
    ) -> impl Future<Output = Result<(), LegacyDeliveryError>> + Send;

    fn finish_message_claims(
        &self,
        results: &[MessageClaimResult],
    ) -> impl Future<Output = Result<u64, LegacyDeliveryError>> + Send;
}
