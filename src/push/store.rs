use std::error::Error;

use thiserror::Error;

use super::PushSubscription;

pub struct AdminNotification {
    pub id: String,
    pub title: String,
    pub body: String,
    pub path: String,
    pub attempt_count: i32,
    pub delivered_endpoints: Vec<String>,
}

#[derive(Debug, Error)]
#[error("could not access push subscriptions")]
pub struct PushSubscriptionStoreError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl PushSubscriptionStoreError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

#[async_trait::async_trait]
pub(crate) trait PushSubscriptionStore: Send + Sync {
    async fn save_push_subscription(
        &self,
        subscription: &PushSubscription,
    ) -> Result<(), PushSubscriptionStoreError>;

    async fn push_subscriptions(&self)
    -> Result<Vec<PushSubscription>, PushSubscriptionStoreError>;

    async fn delete_push_subscription(
        &self,
        endpoint: &str,
    ) -> Result<(), PushSubscriptionStoreError>;

    async fn finish_push_sends(
        &self,
        succeeded: &[String],
        expired: &[String],
    ) -> Result<(), PushSubscriptionStoreError>;
}

#[derive(Debug, Error)]
#[error("could not access admin notifications")]
pub struct AdminNotificationStoreError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl AdminNotificationStoreError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

#[async_trait::async_trait]
pub(crate) trait AdminNotificationStore: Send + Sync {
    async fn queue_test_notification(
        &self,
        id: &str,
        title: &str,
        body: &str,
        path: &str,
    ) -> Result<(), AdminNotificationStoreError>;

    async fn claim_admin_notification(
        &self,
        owner: &str,
    ) -> Result<Option<AdminNotification>, AdminNotificationStoreError>;

    async fn complete_admin_notification(
        &self,
        id: &str,
        owner: &str,
        last_error: Option<&str>,
    ) -> Result<bool, AdminNotificationStoreError>;

    async fn fail_admin_notification(
        &self,
        id: &str,
        owner: &str,
        error: &str,
    ) -> Result<bool, AdminNotificationStoreError>;

    async fn retry_admin_notification(
        &self,
        id: &str,
        owner: &str,
        delay_seconds: i64,
        error: &str,
        delivered_endpoints: &[String],
    ) -> Result<bool, AdminNotificationStoreError>;
}
