use std::collections::HashMap;

use chrono::{DateTime, Utc};

use super::Data;
use crate::dashboard::{
    CompletedBroadcast, DashboardBroadcast, DashboardGame, DashboardGameImport, DashboardGamePage,
    DashboardGamePrice, DashboardReadError, DashboardReadStore, GAMES_PER_PAGE,
    SUPPORT_COMMANDS_PER_PAGE, SupportCommand, SupportCommandFilter, SupportCommandPage,
    SupportDelivery, SupportGuild, SupportGuildSettings, SupportUser,
};

#[derive(sqlx::FromRow)]
struct DashboardGameRow {
    id: String,
    name: String,
    display_name: String,
    image_url: String,
    path: String,
    store_id: String,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    approved_at: Option<DateTime<Utc>>,
    rejected_at: Option<DateTime<Utc>>,
    is_broadcast: bool,
    availability: String,
    content_version: i64,
    giveaway_version: i64,
    currency_code: Option<String>,
    amount_minor: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct DashboardBroadcastRow {
    id: String,
    status: String,
    game_count: i64,
    target_count: i64,
    webhook_target_count: i64,
    message_target_count: i64,
}

impl From<DashboardBroadcastRow> for DashboardBroadcast {
    fn from(row: DashboardBroadcastRow) -> Self {
        Self {
            id: row.id,
            status: row.status,
            game_count: row.game_count,
            target_count: row.target_count,
            webhook_target_count: row.webhook_target_count,
            message_target_count: row.message_target_count,
        }
    }
}

#[derive(sqlx::FromRow)]
struct DashboardGameImportRow {
    id: String,
    created_at: DateTime<Utc>,
    pending_count: i64,
    approved_count: i64,
    rejected_count: i64,
}

impl From<DashboardGameImportRow> for DashboardGameImport {
    fn from(row: DashboardGameImportRow) -> Self {
        Self {
            id: row.id,
            created_at: row.created_at,
            pending_count: row.pending_count,
            approved_count: row.approved_count,
            rejected_count: row.rejected_count,
        }
    }
}

#[derive(sqlx::FromRow)]
struct SupportGuildRow {
    id: String,
    channel_id: Option<String>,
    thread_id: Option<String>,
    role_id: Option<String>,
    webhook_id: Option<String>,
    language_code: String,
    currency_code: String,
    channel_updated_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

impl From<sqlx::Error> for DashboardReadError {
    fn from(source: sqlx::Error) -> Self {
        Self::new(source)
    }
}

#[async_trait::async_trait]
impl DashboardReadStore for Data {
    #[tracing::instrument(name = "data::dashboard_games", level = "debug", skip_all)]
    async fn dashboard_games(
        &self,
        import_id: Option<&str>,
        page: u32,
    ) -> Result<DashboardGamePage, DashboardReadError> {
        let offset = i64::from(page.max(1) - 1) * i64::from(GAMES_PER_PAGE);
        let now = self.clock.utc();
        let (total, pending, approved, rejected, rows) = if let Some(import_id) = import_id {
            let (total, pending, approved, rejected) = sqlx::query_as::<_, (i64, i64, i64, i64)>(
                "SELECT count(*),
                        count(*) FILTER (
                            WHERE games.approved_at IS NULL AND games.rejected_at IS NULL
                        ),
                        count(*) FILTER (WHERE games.approved_at IS NOT NULL),
                        count(*) FILTER (WHERE games.rejected_at IS NOT NULL)
                 FROM games
                 JOIN game_import_games ON game_import_games.game_id = games.id
                 WHERE game_import_games.import_id = $1",
            )
            .bind(import_id)
            .fetch_one(&self.pool)
            .await?;

            let rows = sqlx::query_as::<_, DashboardGameRow>(
                "WITH page AS (
                     SELECT games.id,
                            row_number() OVER (
                                ORDER BY
                                    CASE
                                        WHEN games.approved_at IS NULL
                                         AND games.rejected_at IS NULL THEN 0
                                        ELSE 1
                                    END,
                                    game_imports.created_at DESC,
                                    games.starts_at DESC,
                                    games.id
                            ) AS position
                     FROM games
                     JOIN game_import_games ON game_import_games.game_id = games.id
                     JOIN game_imports ON game_imports.id = game_import_games.import_id
                     WHERE game_imports.id = $1
                     ORDER BY position
                     LIMIT $2 OFFSET $3
                 )
                 SELECT games.id, games.name,
                        COALESCE(games.custom_display_name, games.display_name) AS display_name,
                        games.image_url,
                        games.path, games.store_id, games.starts_at, games.ends_at,
                        games.approved_at, games.rejected_at,
                        EXISTS (
                            SELECT 1
                            FROM broadcast_games
                            JOIN broadcasts ON broadcasts.id = broadcast_games.broadcast_id
                            WHERE broadcast_games.game_id = games.id
                              AND broadcast_games.giveaway_version = games.giveaway_version
                              AND broadcasts.status <> 'cancelled'
                        ) AS is_broadcast,
                        CASE
                            WHEN games.starts_at > $4 THEN 'upcoming'
                            WHEN games.ends_at <= $4 THEN 'gone'
                            ELSE 'free'
                        END AS availability,
                        games.content_version, games.giveaway_version,
                        game_prices.currency_code, game_prices.amount_minor
                 FROM page
                 JOIN games ON games.id = page.id
                 LEFT JOIN game_prices ON game_prices.game_id = games.id
                 ORDER BY page.position, game_prices.currency_code",
            )
            .bind(import_id)
            .bind(i64::from(GAMES_PER_PAGE))
            .bind(offset)
            .bind(now)
            .fetch_all(&self.pool)
            .await?;
            (total, pending, approved, rejected, rows)
        } else {
            let (total, pending, approved, rejected) = sqlx::query_as::<_, (i64, i64, i64, i64)>(
                "SELECT count(*),
                        count(*) FILTER (
                            WHERE games.approved_at IS NULL AND games.rejected_at IS NULL
                        ),
                        count(*) FILTER (WHERE games.approved_at IS NOT NULL),
                        count(*) FILTER (WHERE games.rejected_at IS NOT NULL)
                 FROM games",
            )
            .fetch_one(&self.pool)
            .await?;

            let rows = sqlx::query_as::<_, DashboardGameRow>(
                "WITH page AS (
                     SELECT games.id,
                            row_number() OVER (
                                ORDER BY
                                    CASE
                                        WHEN games.approved_at IS NULL
                                         AND games.rejected_at IS NULL THEN 0
                                        ELSE 1
                                    END,
                                    COALESCE(latest_import.created_at, games.created_at) DESC,
                                    games.starts_at DESC,
                                    games.id
                            ) AS position
                     FROM games
                     LEFT JOIN LATERAL (
                         SELECT max(game_imports.created_at) AS created_at
                         FROM game_import_games
                         JOIN game_imports ON game_imports.id = game_import_games.import_id
                         WHERE game_import_games.game_id = games.id
                     ) AS latest_import ON true
                     ORDER BY position
                     LIMIT $1 OFFSET $2
                 )
                 SELECT games.id, games.name,
                        COALESCE(games.custom_display_name, games.display_name) AS display_name,
                        games.image_url,
                        games.path, games.store_id, games.starts_at, games.ends_at,
                        games.approved_at, games.rejected_at,
                        EXISTS (
                            SELECT 1
                            FROM broadcast_games
                            JOIN broadcasts ON broadcasts.id = broadcast_games.broadcast_id
                            WHERE broadcast_games.game_id = games.id
                              AND broadcast_games.giveaway_version = games.giveaway_version
                              AND broadcasts.status <> 'cancelled'
                        ) AS is_broadcast,
                        CASE
                            WHEN games.starts_at > $3 THEN 'upcoming'
                            WHEN games.ends_at <= $3 THEN 'gone'
                            ELSE 'free'
                        END AS availability,
                        games.content_version, games.giveaway_version,
                        game_prices.currency_code, game_prices.amount_minor
                 FROM page
                 JOIN games ON games.id = page.id
                 LEFT JOIN game_prices ON game_prices.game_id = games.id
                 ORDER BY page.position, game_prices.currency_code",
            )
            .bind(i64::from(GAMES_PER_PAGE))
            .bind(offset)
            .bind(now)
            .fetch_all(&self.pool)
            .await?;
            (total, pending, approved, rejected, rows)
        };

