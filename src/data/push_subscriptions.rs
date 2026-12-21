use super::Data;
use crate::push::{PushSubscription, PushSubscriptionStore, PushSubscriptionStoreError};

#[derive(sqlx::FromRow)]
struct PushSubscriptionRow {
    discord_user_id: String,
    endpoint: String,
    p256dh: String,
    auth: String,
}

impl From<PushSubscriptionRow> for PushSubscription {
    fn from(row: PushSubscriptionRow) -> Self {
        Self {
            discord_user_id: row.discord_user_id,
            endpoint: row.endpoint,
            p256dh: row.p256dh,
            auth: row.auth,
        }
    }
}

impl From<sqlx::Error> for PushSubscriptionStoreError {
    fn from(source: sqlx::Error) -> Self {
        Self::new(source)
    }
}

#[async_trait::async_trait]
impl PushSubscriptionStore for Data {
    #[tracing::instrument(name = "data::save_push_subscription", level = "debug", skip_all)]
    async fn save_push_subscription(
        &self,
        subscription: &PushSubscription,
    ) -> Result<(), PushSubscriptionStoreError> {
        sqlx::query(
            "INSERT INTO push_subscriptions
                 (endpoint, discord_user_id, p256dh, auth, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $5)
             ON CONFLICT (endpoint) DO UPDATE
             SET discord_user_id = excluded.discord_user_id,
                 p256dh = excluded.p256dh,
                 auth = excluded.auth,
                 updated_at = $5",
        )
        .bind(&subscription.endpoint)
        .bind(&subscription.discord_user_id)
        .bind(&subscription.p256dh)
        .bind(&subscription.auth)
        .bind(self.clock.utc())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[tracing::instrument(name = "data::push_subscriptions", level = "debug", skip_all)]
    async fn push_subscriptions(
        &self,
    ) -> Result<Vec<PushSubscription>, PushSubscriptionStoreError> {
        let rows = sqlx::query_as::<_, PushSubscriptionRow>(
            "SELECT discord_user_id, endpoint, p256dh, auth
             FROM push_subscriptions
             ORDER BY endpoint",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(PushSubscription::from).collect())
    }

    #[tracing::instrument(name = "data::delete_push_subscription", level = "debug", skip_all)]
    async fn delete_push_subscription(
        &self,
        endpoint: &str,
    ) -> Result<(), PushSubscriptionStoreError> {
        sqlx::query("DELETE FROM push_subscriptions WHERE endpoint = $1")
            .bind(endpoint)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    #[tracing::instrument(name = "data::finish_push_sends", level = "debug", skip_all)]
    async fn finish_push_sends(
        &self,
        succeeded: &[String],
        expired: &[String],
    ) -> Result<(), PushSubscriptionStoreError> {
        if succeeded.is_empty() && expired.is_empty() {
            return Ok(());
        }
        let mut transaction = self.pool.begin().await?;
        if !succeeded.is_empty() {
            sqlx::query(
                "UPDATE push_subscriptions
                 SET last_success_at = $2, updated_at = $2
                 WHERE endpoint = ANY($1)",
            )
            .bind(succeeded)
            .bind(self.clock.utc())
            .execute(&mut *transaction)
            .await?;
        }
        if !expired.is_empty() {
            sqlx::query("DELETE FROM push_subscriptions WHERE endpoint = ANY($1)")
                .bind(expired)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        Ok(())
    }
}
