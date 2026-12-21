use std::time::Duration;

use sqlx::{Connection as _, PgConnection, Postgres, QueryBuilder};
use tokio::time::Instant;

use crate::{
    clock::Clock,
    delivery::{DeliveryStatus, STORE_TIMEOUT},
};

use super::{
    Data,
    deliveries::{DeliveryGameRow, delivery_games_from_rows},
};
use crate::legacy_sender::{
    LegacyDeliveryError, LegacyDeliveryStore, LegacySenderLock, MessageBatch, MessageClaimResult,
    MessageTarget,
};

const LEGACY_SENDER_LOCK: i64 = 7_482_662_141_708_123_142;
const LOCK_CHECK_INTERVAL: Duration = Duration::from_secs(10);

#[derive(sqlx::FromRow)]
struct MessageTargetRow {
    broadcast_id: String,
    guild_id: String,
    channel_id: String,
    thread_id: Option<String>,
    role_id: Option<String>,
    language_code: String,
    currency_code: String,
    attempt_count: i32,
    next_message_index: i32,
    last_error: Option<String>,
    seconds_remaining: f64,
    lease_seconds_remaining: f64,
}

impl MessageTargetRow {
    fn into_target(self, claimed_at: Instant) -> MessageTarget {
        let row = self;
        MessageTarget {
            broadcast_id: row.broadcast_id,
            guild_id: row.guild_id,
            channel_id: row.channel_id,
            thread_id: row.thread_id,
            role_id: row.role_id,
            language_code: row.language_code,
            currency_code: row.currency_code,
            attempt_count: row.attempt_count,
            next_message_index: row.next_message_index,
            last_error: row.last_error,
            deadline: claimed_at + Duration::from_secs_f64(row.seconds_remaining.max(0.0)),
        }
    }
}

impl From<sqlx::Error> for LegacyDeliveryError {
    fn from(source: sqlx::Error) -> Self {
        Self::new(source)
    }
}

pub struct PostgresLegacySenderLock {
    connection: PgConnection,
    clock: Clock,
}

impl LegacySenderLock for PostgresLegacySenderLock {
    async fn hold(mut self) -> Result<(), LegacyDeliveryError> {
        loop {
            self.clock.sleep(LOCK_CHECK_INTERVAL).await;
            self.clock
                .timeout(STORE_TIMEOUT, self.connection.ping())
                .await
                .map_err(LegacyDeliveryError::new)??;
        }
    }
}

impl LegacyDeliveryStore for Data {
    type SenderLock = PostgresLegacySenderLock;

    #[tracing::instrument(name = "data::acquire_legacy_sender_lock", level = "info", skip_all)]
    async fn acquire_legacy_sender_lock(&self) -> Result<Self::SenderLock, LegacyDeliveryError> {
        let mut connection = self.pool.acquire().await?.detach();
        tracing::info!("waiting for the legacy sender lock");
        loop {
            let acquired: bool = self
                .clock
                .timeout(
                    STORE_TIMEOUT,
                    sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
                        .bind(LEGACY_SENDER_LOCK)
                        .fetch_one(&mut connection),
                )
                .await
                .map_err(LegacyDeliveryError::new)??;
            if acquired {
                tracing::info!("legacy sender lock acquired");
                return Ok(PostgresLegacySenderLock {
                    connection,
                    clock: self.clock.clone(),
                });
            }
            self.clock.sleep(Duration::from_secs(1)).await;
        }
    }

