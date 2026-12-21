use super::Data;

pub struct BroadcastTargetMetricRow {
    pub delivery_type: String,
    pub status: String,
    pub count: u64,
}

pub struct ConfiguredGuildCounts {
    pub webhook: u64,
    pub message: u64,
}

impl Data {
    pub async fn active_broadcast_target_counts(
        &self,
    ) -> Result<Vec<BroadcastTargetMetricRow>, sqlx::Error> {
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT targets.delivery_type, targets.status, count(*)
             FROM broadcast_targets AS targets
             WHERE targets.broadcast_id = (
                 SELECT id
                 FROM broadcasts
                 WHERE status IN ('queued', 'running')
                 ORDER BY created_at
                 LIMIT 1
             )
             GROUP BY targets.delivery_type, targets.status",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(delivery_type, status, count)| BroadcastTargetMetricRow {
                delivery_type,
                status,
                count: count.max(0) as u64,
            })
            .collect())
    }

    pub async fn configured_guild_counts(&self) -> Result<ConfiguredGuildCounts, sqlx::Error> {
        let (webhook, message): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE webhook_id IS NOT NULL AND webhook_token IS NOT NULL),
                    count(*) FILTER (
                        WHERE (webhook_id IS NULL OR webhook_token IS NULL)
                          AND channel_id IS NOT NULL
                    )
             FROM discord_guilds",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(ConfiguredGuildCounts {
            webhook: webhook.max(0) as u64,
            message: message.max(0) as u64,
        })
    }
}
