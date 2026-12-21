use std::{error::Error, time::Duration};

use chrono::{DateTime, Utc};
use thiserror::Error;

use super::oauth::{hash_token, random_token};

pub struct NewSession {
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

pub async fn create_session(
    store: &(impl DashboardSessionStore + ?Sized),
    discord_user_id: &str,
) -> Result<NewSession, DashboardSessionStoreError> {
    let token = random_token();
    let expires_at = store
        .create_dashboard_session(
            &uuid::Uuid::now_v7().to_string(),
            &hash_token(&token),
            discord_user_id,
        )
        .await?;
    Ok(NewSession { token, expires_at })
}

pub async fn session_user(
    store: &(impl DashboardSessionStore + ?Sized),
    token: &str,
) -> Result<Option<String>, DashboardSessionStoreError> {
    store.dashboard_session_user(&hash_token(token)).await
}

pub async fn delete_session(
    store: &(impl DashboardSessionStore + ?Sized),
    token: &str,
) -> Result<(), DashboardSessionStoreError> {
    store.delete_dashboard_session(&hash_token(token)).await
}

pub async fn run_session_cleanup(
    store: impl DashboardSessionStore,
    shutdown: tokio_util::sync::CancellationToken,
) {
    while !shutdown.is_cancelled() {
        let span = tracing::debug_span!("auth::session_cleanup");
        let cleanup = async {
            let result = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                result = tokio::time::timeout(
                    Duration::from_secs(30),
                    store.delete_expired_dashboard_sessions(),
                ) => result,
            };
            match result {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => tracing::error!(?error, "dashboard session cleanup failed"),
                Err(_) => tracing::error!("dashboard session cleanup timed out"),
            }
        };
        tracing::Instrument::instrument(cleanup, span).await;
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(24 * 60 * 60)) => {}
        }
    }
}

#[derive(Debug, Error)]
#[error("could not access dashboard sessions")]
pub struct DashboardSessionStoreError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl DashboardSessionStoreError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

#[async_trait::async_trait]
pub(crate) trait DashboardSessionStore: Send + Sync {
    async fn create_dashboard_session(
        &self,
        id: &str,
        token_hash: &[u8],
        discord_user_id: &str,
    ) -> Result<DateTime<Utc>, DashboardSessionStoreError>;

    async fn dashboard_session_user(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<String>, DashboardSessionStoreError>;

    async fn delete_dashboard_session(
        &self,
        token_hash: &[u8],
    ) -> Result<(), DashboardSessionStoreError>;

    async fn delete_expired_dashboard_sessions(&self) -> Result<u64, DashboardSessionStoreError>;
}