        Ok(DashboardGamePage {
            games: dashboard_games_from_rows(rows),
            total,
            pending,
            approved,
            rejected,
        })
    }

    #[tracing::instrument(name = "data::current_broadcast", level = "debug", skip_all)]
    async fn current_broadcast(&self) -> Result<Option<DashboardBroadcast>, DashboardReadError> {
        let row = sqlx::query_as::<_, DashboardBroadcastRow>(
            "SELECT broadcasts.id, broadcasts.status,
                    (SELECT count(*) FROM broadcast_games
                     WHERE broadcast_games.broadcast_id = broadcasts.id) AS game_count,
                    COALESCE(
                        broadcasts.target_count,
                        (SELECT count(*) FROM broadcast_targets
                         WHERE broadcast_targets.broadcast_id = broadcasts.id)
                    ) AS target_count,
                    COALESCE(
                        broadcasts.webhook_target_count,
                        (SELECT count(*) FROM broadcast_targets
                         WHERE broadcast_targets.broadcast_id = broadcasts.id
                           AND delivery_type = 'webhook')
                    ) AS webhook_target_count,
                    COALESCE(
                        broadcasts.message_target_count,
                        (SELECT count(*) FROM broadcast_targets
                         WHERE broadcast_targets.broadcast_id = broadcasts.id
                           AND delivery_type = 'message')
                    ) AS message_target_count
             FROM broadcasts
             WHERE status IN ('queued', 'running')
             ORDER BY created_at
             LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(DashboardBroadcast::from))
    }

