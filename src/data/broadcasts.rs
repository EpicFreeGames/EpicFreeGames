use chrono::{DateTime, Utc};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use super::{Data, workflow::lock_broadcast_workflow};
use crate::broadcast::{
    AdvanceBroadcastsError, BroadcastCandidate, BroadcastPromptPlan, BroadcastPromptState,
    BroadcastStore, CompletedBroadcast, CurrentBroadcastStart, DecideBroadcastCompletion,
    DecideBroadcastPrompt, DecideBroadcastStart, StartBroadcastError, StartBroadcastPlan,
    StartBroadcastResult,
};

#[derive(sqlx::FromRow)]
struct BroadcastCandidateRow {
    game_id: String,
    content_version: i64,
    giveaway_version: i64,
}

#[derive(sqlx::FromRow)]
struct CompletedBroadcastRow {
    id: String,
    succeeded: i64,
    failed: i64,
    disabled: i64,
}

impl From<BroadcastCandidateRow> for BroadcastCandidate {
    fn from(row: BroadcastCandidateRow) -> Self {
        Self {
            game_id: row.game_id,
            content_version: row.content_version,
            giveaway_version: row.giveaway_version,
        }
    }
}

impl From<CompletedBroadcastRow> for CompletedBroadcast {
    fn from(row: CompletedBroadcastRow) -> Self {
        Self {
            id: row.id,
            succeeded: row.succeeded,
            failed: row.failed,
            disabled: row.disabled,
        }
    }
}

#[async_trait::async_trait]
impl BroadcastStore for Data {
    #[tracing::instrument(name = "data::update_broadcast_start", level = "info", skip_all)]
    async fn update_broadcast_start(
        &self,
        decide: DecideBroadcastStart,
    ) -> Result<StartBroadcastResult, StartBroadcastError> {
        self.update_broadcast_start_transaction(decide)
            .await
            .map_err(StartBroadcastError::new)
    }

    #[tracing::instrument(name = "data::advance_broadcasts", level = "debug", skip_all)]
    async fn advance_broadcasts(
        &self,
        completion: DecideBroadcastCompletion,
        prompt: DecideBroadcastPrompt,
    ) -> Result<(), AdvanceBroadcastsError> {
        self.advance_broadcasts_transaction(completion, prompt)
            .await
            .map_err(AdvanceBroadcastsError::new)
    }
}