    #[tracing::instrument(name = "data::claim_message_targets", level = "debug", skip_all)]
    async fn claim_message_targets(
        &self,
        lease_owner: &str,
        limit: i64,
        lease_duration: Duration,
        delivery_timeout: Duration,
        only_expired: bool,
    ) -> Result<Option<MessageBatch>, LegacyDeliveryError> {
        let claimed_at = self.clock.now();
        let now = self.clock.utc();
        let mut transaction = self.pool.begin().await?;
        let rows = sqlx::query_as::<_, MessageTargetRow>(
            "WITH active_broadcast AS (
                 SELECT id
                 FROM broadcasts
                 WHERE status IN ('queued', 'running')
                 ORDER BY created_at
                 LIMIT 1
             ), expired_pending AS (
                 SELECT targets.broadcast_id, targets.guild_id, 0 AS priority, targets.updated_at
                 FROM broadcast_targets AS targets
                 WHERE targets.broadcast_id = (SELECT id FROM active_broadcast)
                   AND targets.delivery_type = 'message'
                   AND targets.status = 'pending'
                   AND targets.delivery_deadline_at <= $6
                 ORDER BY targets.delivery_deadline_at, targets.guild_id
                 LIMIT $1
                 FOR UPDATE OF targets SKIP LOCKED
             ), expired_sending AS (
                 SELECT targets.broadcast_id, targets.guild_id, 1 AS priority, targets.updated_at
                 FROM broadcast_targets AS targets
                 WHERE targets.broadcast_id = (SELECT id FROM active_broadcast)
                   AND targets.delivery_type = 'message'
                   AND targets.status = 'sending'
                   AND targets.lease_expires_at <= $6
                   AND (NOT $5 OR targets.delivery_deadline_at <= $6)
                 ORDER BY targets.lease_expires_at, targets.guild_id
                 LIMIT $1
                 FOR UPDATE OF targets SKIP LOCKED
             ), retry_slot AS (
                 SELECT targets.broadcast_id, targets.guild_id, 2 AS priority, targets.updated_at
                 FROM broadcast_targets AS targets
                 WHERE NOT $5
                   AND targets.broadcast_id = (SELECT id FROM active_broadcast)
                   AND targets.delivery_type = 'message'
                   AND targets.status = 'pending'
                   AND targets.delivery_deadline_at IS NOT NULL
                   AND targets.delivery_deadline_at > $6
                   AND targets.next_attempt_at <= $6
                 ORDER BY targets.updated_at, targets.guild_id
                 LIMIT 1
                 FOR UPDATE OF targets SKIP LOCKED
             ), due_fresh AS (
                 SELECT targets.broadcast_id, targets.guild_id, 3 AS priority, targets.updated_at
                 FROM broadcast_targets AS targets
                 WHERE NOT $5
                   AND targets.broadcast_id = (SELECT id FROM active_broadcast)
                   AND targets.delivery_type = 'message'
                   AND targets.status = 'pending'
                   AND targets.delivery_deadline_at IS NULL
                   AND targets.next_attempt_at <= $6
                 ORDER BY targets.updated_at, targets.guild_id
                 LIMIT $1
                 FOR UPDATE OF targets SKIP LOCKED
             ), overflow_retries AS (
                 SELECT targets.broadcast_id, targets.guild_id, 4 AS priority, targets.updated_at
                 FROM broadcast_targets AS targets
                 WHERE NOT $5
                   AND (
                       (SELECT count(*) FROM expired_pending)
                       + (SELECT count(*) FROM expired_sending)
                       + (SELECT count(*) FROM retry_slot)
                       + (SELECT count(*) FROM due_fresh)
                   ) < $1
                   AND targets.broadcast_id = (SELECT id FROM active_broadcast)
                   AND targets.delivery_type = 'message'
                   AND targets.status = 'pending'
                   AND targets.delivery_deadline_at IS NOT NULL
                   AND targets.delivery_deadline_at > $6
                   AND targets.next_attempt_at <= $6
                   AND NOT EXISTS (
                       SELECT 1
                       FROM retry_slot
                       WHERE retry_slot.broadcast_id = targets.broadcast_id
                         AND retry_slot.guild_id = targets.guild_id
                   )
                 ORDER BY targets.updated_at, targets.guild_id
                 LIMIT $1
                 FOR UPDATE OF targets SKIP LOCKED
             ), claimed AS (
                 SELECT broadcast_id, guild_id
                 FROM (
                     SELECT broadcast_id, guild_id, priority, updated_at FROM expired_pending
                     UNION ALL
                     SELECT broadcast_id, guild_id, priority, updated_at FROM expired_sending
                     UNION ALL
                     SELECT broadcast_id, guild_id, priority, updated_at FROM retry_slot
                     UNION ALL
                     SELECT broadcast_id, guild_id, priority, updated_at FROM due_fresh
                     UNION ALL
                     SELECT broadcast_id, guild_id, priority, updated_at FROM overflow_retries
                 ) AS candidates
                 ORDER BY priority, updated_at, guild_id
                 LIMIT $1
             )
             UPDATE broadcast_targets AS targets
             SET status = 'sending',
                 lease_owner = $2,
                 delivery_deadline_at = COALESCE(
                     targets.delivery_deadline_at, $6 + $4 * interval '1 second'
                 ),
                 lease_expires_at = $6 + $3 * interval '1 second',
                 updated_at = $6
             FROM claimed
             WHERE targets.broadcast_id = claimed.broadcast_id
               AND targets.guild_id = claimed.guild_id
             RETURNING targets.broadcast_id, targets.guild_id, targets.channel_id,
                       targets.thread_id, targets.role_id, targets.language_code,
                       targets.currency_code, targets.attempt_count, targets.next_message_index,
                       targets.last_error,
                       EXTRACT(EPOCH FROM (targets.delivery_deadline_at - $6))::float8
                           AS seconds_remaining,
                       EXTRACT(EPOCH FROM (targets.lease_expires_at - $6))::float8
                           AS lease_seconds_remaining",
        )
        .bind(limit)
        .bind(lease_owner)
        .bind(lease_duration.as_secs_f64())
        .bind(delivery_timeout.as_secs_f64())
        .bind(only_expired)
        .bind(now)
        .fetch_all(&mut *transaction)
        .await?;
        let lease_deadline = claimed_at
            + Duration::from_secs_f64(
                rows.first()
                    .map_or(0.0, |row| row.lease_seconds_remaining.max(0.0)),
            );
        let targets = rows
            .into_iter()
            .map(|row| row.into_target(claimed_at))
            .collect::<Vec<_>>();
        if targets.is_empty() {
            transaction.commit().await?;
            return Ok(None);
        }