    #[tracing::instrument(name = "data::eligible_broadcast_games", level = "debug", skip_all)]
    async fn eligible_broadcast_games(&self) -> Result<Vec<DashboardGame>, DashboardReadError> {
        let rows = sqlx::query_as::<_, DashboardGameRow>(
            "SELECT games.id, games.name,
                    COALESCE(games.custom_display_name, games.display_name) AS display_name,
                    games.image_url,
                    games.path, games.store_id, games.starts_at, games.ends_at,
                    games.approved_at, games.rejected_at, false AS is_broadcast, 'free' AS availability,
                    games.content_version, games.giveaway_version,
                    game_prices.currency_code, game_prices.amount_minor
             FROM games
             LEFT JOIN game_prices ON game_prices.game_id = games.id
             WHERE games.approved_at IS NOT NULL
               AND games.rejected_at IS NULL
               AND games.starts_at <= $1
               AND games.ends_at > $1
               AND NOT EXISTS (
                   SELECT 1
                   FROM broadcast_games
                   JOIN broadcasts ON broadcasts.id = broadcast_games.broadcast_id
                   WHERE broadcast_games.game_id = games.id
                     AND broadcast_games.giveaway_version = games.giveaway_version
                     AND broadcasts.status <> 'cancelled'
               )
             ORDER BY games.starts_at, games.id, game_prices.currency_code",
        )
        .bind(self.clock.utc())
        .fetch_all(&self.pool)
        .await?;

        Ok(dashboard_games_from_rows(rows))
    }

