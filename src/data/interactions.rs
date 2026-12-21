use uuid::Uuid;

use super::{
    Data,
    deliveries::{DeliveryGameRow, delivery_games_from_rows},
};
use crate::{
    delivery::DeliveryGame,
    interactions::{
        GuildSettings, GuildUpdate, GuildUpdateResult, HeavyCommandLog, InteractionStore,
        InteractionStoreError, PreviousWebhook,
    },
};

#[derive(sqlx::FromRow)]
struct GuildSettingsRow {
    role_id: Option<String>,
    channel_id: Option<String>,
    thread_id: Option<String>,
    webhook_id: Option<String>,
    webhook_token: Option<String>,
    language_code: String,
    currency_code: String,
}

impl From<GuildSettingsRow> for GuildSettings {
    fn from(row: GuildSettingsRow) -> Self {
        Self {
            role_id: row.role_id,
            channel_id: row.channel_id,
            thread_id: row.thread_id,
            webhook_id: row.webhook_id,
            webhook_token: row.webhook_token,
            language_code: row.language_code,
            currency_code: row.currency_code,
        }
    }
}

impl From<sqlx::Error> for InteractionStoreError {
    fn from(source: sqlx::Error) -> Self {
        Self::new(source)
    }
}

#[async_trait::async_trait]
impl InteractionStore for Data {
    #[tracing::instrument(name = "data::guild_settings", level = "debug", skip_all)]
    async fn guild_settings(
        &self,
        guild_id: &str,
    ) -> Result<Option<GuildSettings>, InteractionStoreError> {
        let row = sqlx::query_as::<_, GuildSettingsRow>(
            "SELECT role_id, channel_id, thread_id, webhook_id, webhook_token, language_code, currency_code
             FROM discord_guilds
             WHERE discord_id = $1",
        )
        .bind(guild_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(GuildSettings::from))
    }

    #[tracing::instrument(name = "data::free_games", level = "debug", skip_all)]
    async fn free_games(&self) -> Result<Vec<DeliveryGame>, InteractionStoreError> {
        let rows = sqlx::query_as::<_, DeliveryGameRow>(
            "SELECT games.id,
                    COALESCE(games.custom_display_name, games.display_name) AS display_name,
                    games.image_url,
                    games.starts_at, games.ends_at,
                    game_prices.currency_code, game_prices.amount_minor
             FROM games
             LEFT JOIN game_prices ON game_prices.game_id = games.id
             WHERE games.approved_at IS NOT NULL
               AND games.rejected_at IS NULL
               AND games.starts_at <= $1
               AND games.ends_at > $1
             ORDER BY games.starts_at, games.id, game_prices.currency_code",
        )
        .bind(self.clock.utc())
        .fetch_all(&self.pool)
        .await?;
        Ok(delivery_games_from_rows(rows))
    }

    #[tracing::instrument(name = "data::upcoming_games", level = "debug", skip_all)]
    async fn upcoming_games(&self) -> Result<Vec<DeliveryGame>, InteractionStoreError> {
        let rows = sqlx::query_as::<_, DeliveryGameRow>(
            "SELECT games.id,
                    COALESCE(games.custom_display_name, games.display_name) AS display_name,
                    games.image_url,
                    games.starts_at, games.ends_at,
                    game_prices.currency_code, game_prices.amount_minor
             FROM games
             LEFT JOIN game_prices ON game_prices.game_id = games.id
             WHERE games.approved_at IS NOT NULL
               AND games.rejected_at IS NULL
               AND games.starts_at > $1
             ORDER BY games.starts_at, games.id, game_prices.currency_code",
        )
        .bind(self.clock.utc())
        .fetch_all(&self.pool)
        .await?;
        Ok(delivery_games_from_rows(rows))
    }