        let broadcast_id = &targets[0].broadcast_id;
        sqlx::query(
            "UPDATE broadcasts
             SET status = 'running', started_at = COALESCE(started_at, $2)
             WHERE id = $1 AND status = 'queued'",
        )
        .bind(broadcast_id)
        .bind(now)
        .execute(&mut *transaction)
        .await?;
        let rows = sqlx::query_as::<_, DeliveryGameRow>(
            "SELECT games.game_id AS id, games.display_name, games.image_url,
                    games.starts_at, games.ends_at, prices.currency_code, prices.amount_minor
             FROM broadcast_games AS games
             LEFT JOIN broadcast_game_prices AS prices
               ON prices.broadcast_id = games.broadcast_id
              AND prices.game_id = games.game_id
             WHERE games.broadcast_id = $1
             ORDER BY games.starts_at, games.game_id, prices.currency_code",
        )
        .bind(broadcast_id)
        .fetch_all(&mut *transaction)
        .await?;
        let games = delivery_games_from_rows(rows);
        transaction.commit().await?;

        Ok(Some(MessageBatch {
            lease_owner: lease_owner.to_owned(),
            lease_deadline,
            targets,
            games,
        }))
    }

    #[tracing::instrument(name = "data::release_message_targets", level = "debug", skip_all)]
    async fn release_message_targets(&self, lease_owner: &str) -> Result<(), LegacyDeliveryError> {
        sqlx::query(
            "UPDATE broadcast_targets
             SET status = 'pending', lease_owner = NULL, lease_expires_at = NULL, updated_at = $2
             WHERE delivery_type = 'message' AND status = 'sending' AND lease_owner = $1",
        )
        .bind(lease_owner)
        .bind(self.clock.utc())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[tracing::instrument(name = "data::finish_message_claims", level = "debug", skip_all)]
    async fn finish_message_claims(
        &self,
        results: &[MessageClaimResult],
    ) -> Result<u64, LegacyDeliveryError> {
        if results.is_empty() {
            return Ok(0);
        }

        let mut query = QueryBuilder::<Postgres>::new("WITH clock (now) AS (SELECT ");
        query.push_bind(self.clock.utc());
        query.push(
            "::timestamptz), results (
                 attempt_id, broadcast_id, guild_id, channel_id, thread_id,
                 status, status_code, log_status_code, detail, retry_after_seconds, is_deferred,
                 next_message_index, lease_owner
             ) AS (",
        );
        query.push_values(results, |mut row, claim| {
            let result = &claim.result;
            row.push_bind(&result.attempt_id)
                .push_bind(&result.broadcast_id)
                .push_bind(&result.guild_id)
                .push_bind(&result.channel_id)
                .push_bind(&result.thread_id)
                .push_bind(result.status.as_str())
                .push_bind(result.status_code)
                .push_bind(result.status_code.unwrap_or(0))
                .push_bind(&result.detail)
                .push_bind(result.retry_after.as_secs_f64())
                .push_bind(matches!(result.status, DeliveryStatus::Deferred))
                .push_bind(result.next_message_index)
                .push_bind(&claim.lease_owner);
        });
        query.push(
            "), updated AS (
                 UPDATE broadcast_targets AS targets
                 SET status = results.status,
                     next_message_index = results.next_message_index,
                     lease_owner = NULL,
                     lease_expires_at = NULL,
                     attempt_count = targets.attempt_count + CASE WHEN results.is_deferred THEN 0 ELSE 1 END,
                     next_attempt_at = CASE
                         WHEN results.status = 'pending'
                         THEN clock.now + results.retry_after_seconds * interval '1 second'
                         ELSE targets.next_attempt_at
                     END,
                     last_status_code = results.status_code,
                     last_error = CASE
                         WHEN results.status = 'succeeded' THEN NULL
                         ELSE results.detail
                     END,
                     sent_at = CASE
                         WHEN results.status = 'succeeded' THEN clock.now
                         ELSE targets.sent_at
                     END,
                     updated_at = clock.now
                 FROM results, clock
                 WHERE targets.broadcast_id = results.broadcast_id
                   AND targets.guild_id = results.guild_id
                   AND targets.delivery_type = 'message'
                   AND targets.status = 'sending'
                   AND targets.lease_owner = results.lease_owner
                 RETURNING targets.broadcast_id, targets.guild_id,
                       results.attempt_id, results.channel_id, results.thread_id,
                       results.status, results.log_status_code, results.detail, results.is_deferred
             ), logged AS (
                 INSERT INTO broadcast_delivery_attempts
                     (id, delivery_type, status_code, result, success, guild_id, broadcast_id, created_at)
                 SELECT attempt_id, 'message', log_status_code, detail,
                        status = 'succeeded', guild_id, broadcast_id, clock.now
                 FROM updated, clock
                 WHERE NOT updated.is_deferred
                 RETURNING 1
             ), disabled AS (
                 UPDATE discord_guilds AS guilds
                 SET channel_id = NULL, thread_id = NULL
                 FROM updated
                 WHERE updated.status = 'disabled'
                   AND guilds.id = updated.guild_id
                   AND guilds.channel_id = updated.channel_id
                   AND guilds.thread_id IS NOT DISTINCT FROM updated.thread_id
                   AND (guilds.webhook_id IS NULL OR guilds.webhook_token IS NULL)
                 RETURNING 1
             )
             SELECT count(*) FROM updated",
        );

        let updated: i64 = query.build_query_scalar().fetch_one(&self.pool).await?;
        Ok(updated as u64)
    }
}