    #[tracing::instrument(name = "data::broadcast_games", level = "debug", skip_all)]
    async fn broadcast_games(
        &self,
        broadcast_id: &str,
    ) -> Result<Vec<DashboardGame>, DashboardReadError> {
        let rows = sqlx::query_as::<_, DashboardGameRow>(
            "SELECT broadcast_games.game_id AS id, broadcast_games.name,
                    broadcast_games.display_name, broadcast_games.image_url,
                    broadcast_games.path, broadcast_games.store_id,
                    broadcast_games.starts_at, broadcast_games.ends_at,
                    NULL::timestamptz AS approved_at, NULL::timestamptz AS rejected_at,
                    true AS is_broadcast,
                    CASE
                        WHEN broadcast_games.starts_at > $2 THEN 'upcoming'
                        WHEN broadcast_games.ends_at <= $2 THEN 'gone'
                        ELSE 'free'
                    END AS availability,
                    broadcast_games.content_version,
                    broadcast_games.giveaway_version,
                    broadcast_game_prices.currency_code,
                    broadcast_game_prices.amount_minor
             FROM broadcast_games
             LEFT JOIN broadcast_game_prices
               ON broadcast_game_prices.broadcast_id = broadcast_games.broadcast_id
              AND broadcast_game_prices.game_id = broadcast_games.game_id
             WHERE broadcast_games.broadcast_id = $1
             ORDER BY broadcast_games.starts_at, broadcast_games.game_id,
                      broadcast_game_prices.currency_code",
        )
        .bind(broadcast_id)
        .bind(self.clock.utc())
        .fetch_all(&self.pool)
        .await?;

        Ok(dashboard_games_from_rows(rows))
    }

    #[tracing::instrument(name = "data::pending_game_imports", level = "debug", skip_all)]
    async fn pending_game_imports(&self) -> Result<Vec<DashboardGameImport>, DashboardReadError> {
        let rows = sqlx::query_as::<_, DashboardGameImportRow>(
            "SELECT game_imports.id, game_imports.created_at,
                    count(*) FILTER (
                        WHERE games.approved_at IS NULL AND games.rejected_at IS NULL
                    ) AS pending_count,
                    count(*) FILTER (WHERE games.approved_at IS NOT NULL) AS approved_count,
                    count(*) FILTER (WHERE games.rejected_at IS NOT NULL) AS rejected_count
             FROM game_imports
             JOIN game_import_games ON game_import_games.import_id = game_imports.id
             JOIN games ON games.id = game_import_games.game_id
             GROUP BY game_imports.id, game_imports.created_at
             HAVING count(*) FILTER (
                 WHERE games.approved_at IS NULL AND games.rejected_at IS NULL
             ) > 0
             ORDER BY game_imports.created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(DashboardGameImport::from).collect())
    }