impl Data {
    async fn update_broadcast_start_transaction(
        &self,
        decide: DecideBroadcastStart,
    ) -> Result<StartBroadcastResult, sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        lock_broadcast_workflow(&mut transaction).await?;
        let now = self.clock.utc();
        let active = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (
                 SELECT 1 FROM broadcasts WHERE status IN ('queued', 'running')
             )",
        )
        .fetch_one(&mut *transaction)
        .await?;
        let candidates = sqlx::query_as::<_, BroadcastCandidateRow>(
            "SELECT games.id AS game_id, games.content_version, games.giveaway_version
             FROM games
             WHERE approved_at IS NOT NULL
               AND rejected_at IS NULL
               AND starts_at <= $1
               AND ends_at > $1
               AND NOT EXISTS (
                   SELECT 1
                   FROM broadcast_games
                   JOIN broadcasts ON broadcasts.id = broadcast_games.broadcast_id
                   WHERE broadcast_games.game_id = games.id
                     AND broadcast_games.giveaway_version = games.giveaway_version
                     AND broadcasts.status <> 'cancelled'
               )
             ORDER BY games.id
             FOR SHARE OF games",
        )
        .bind(now)
        .fetch_all(&mut *transaction)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();

        let (game_ids, approved_by) = match decide(CurrentBroadcastStart { active, candidates }) {
            StartBroadcastPlan::Start {
                game_ids,
                approved_by,
            } => (game_ids, approved_by),
            StartBroadcastPlan::AlreadyRunning => {
                transaction.commit().await?;
                return Ok(StartBroadcastResult::AlreadyRunning);
            }
            StartBroadcastPlan::SelectionChanged => {
                transaction.commit().await?;
                return Ok(StartBroadcastResult::SelectionChanged);
            }
        };

        let broadcast_id = Uuid::now_v7().to_string();
        sqlx::query(
            "INSERT INTO broadcasts (id, status, approved_at, approved_by, created_at)
             VALUES ($1, 'queued', $3, $2, $3)",
        )
        .bind(&broadcast_id)
        .bind(approved_by)
        .bind(now)
        .execute(&mut *transaction)
        .await?;

        let snapshots = sqlx::query(
            "INSERT INTO broadcast_games
                 (broadcast_id, game_id, name, display_name, image_url, path, store_id,
                  starts_at, ends_at, content_version, giveaway_version)
             SELECT $1, games.id, games.name,
                    COALESCE(games.custom_display_name, games.display_name),
                    games.image_url,
                    games.path, games.store_id, games.starts_at, games.ends_at,
                    games.content_version, games.giveaway_version
             FROM games
             WHERE games.id = ANY($2::text[])",
        )
        .bind(&broadcast_id)
        .bind(&game_ids)
        .execute(&mut *transaction)
        .await?;
        if snapshots.rows_affected() != game_ids.len() as u64 {
            transaction.rollback().await?;
            return Ok(StartBroadcastResult::SelectionChanged);
        }
        sqlx::query(
            "INSERT INTO broadcast_game_prices
                 (broadcast_id, game_id, currency_code, amount_minor)
             SELECT $1, game_prices.game_id, game_prices.currency_code,
                    game_prices.amount_minor
             FROM game_prices
             WHERE game_prices.game_id = ANY($2::text[])",
        )
        .bind(&broadcast_id)
        .bind(&game_ids)
        .execute(&mut *transaction)
        .await?;
        let (target_count, webhook_target_count, message_target_count) =
            sqlx::query_as::<_, (i64, i64, i64)>(
                "WITH inserted AS (
                     INSERT INTO broadcast_targets
                         (broadcast_id, guild_id, guild_discord_id, delivery_type, role_id,
                          channel_id, thread_id, webhook_id, webhook_token, language_code,
                          currency_code, next_attempt_at, created_at, updated_at)
                     SELECT $1, id, discord_id,
                            CASE
                                WHEN webhook_id IS NOT NULL AND webhook_token IS NOT NULL THEN 'webhook'
                                ELSE 'message'
                            END,
                            role_id, channel_id, thread_id, webhook_id, webhook_token,
                            language_code, currency_code, $2, $2, $2
                     FROM discord_guilds
                     WHERE (webhook_id IS NOT NULL AND webhook_token IS NOT NULL)
                        OR channel_id IS NOT NULL
                     RETURNING delivery_type
                 )
                 SELECT count(*),
                        count(*) FILTER (WHERE delivery_type = 'webhook'),
                        count(*) FILTER (WHERE delivery_type = 'message')
                 FROM inserted",
            )
            .bind(&broadcast_id)
            .bind(now)
            .fetch_one(&mut *transaction)
            .await?;
        if target_count == 0 {
            transaction.rollback().await?;
            return Ok(StartBroadcastResult::NoDestinations);
        }
        sqlx::query(
            "UPDATE broadcasts
             SET target_count = $2,
                 webhook_target_count = $3,
                 message_target_count = $4
             WHERE id = $1",
        )
        .bind(&broadcast_id)
        .bind(target_count)
        .bind(webhook_target_count)
        .bind(message_target_count)
        .execute(&mut *transaction)
        .await?;
        close_broadcast_prompts(&mut transaction, now).await?;

        transaction.commit().await?;
        Ok(StartBroadcastResult::Started)
    }

    async fn advance_broadcasts_transaction(
        &self,
        completion: DecideBroadcastCompletion,
        prompt: DecideBroadcastPrompt,
    ) -> Result<(), sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        lock_broadcast_workflow(&mut transaction).await?;
        let now = self.clock.utc();
        let completed = sqlx::query_as::<_, CompletedBroadcastRow>(
            "WITH ready AS (
                 SELECT id
                 FROM broadcasts
                 WHERE status = 'running'
                   AND NOT EXISTS (
                       SELECT 1
                       FROM broadcast_targets
                       WHERE broadcast_targets.broadcast_id = broadcasts.id
                         AND status IN ('pending', 'sending')
                   )
             ), counts AS (
                 SELECT ready.id,
                        count(*) FILTER (WHERE targets.status = 'succeeded') AS succeeded,
                        count(*) FILTER (WHERE targets.status = 'failed') AS failed,
                        count(*) FILTER (WHERE targets.status = 'disabled') AS disabled
                 FROM ready
                 LEFT JOIN broadcast_targets AS targets ON targets.broadcast_id = ready.id
                 GROUP BY ready.id
             )
             UPDATE broadcasts
             SET status = 'completed',
                 completed_at = $1,
                 sent_count = counts.succeeded,
                 failed_count = counts.failed,
                 disabled_count = counts.disabled
             FROM counts
             WHERE broadcasts.id = counts.id
             RETURNING broadcasts.id, counts.succeeded, counts.failed, counts.disabled",
        )
        .bind(now)
        .fetch_optional(&mut *transaction)
        .await?
        .map(Into::into);
        if let Some(notification) = completion(completed) {
            sqlx::query(
                "INSERT INTO admin_notifications
                     (id, kind, broadcast_id, title, body, path, next_attempt_at, created_at)
                 VALUES ($1, 'broadcast_complete', $2, $3, $4, $5, $6, $6)
                 ON CONFLICT (kind, broadcast_id) WHERE broadcast_id IS NOT NULL DO NOTHING",
            )
            .bind(Uuid::now_v7().to_string())
            .bind(notification.broadcast_id)
            .bind(notification.title)
            .bind(notification.body)
            .bind(notification.path)
            .bind(now)
            .execute(&mut *transaction)
            .await?;
        }
        update_broadcast_prompt(&mut transaction, now, prompt).await?;
        transaction.commit().await
    }

    #[tracing::instrument(name = "data::prune_old_broadcast_targets", level = "debug", skip_all)]
    pub async fn prune_old_broadcast_targets(&self, batch_size: i64) -> Result<u64, sqlx::Error> {
        let deleted = sqlx::query(
            "DELETE FROM broadcast_targets
             WHERE (broadcast_id, guild_id) IN (
                 SELECT targets.broadcast_id, targets.guild_id
                 FROM broadcast_targets AS targets
                 JOIN broadcasts ON broadcasts.id = targets.broadcast_id
                 WHERE broadcasts.status IN ('completed', 'cancelled')
                   AND COALESCE(
                       broadcasts.completed_at,
                       broadcasts.cancelled_at,
                       broadcasts.created_at
                   ) < $1 - interval '7 days'
                 LIMIT $2
             )",
        )
        .bind(self.clock.utc())
        .bind(batch_size)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(deleted)
    }

    #[cfg(test)]
    #[tracing::instrument(name = "data::ensure_broadcast_prompt", level = "debug", skip_all)]
    pub async fn ensure_broadcast_prompt(&self) -> Result<Option<String>, sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        lock_broadcast_workflow(&mut transaction).await?;
        let prompt_id = update_broadcast_prompt(
            &mut transaction,
            self.clock.utc(),
            crate::broadcast::plan_broadcast_prompt,
        )
        .await?;
        transaction.commit().await?;
        Ok(prompt_id)
    }
}

