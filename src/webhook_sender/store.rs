use std::{error::Error, future::Future, time::Duration};

use thiserror::Error;
use tokio::time::Instant;

use crate::delivery::{DeliveryGame, DeliveryStatus};

#[derive(Clone)]
pub struct WebhookTarget {
    pub broadcast_id: String,
    pub guild_id: String,
    pub webhook_id: String,
    pub webhook_token: String,
    pub thread_id: Option<String>,
    pub role_id: Option<String>,
    pub language_code: String,
    pub currency_code: String,
    pub attempt_count: i32,
    pub next_message_index: i32,
    pub last_error: Option<String>,
    pub deadline: Instant,
}

pub struct WebhookBatch {
    pub lease_owner: String,
    pub lease_deadline: Instant,
    pub targets: Vec<WebhookTarget>,
    pub games: Vec<DeliveryGame>,
}

pub struct WebhookTargetResult {
    pub attempt_id: String,
    pub broadcast_id: String,
    pub guild_id: String,
    pub webhook_id: String,
    pub webhook_token: String,
    pub status: DeliveryStatus,
    pub next_message_index: i32,
    pub status_code: Option<i32>,
    pub detail: String,
    pub retry_after: Duration,
}

pub struct WebhookClaimResult {
    pub lease_owner: String,
    pub result: WebhookTargetResult,
}

#[derive(Debug, Error)]
#[error("could not update webhook deliveries")]
pub struct WebhookDeliveryError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl WebhookDeliveryError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

pub(crate) trait WebhookDeliveryStore: Send + Sync {
    fn claim_webhook_targets(
        &self,
        lease_owner: &str,
        limit: i64,
        lease_duration: Duration,
        delivery_timeout: Duration,
        only_expired: bool,
    ) -> impl Future<Output = Result<Option<WebhookBatch>, WebhookDeliveryError>> + Send;

    fn release_webhook_targets(
        &self,
        lease_owner: &str,
    ) -> impl Future<Output = Result<(), WebhookDeliveryError>> + Send;

    fn finish_webhook_claims(
        &self,
        results: &[WebhookClaimResult],
    ) -> impl Future<Output = Result<u64, WebhookDeliveryError>> + Send;
}
