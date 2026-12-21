#[cfg(test)]
use super::AdminNotificationState;
use super::Data;
use crate::push::{AdminNotification, AdminNotificationStore, AdminNotificationStoreError};

#[derive(sqlx::FromRow)]
struct AdminNotificationRow {
    id: String,
    title: String,
    body: String,
    path: String,
    attempt_count: i32,
    delivered_endpoints: Vec<String>,
}

impl From<AdminNotificationRow> for AdminNotification {
    fn from(row: AdminNotificationRow) -> Self {
        Self {
            id: row.id,
            title: row.title,
            body: row.body,
            path: row.path,
            attempt_count: row.attempt_count,
            delivered_endpoints: row.delivered_endpoints,
        }
    }
}

impl From<sqlx::Error> for AdminNotificationStoreError {
    fn from(source: sqlx::Error) -> Self {
        Self::new(source)
    }
}

#[async_trait::async_trait]
impl AdminNotificationStore for Data {
    #[tracing::instrument(name = "data::queue_test_notification", level = "debug", skip_all)]
    async fn queue_test_notification(
        &self,
        id: &str,
        title: &str,
        body: &str,
        path: &str,
    ) -> Result<(), AdminNotificationStoreError> {
        sqlx::query(
            "INSERT INTO admin_notifications (id, kind, title, body, path, next_attempt_at, created_at)
             VALUES ($1, 'test', $2, $3, $4, $5, $5)",
        )
        .bind(id)
        .bind(title)
        .bind(body)
        .bind(path)
        .bind(self.clock.utc())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[tracing::instrument(name = "data::claim_admin_notification", level = "debug", skip_all)]
    async fn claim_admin_notification(
        &self,
        owner: &str,
    ) -> Result<Option<AdminNotification>, AdminNotificationStoreError> {
        let row = sqlx::query_as::<_, AdminNotificationRow>(
            "WITH candidate AS (
                 SELECT id
                 FROM admin_notifications
                 WHERE sent_at IS NULL
                   AND failed_at IS NULL
                   AND cancelled_at IS NULL
                   AND next_attempt_at <= $2
                   AND (lease_expires_at IS NULL OR lease_expires_at <= $2)
                 ORDER BY next_attempt_at, created_at
                 FOR UPDATE SKIP LOCKED
                 LIMIT 1
             )
             UPDATE admin_notifications AS notification
             SET lease_owner = $1,
                 lease_expires_at = $2 + interval '5 minutes',
                 attempt_count = attempt_count + 1
             FROM candidate
             WHERE notification.id = candidate.id
             RETURNING notification.id, notification.title, notification.body,
                       notification.path, notification.attempt_count,
                       notification.delivered_endpoints",
        )
        .bind(owner)
        .bind(self.clock.utc())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(AdminNotification::from))
    }

    #[tracing::instrument(name = "data::complete_admin_notification", level = "debug", skip_all)]
    async fn complete_admin_notification(
        &self,
        id: &str,
        owner: &str,
        last_error: Option<&str>,
    ) -> Result<bool, AdminNotificationStoreError> {
        Ok(sqlx::query(
            "UPDATE admin_notifications
             SET sent_at = $4,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 last_error = $3
             WHERE id = $1 AND lease_owner = $2
               AND sent_at IS NULL AND failed_at IS NULL AND cancelled_at IS NULL",
        )
        .bind(id)
        .bind(owner)
        .bind(last_error)
        .bind(self.clock.utc())
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    #[tracing::instrument(name = "data::fail_admin_notification", level = "debug", skip_all)]
    async fn fail_admin_notification(
        &self,
        id: &str,
        owner: &str,
        error: &str,
    ) -> Result<bool, AdminNotificationStoreError> {
        Ok(sqlx::query(
            "UPDATE admin_notifications
             SET failed_at = $4,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 last_error = $3
             WHERE id = $1 AND lease_owner = $2
               AND sent_at IS NULL AND failed_at IS NULL AND cancelled_at IS NULL",
        )
        .bind(id)
        .bind(owner)
        .bind(error)
        .bind(self.clock.utc())
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    #[tracing::instrument(name = "data::retry_admin_notification", level = "debug", skip_all)]
    async fn retry_admin_notification(
        &self,
        id: &str,
        owner: &str,
        delay_seconds: i64,
        error: &str,
        delivered_endpoints: &[String],
    ) -> Result<bool, AdminNotificationStoreError> {
        Ok(sqlx::query(
            "UPDATE admin_notifications
             SET next_attempt_at = $5 + $3 * interval '1 second',
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 last_error = $4,
                 delivered_endpoints = delivered_endpoints || $6
             WHERE id = $1 AND lease_owner = $2
               AND sent_at IS NULL AND failed_at IS NULL AND cancelled_at IS NULL",
        )
        .bind(id)
        .bind(owner)
        .bind(delay_seconds)
        .bind(error)
        .bind(self.clock.utc())
        .bind(delivered_endpoints)
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }
}

#[cfg(test)]
impl Data {
    pub async fn admin_notification(
        &self,
        id: &str,
    ) -> Result<Option<AdminNotificationState>, AdminNotificationStoreError> {
        Ok(sqlx::query_as(
            "SELECT attempt_count, sent_at, failed_at, last_error
             FROM admin_notifications
             WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?)
    }
}