    #[tracing::instrument(name = "data::update_guild", level = "debug", skip_all)]
    async fn update_guild(
        &self,
        guild_id: &str,
        update: GuildUpdate<'_>,
    ) -> Result<GuildUpdateResult, InteractionStoreError> {
        let id = Uuid::now_v7().to_string();
        let now = self.clock.utc();
        match update {
            GuildUpdate::RemoveChannel => {
                let mut transaction = self.pool.begin().await?;
                let previous: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                    "SELECT webhook_id, webhook_token
                     FROM discord_guilds
                     WHERE discord_id = $1
                     FOR UPDATE",
                )
                .bind(guild_id)
                .fetch_optional(&mut *transaction)
                .await?;
                let Some((previous_webhook_id, previous_webhook_token)) = previous else {
                    transaction.commit().await?;
                    return Ok(GuildUpdateResult {
                        guild: None,
                        replaced_webhook: None,
                    });
                };
                let row = sqlx::query_as::<_, GuildSettingsRow>(
                    "UPDATE discord_guilds
                     SET channel_id = NULL, thread_id = NULL, webhook_id = NULL,
                         webhook_token = NULL, channel_updated_at = $2
                     WHERE discord_id = $1
                     RETURNING role_id, channel_id, thread_id, webhook_id, webhook_token,
                               language_code, currency_code",
                )
                .bind(guild_id)
                .bind(now)
                .fetch_optional(&mut *transaction)
                .await?;
                transaction.commit().await?;
                let replaced_webhook = match (previous_webhook_id, previous_webhook_token) {
                    (Some(webhook_id), Some(webhook_token)) => Some(PreviousWebhook {
                        webhook_id,
                        webhook_token,
                    }),
                    _ => None,
                };
                Ok(GuildUpdateResult {
                    guild: row.map(GuildSettings::from),
                    replaced_webhook,
                })
            }
            GuildUpdate::Destination {
                channel_id,
                thread_id,
                webhook_id,
                webhook_token,
            } => {
                let mut transaction = self.pool.begin().await?;
                sqlx::query(
                    "INSERT INTO discord_guilds (id, discord_id, created_at)
                     VALUES ($1, $2, $3)
                     ON CONFLICT (discord_id) DO NOTHING",
                )
                .bind(&id)
                .bind(guild_id)
                .bind(now)
                .execute(&mut *transaction)
                .await?;
                let previous: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                    "SELECT webhook_id, webhook_token
                     FROM discord_guilds
                     WHERE discord_id = $1
                     FOR UPDATE",
                )
                .bind(guild_id)
                .fetch_optional(&mut *transaction)
                .await?;
                let row = sqlx::query_as::<_, GuildSettingsRow>(
                    "UPDATE discord_guilds
                     SET channel_id = $2,
                         thread_id = $3,
                         webhook_id = $4,
                         webhook_token = $5,
                         channel_updated_at = $6
                     WHERE discord_id = $1
                     RETURNING role_id, channel_id, thread_id, webhook_id, webhook_token,
                               language_code, currency_code",
                )
                .bind(guild_id)
                .bind(channel_id)
                .bind(thread_id)
                .bind(webhook_id)
                .bind(webhook_token)
                .bind(now)
                .fetch_optional(&mut *transaction)
                .await?;
                transaction.commit().await?;
                let replaced_webhook = match previous {
                    Some((Some(previous_id), Some(previous_token)))
                        if previous_id != webhook_id =>
                    {
                        Some(PreviousWebhook {
                            webhook_id: previous_id,
                            webhook_token: previous_token,
                        })
                    }
                    _ => None,
                };
                Ok(GuildUpdateResult {
                    guild: row.map(GuildSettings::from),
                    replaced_webhook,
                })
            }
            other => {
                let query = match other {
                    GuildUpdate::Language(code) => sqlx::query_as::<_, GuildSettingsRow>(
                        "INSERT INTO discord_guilds (id, discord_id, created_at, language_code)
                         VALUES ($1, $2, $3, $4)
                         ON CONFLICT (discord_id) DO UPDATE SET language_code = EXCLUDED.language_code
                         RETURNING role_id, channel_id, thread_id, webhook_id, webhook_token, language_code, currency_code",
                    )
                    .bind(id)
                    .bind(guild_id)
                    .bind(now)
                    .bind(code),
                    GuildUpdate::Currency(code) => sqlx::query_as(
                        "INSERT INTO discord_guilds (id, discord_id, created_at, currency_code)
                         VALUES ($1, $2, $3, $4)
                         ON CONFLICT (discord_id) DO UPDATE SET currency_code = EXCLUDED.currency_code
                         RETURNING role_id, channel_id, thread_id, webhook_id, webhook_token, language_code, currency_code",
                    )
                    .bind(id)
                    .bind(guild_id)
                    .bind(now)
                    .bind(code),
                    GuildUpdate::Role(role_id) => sqlx::query_as(
                        "INSERT INTO discord_guilds (id, discord_id, created_at, role_id)
                         VALUES ($1, $2, $3, $4)
                         ON CONFLICT (discord_id) DO UPDATE SET role_id = EXCLUDED.role_id
                         RETURNING role_id, channel_id, thread_id, webhook_id, webhook_token, language_code, currency_code",
                    )
                    .bind(id)
                    .bind(guild_id)
                    .bind(now)
                    .bind(role_id),
                    GuildUpdate::RemoveRole => sqlx::query_as(
                        "UPDATE discord_guilds SET role_id = NULL
                         WHERE discord_id = $1
                         RETURNING role_id, channel_id, thread_id, webhook_id, webhook_token, language_code, currency_code",
                    )
                    .bind(guild_id),
                    GuildUpdate::RemoveChannel | GuildUpdate::Destination { .. } => {
                        unreachable!("handled above")
                    }
                };
                let row = query.fetch_optional(&self.pool).await?;
                Ok(GuildUpdateResult {
                    guild: row.map(GuildSettings::from),
                    replaced_webhook: None,
                })
            }
        }
    }

    #[tracing::instrument(name = "data::log_command", level = "debug", skip_all)]
    async fn log_command(
        &self,
        command: &str,
        sender_id: &str,
        guild_id: Option<&str>,
        details: Option<&str>,
    ) -> Result<(), InteractionStoreError> {
        sqlx::query(
            "INSERT INTO discord_command_logs
                 (id, command, sender_id, guild_discord_id, details, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(command)
        .bind(sender_id)
        .bind(guild_id)
        .bind(details)
        .bind(self.clock.utc())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[tracing::instrument(name = "data::try_log_heavy_command", level = "debug", skip_all)]
    async fn try_log_heavy_command(
        &self,
        entry: HeavyCommandLog<'_>,
    ) -> Result<bool, InteractionStoreError> {
        let now = self.clock.utc();
        let since =
            now - chrono::Duration::from_std(entry.window).unwrap_or(chrono::Duration::seconds(60));
        let mut transaction = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('heavy_guild:' || $1))")
            .bind(entry.guild_id)
            .execute(&mut *transaction)
            .await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('heavy_sender:' || $1))")
            .bind(entry.sender_id)
            .execute(&mut *transaction)
            .await?;
        let is_limited: bool = sqlx::query_scalar(
            "SELECT
                 (SELECT count(*) FROM (
                     SELECT 1
                     FROM discord_command_logs
                     WHERE guild_discord_id = $1
                       AND command IN ('set channel', 'set thread', 'remove channel', 'test')
                       AND created_at > $3
                     LIMIT $4
                 ) AS guild_recent) >= $4
                 OR
                 (SELECT count(*) FROM (
                     SELECT 1
                     FROM discord_command_logs
                     WHERE sender_id = $2
                       AND command IN ('set channel', 'set thread', 'remove channel', 'test')
                       AND created_at > $3
                     LIMIT $5
                 ) AS sender_recent) >= $5",
        )
        .bind(entry.guild_id)
        .bind(entry.sender_id)
        .bind(since)
        .bind(entry.guild_limit)
        .bind(entry.sender_limit)
        .fetch_one(&mut *transaction)
        .await?;
        if is_limited {
            transaction.commit().await?;
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO discord_command_logs
                 (id, command, sender_id, guild_discord_id, details, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(entry.command)
        .bind(entry.sender_id)
        .bind(entry.guild_id)
        .bind(entry.details)
        .bind(now)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(true)
    }

    #[tracing::instrument(name = "data::clear_dead_webhook", level = "debug", skip_all)]
    async fn clear_dead_webhook(
        &self,
        guild_id: &str,
        webhook_id: &str,
        webhook_token: &str,
    ) -> Result<(), InteractionStoreError> {
        sqlx::query(
            "UPDATE discord_guilds
             SET channel_id = NULL, thread_id = NULL, webhook_id = NULL,
                 webhook_token = NULL, channel_updated_at = $4
             WHERE discord_id = $1
               AND webhook_id = $2
               AND webhook_token = $3",
        )
        .bind(guild_id)
        .bind(webhook_id)
        .bind(webhook_token)
        .bind(self.clock.utc())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
