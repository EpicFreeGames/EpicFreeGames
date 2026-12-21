use chrono::{DateTime, Utc};

use super::Data;
use crate::auth::{DashboardSessionStore, DashboardSessionStoreError};

const SESSION_LIFETIME_DAYS: i32 = 14;

#[derive(sqlx::FromRow)]
struct DashboardSessionRow {
    discord_user_id: String,
}

impl From<sqlx::Error> for DashboardSessionStoreError {
    fn from(source: sqlx::Error) -> Self {
        Self::new(source)
    }
}

#[async_trait::async_trait]
impl DashboardSessionStore for Data {
    #[tracing::instrument(name = "data::create_dashboard_session", level = "debug", skip_all)]
    async fn create_dashboard_session(
        &self,
        id: &str,
        token_hash: &[u8],
        discord_user_id: &str,
    ) -> Result<DateTime<Utc>, DashboardSessionStoreError> {
        Ok(sqlx::query_scalar(
            "INSERT INTO dashboard_sessions (id, token_hash, discord_user_id, expires_at, created_at)
             VALUES ($1, $2, $3, $5 + make_interval(hours => $4 * 24), $5)
             RETURNING expires_at",
        )
        .bind(id)
        .bind(token_hash)
        .bind(discord_user_id)
        .bind(SESSION_LIFETIME_DAYS)
        .bind(self.clock.utc())
        .fetch_one(&self.pool)
        .await?)
    }

    #[tracing::instrument(name = "data::dashboard_session_user", level = "debug", skip_all)]
    async fn dashboard_session_user(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<String>, DashboardSessionStoreError> {
        let row = sqlx::query_as::<_, DashboardSessionRow>(
            "SELECT discord_user_id
             FROM dashboard_sessions
             WHERE token_hash = $1 AND expires_at > $2",
        )
        .bind(token_hash)
        .bind(self.clock.utc())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|session| session.discord_user_id))
    }

    #[tracing::instrument(name = "data::delete_dashboard_session", level = "debug", skip_all)]
    async fn delete_dashboard_session(
        &self,
        token_hash: &[u8],
    ) -> Result<(), DashboardSessionStoreError> {
        sqlx::query("DELETE FROM dashboard_sessions WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    #[tracing::instrument(
        name = "data::delete_expired_dashboard_sessions",
        level = "info",
        skip_all
    )]
    async fn delete_expired_dashboard_sessions(&self) -> Result<u64, DashboardSessionStoreError> {
        Ok(
            sqlx::query("DELETE FROM dashboard_sessions WHERE expires_at <= $1")
                .bind(self.clock.utc())
                .execute(&self.pool)
                .await?
                .rows_affected(),
        )
    }
}
