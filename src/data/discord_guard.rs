use chrono::{DateTime, Utc};
use sqlx::{Postgres, QueryBuilder};

use super::Data;
use crate::discord::guard::{
    GuardCheckpoint, GuardSnapshot, GuardStore, GuardStoreError, InvalidRequestBucket,
};

impl From<sqlx::Error> for GuardStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::new(error)
    }
}

impl GuardStore for Data {
    #[tracing::instrument(name = "data::load_discord_guard", level = "debug", skip_all)]
    async fn load_discord_guard(
        &self,
        exclude_run_id: Option<&str>,
    ) -> Result<GuardSnapshot, GuardStoreError> {
        let now = self.clock.utc();
        let mut transaction = self.pool.begin().await?;
        let rows: Vec<(DateTime<Utc>, i64)> = sqlx::query_as(
            "SELECT minute_started_at, sum(invalid_count)::bigint
             FROM discord_invalid_request_counts
             WHERE minute_started_at > $1 - interval '11 minutes'
               AND ($2::text IS NULL OR run_id <> $2)
             GROUP BY minute_started_at
             ORDER BY minute_started_at",
        )
        .bind(now)
        .bind(exclude_run_id)
        .fetch_all(&mut *transaction)
        .await?;
        let blocked_until = sqlx::query_scalar(
            "SELECT blocked_until FROM discord_ip_cooldown
             WHERE id = true AND blocked_until > $1",
        )
        .bind(now)
        .fetch_optional(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(GuardSnapshot {
            buckets: rows
                .into_iter()
                .map(|(minute_started_at, invalid_count)| InvalidRequestBucket {
                    minute_started_at,
                    invalid_count,
                })
                .collect(),
            blocked_until,
        })
    }

    #[tracing::instrument(name = "data::save_discord_guard", level = "debug", skip_all)]
    async fn save_discord_guard(
        &self,
        checkpoint: &GuardCheckpoint,
    ) -> Result<(), GuardStoreError> {
        let mut transaction = self.pool.begin().await?;
        if !checkpoint.buckets.is_empty() {
            let mut query = QueryBuilder::<Postgres>::new(
                "INSERT INTO discord_invalid_request_counts (run_id, minute_started_at, invalid_count) ",
            );
            query.push_values(&checkpoint.buckets, |mut row, bucket| {
                row.push_bind(&checkpoint.run_id)
                    .push_bind(bucket.minute_started_at)
                    .push_bind(bucket.invalid_count);
            });
            query.push(
                " ON CONFLICT (run_id, minute_started_at) DO UPDATE
                  SET invalid_count = GREATEST(discord_invalid_request_counts.invalid_count, excluded.invalid_count)",
            );
            query.build().execute(&mut *transaction).await?;
        }
        if let Some(blocked_until) = checkpoint.blocked_until {
            sqlx::query(
                "INSERT INTO discord_ip_cooldown (id, blocked_until) VALUES (true, $1)
                 ON CONFLICT (id) DO UPDATE
                 SET blocked_until = GREATEST(discord_ip_cooldown.blocked_until, excluded.blocked_until)",
            ).bind(blocked_until).execute(&mut *transaction).await?;
        }
        sqlx::query(
            "DELETE FROM discord_invalid_request_counts
             WHERE minute_started_at <= $1 - interval '11 minutes'",
        )
        .bind(self.clock.utc())
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }
}