    #[tracing::instrument(name = "data::game_path", level = "debug", skip_all)]
    async fn game_path(&self, game_id: &str) -> Result<Option<String>, DashboardReadError> {
        Ok(sqlx::query_scalar::<_, Option<String>>(
            "SELECT COALESCE(
                 (
                     SELECT games.path
                     FROM games
                     WHERE games.id = $1
                       AND games.store_id = 'epic_games'
                       AND games.approved_at IS NOT NULL
                       AND games.rejected_at IS NULL
                 ),
                 (
                     SELECT broadcast_games.path
                     FROM broadcast_games
                     JOIN broadcasts ON broadcasts.id = broadcast_games.broadcast_id
                     WHERE broadcast_games.game_id = $1
                       AND broadcast_games.store_id = 'epic_games'
                       AND broadcasts.status <> 'cancelled'
                     ORDER BY broadcasts.created_at DESC, broadcasts.id DESC
                     LIMIT 1
                 )
             )",
        )
        .bind(game_id)
        .fetch_one(&self.pool)
        .await?)
    }

    #[tracing::instrument(name = "data::support_guild", level = "debug", skip_all)]
    async fn support_guild(
        &self,
        discord_id: &str,
        command_filter: SupportCommandFilter,
        page: u32,
    ) -> Result<Option<SupportGuild>, DashboardReadError> {
        let guild = sqlx::query_as::<_, SupportGuildRow>(
            "SELECT id, channel_id, thread_id, role_id, webhook_id,
                    language_code, currency_code, channel_updated_at, created_at
             FROM discord_guilds
             WHERE discord_id = $1",
        )
        .bind(discord_id)
        .fetch_optional(&self.pool)
        .await?;

        if guild.is_none() {
            let has_commands = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(
                     SELECT 1
                     FROM discord_command_logs
                     WHERE guild_discord_id = $1
                 )",
            )
            .bind(discord_id)
            .fetch_one(&self.pool)
            .await?;
            if !has_commands {
                return Ok(None);
            }
        }

        let (deliveries, settings) = match guild {
            Some(guild) => {
                let deliveries = sqlx::query_as::<
                    _,
                    (DateTime<Utc>, String, bool, i32, String, Option<String>),
                >(
                    "SELECT attempts.created_at, attempts.delivery_type, attempts.success,
                            attempts.status_code, attempts.result,
                            (SELECT string_agg(broadcast_games.display_name, ', '
                                               ORDER BY broadcast_games.starts_at,
                                                        broadcast_games.game_id)
                             FROM broadcast_games
                             WHERE broadcast_games.broadcast_id = attempts.broadcast_id)
                     FROM broadcast_delivery_attempts AS attempts
                     WHERE attempts.guild_id = $1
                     ORDER BY attempts.created_at DESC
                     LIMIT 50",
                )
                .bind(&guild.id)
                .fetch_all(&self.pool)
                .await?
                .into_iter()
                .map(
                    |(created_at, delivery_type, is_success, status_code, result, games)| {
                        SupportDelivery {
                            created_at,
                            delivery_type,
                            is_success,
                            status_code,
                            result,
                            games,
                        }
                    },
                )
                .collect();

                (
                    deliveries,
                    Some(SupportGuildSettings {
                        channel_id: guild.channel_id,
                        thread_id: guild.thread_id,
                        role_id: guild.role_id,
                        webhook_id: guild.webhook_id,
                        language_code: guild.language_code,
                        currency_code: guild.currency_code,
                        channel_updated_at: guild.channel_updated_at,
                        created_at: guild.created_at,
                    }),
                )
            }
            None => (Vec::new(), None),
        };

        let config_only = matches!(command_filter, SupportCommandFilter::ConfigOnly);
        let total = sqlx::query_scalar::<_, i64>(
            "SELECT count(*)
             FROM discord_command_logs
             WHERE guild_discord_id = $1
               AND (NOT $2 OR command LIKE 'set %' OR command LIKE 'remove %')",
        )
        .bind(discord_id)
        .bind(config_only)
        .fetch_one(&self.pool)
        .await?;
        let page = clamp_support_page(page, total);
        let offset = i64::from(page - 1) * i64::from(SUPPORT_COMMANDS_PER_PAGE);

        let commands = sqlx::query_as::<_, (DateTime<Utc>, String, String, Option<String>)>(
            "SELECT created_at, command, sender_id, guild_discord_id
             FROM discord_command_logs
             WHERE guild_discord_id = $1
               AND (NOT $2 OR command LIKE 'set %' OR command LIKE 'remove %')
             ORDER BY created_at DESC, id DESC
             LIMIT $3 OFFSET $4",
        )
        .bind(discord_id)
        .bind(config_only)
        .bind(i64::from(SUPPORT_COMMANDS_PER_PAGE))
        .bind(offset)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(
            |(created_at, command, sender_id, guild_discord_id)| SupportCommand {
                created_at,
                command,
                sender_id,
                guild_discord_id,
            },
        )
        .collect();

        Ok(Some(SupportGuild {
            discord_id: discord_id.to_owned(),
            settings,
            deliveries,
            commands: SupportCommandPage {
                commands,
                total,
                page,
            },
        }))
    }

    #[tracing::instrument(name = "data::support_user", level = "debug", skip_all)]
    async fn support_user(
        &self,
        user_id: &str,
        command_filter: SupportCommandFilter,
        page: u32,
    ) -> Result<Option<SupportUser>, DashboardReadError> {
        let has_commands = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(
                 SELECT 1
                 FROM discord_command_logs
                 WHERE sender_id = $1
             )",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        if !has_commands {
            return Ok(None);
        }

        let guild_ids = sqlx::query_scalar(
            "SELECT guild_discord_id
             FROM discord_command_logs
             WHERE sender_id = $1
               AND guild_discord_id IS NOT NULL
             GROUP BY guild_discord_id
             ORDER BY max(created_at) DESC
             LIMIT 100",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;

        let config_only = matches!(command_filter, SupportCommandFilter::ConfigOnly);
        let total = sqlx::query_scalar::<_, i64>(
            "SELECT count(*)
             FROM discord_command_logs
             WHERE sender_id = $1
               AND (NOT $2 OR command LIKE 'set %' OR command LIKE 'remove %')",
        )
        .bind(user_id)
        .bind(config_only)
        .fetch_one(&self.pool)
        .await?;
        let page = clamp_support_page(page, total);
        let offset = i64::from(page - 1) * i64::from(SUPPORT_COMMANDS_PER_PAGE);

        let commands = sqlx::query_as::<_, (DateTime<Utc>, String, String, Option<String>)>(
            "SELECT created_at, command, sender_id, guild_discord_id
             FROM discord_command_logs
             WHERE sender_id = $1
               AND (NOT $2 OR command LIKE 'set %' OR command LIKE 'remove %')
             ORDER BY created_at DESC, id DESC
             LIMIT $3 OFFSET $4",
        )
        .bind(user_id)
        .bind(config_only)
        .bind(i64::from(SUPPORT_COMMANDS_PER_PAGE))
        .bind(offset)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(
            |(created_at, command, sender_id, guild_discord_id)| SupportCommand {
                created_at,
                command,
                sender_id,
                guild_discord_id,
            },
        )
        .collect();

        Ok(Some(SupportUser {
            guild_ids,
            commands: SupportCommandPage {
                commands,
                total,
                page,
            },
        }))
    }

    #[tracing::instrument(name = "data::completed_broadcasts", level = "debug", skip_all)]
    async fn completed_broadcasts(&self) -> Result<Vec<CompletedBroadcast>, DashboardReadError> {
        Ok(
            sqlx::query_as::<_, (DateTime<Utc>, Option<String>, i64, i64)>(
                "SELECT COALESCE(broadcasts.completed_at, broadcasts.created_at) AS finished_at,
                        (SELECT string_agg(broadcast_games.display_name, ', '
                                           ORDER BY broadcast_games.starts_at,
                                                    broadcast_games.game_id)
                         FROM broadcast_games
                         WHERE broadcast_games.broadcast_id = broadcasts.id),
                        COALESCE(broadcasts.sent_count, 0),
                        COALESCE(broadcasts.failed_count, 0)
                            + COALESCE(broadcasts.disabled_count, 0)
                 FROM broadcasts
                 WHERE broadcasts.status = 'completed'
                 ORDER BY finished_at DESC
                 LIMIT 20",
            )
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(
                |(completed_at, games, sent_count, failed_count)| CompletedBroadcast {
                    completed_at,
                    games,
                    sent_count,
                    failed_count,
                },
            )
            .collect(),
        )
    }
}