pub(super) async fn update_broadcast_prompt(
    transaction: &mut Transaction<'_, Postgres>,
    now: DateTime<Utc>,
    decide: impl FnOnce(BroadcastPromptState) -> BroadcastPromptPlan,
) -> Result<Option<String>, sqlx::Error> {
    let active_broadcast = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
             SELECT 1 FROM broadcasts WHERE status IN ('queued', 'running')
         )",
    )
    .fetch_one(&mut **transaction)
    .await?;
    let eligible_game_count = sqlx::query_scalar::<_, i64>(
        "SELECT count(*)
         FROM games
         WHERE approved_at IS NOT NULL
           AND rejected_at IS NULL
           AND starts_at <= $1
           AND ends_at > $1
           AND NOT EXISTS (
               SELECT 1
               FROM broadcast_games
               JOIN broadcasts ON broadcasts.id = broadcast_games.broadcast_id
               WHERE broadcast_games.game_id = games.id
                 AND broadcast_games.giveaway_version = games.giveaway_version
                 AND broadcasts.status <> 'cancelled'
           )",
    )
    .bind(now)
    .fetch_one(&mut **transaction)
    .await? as usize;
    let has_open_prompt = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
             SELECT 1 FROM broadcast_review_prompts WHERE closed_at IS NULL
         )",
    )
    .fetch_one(&mut **transaction)
    .await?;

    match decide(BroadcastPromptState {
        active_broadcast,
        eligible_game_count,
        has_open_prompt,
    }) {
        BroadcastPromptPlan::Keep => Ok(None),
        BroadcastPromptPlan::Close => {
            close_broadcast_prompts(transaction, now).await?;
            Ok(None)
        }
        BroadcastPromptPlan::Open { title, body, path } => {
            let prompt_id = Uuid::now_v7().to_string();
            sqlx::query("INSERT INTO broadcast_review_prompts (id, opened_at) VALUES ($1, $2)")
                .bind(&prompt_id)
                .bind(now)
                .execute(&mut **transaction)
                .await?;
            sqlx::query(
                "INSERT INTO admin_notifications
                 (id, kind, broadcast_prompt_id, title, body, path, next_attempt_at, created_at)
                 VALUES ($1, 'broadcast_ready', $2, $3, $4, $5, $6, $6)",
            )
            .bind(Uuid::now_v7().to_string())
            .bind(&prompt_id)
            .bind(title)
            .bind(body)
            .bind(path)
            .bind(now)
            .execute(&mut **transaction)
            .await?;
            Ok(Some(prompt_id))
        }
    }
}

async fn close_broadcast_prompts(
    transaction: &mut Transaction<'_, Postgres>,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let prompt_ids = sqlx::query_scalar::<_, String>(
        "UPDATE broadcast_review_prompts
         SET closed_at = $1
         WHERE closed_at IS NULL
         RETURNING id",
    )
    .bind(now)
    .fetch_all(&mut **transaction)
    .await?;
    if !prompt_ids.is_empty() {
        sqlx::query(
            "UPDATE admin_notifications
             SET cancelled_at = $2, lease_owner = NULL, lease_expires_at = NULL
             WHERE kind = 'broadcast_ready'
               AND broadcast_prompt_id = ANY($1)
               AND sent_at IS NULL
               AND failed_at IS NULL
               AND cancelled_at IS NULL",
        )
        .bind(&prompt_ids)
        .bind(now)
        .execute(&mut **transaction)
        .await?;
    }
    Ok(())
}