fn clamp_support_page(page: u32, total: i64) -> u32 {
    let page_count = (total.max(0) as u64)
        .div_ceil(u64::from(SUPPORT_COMMANDS_PER_PAGE))
        .max(1);
    page.clamp(1, page_count.min(u64::from(u32::MAX)) as u32)
}

fn dashboard_games_from_rows(rows: Vec<DashboardGameRow>) -> Vec<DashboardGame> {
    let mut games = Vec::<DashboardGame>::new();
    let mut indexes = HashMap::<String, usize>::new();
    for row in rows {
        let index = match indexes.get(&row.id) {
            Some(index) => *index,
            None => {
                let index = games.len();
                indexes.insert(row.id.clone(), index);
                games.push(DashboardGame {
                    id: row.id,
                    name: row.name,
                    display_name: row.display_name,
                    image_url: row.image_url,
                    path: row.path,
                    store_id: row.store_id,
                    starts_at: row.starts_at,
                    ends_at: row.ends_at,
                    approved_at: row.approved_at,
                    rejected_at: row.rejected_at,
                    is_broadcast: row.is_broadcast,
                    availability: row.availability,
                    content_version: row.content_version,
                    giveaway_version: row.giveaway_version,
                    prices: Vec::new(),
                });
                index
            }
        };
        if let (Some(currency_code), Some(amount_minor)) = (row.currency_code, row.amount_minor) {
            games[index].prices.push(DashboardGamePrice {
                currency_code,
                amount_minor,
            });
        }
    }
    games
}
