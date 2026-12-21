use std::{sync::OnceLock, time::Duration};

use opentelemetry::{
    KeyValue, global,
    metrics::{Counter, Gauge, Histogram, Meter, UpDownCounter},
};
use tokio_util::sync::CancellationToken;

use crate::{data::Data, delivery::DeliveryStatus};

const BROADCAST_POLL_INTERVAL: Duration = Duration::from_secs(60);
const GUILD_POLL_TICKS: u32 = 60;

struct Instruments {
    delivery_results: Counter<u64>,
    delivery_in_flight: UpDownCounter<i64>,
    broadcast_targets: Gauge<u64>,
    discord_requests: Counter<u64>,
    discord_request_duration: Histogram<f64>,
    discord_invalid_requests_window: Gauge<u64>,
    discord_paused: Gauge<u64>,
    discord_blocks: Counter<u64>,
    discord_commands: Counter<u64>,
    guilds_configured: Gauge<u64>,
    game_redirects: Counter<u64>,
    scraper_imports: Counter<u64>,
    scraper_last_import: Gauge<f64>,
    push_sends: Counter<u64>,
}

impl Instruments {
    fn new(meter: &Meter) -> Self {
        Self {
            delivery_results: meter
                .u64_counter("efg_delivery_results_total")
                .with_description("Broadcast delivery results by delivery type and outcome")
                .build(),
            delivery_in_flight: meter
                .i64_up_down_counter("efg_delivery_in_flight")
                .with_description("Active broadcast delivery tasks in flight")
                .build(),
            broadcast_targets: meter
                .u64_gauge("efg_broadcast_targets")
                .with_description("Target counts for the active broadcast")
                .build(),
            discord_requests: meter
                .u64_counter("efg_discord_requests_total")
                .with_description("Outbound Discord HTTP requests by client and status")
                .build(),
            discord_request_duration: meter
                .f64_histogram("efg_discord_request_duration_seconds")
                .with_unit("s")
                .with_boundaries(vec![0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 20.0])
                .with_description("Outbound Discord HTTP request duration")
                .build(),
            discord_invalid_requests_window: meter
                .u64_gauge("efg_discord_invalid_requests_window")
                .with_description("Rolling 10-minute Discord invalid request count")
                .build(),
            discord_paused: meter
                .u64_gauge("efg_discord_paused")
                .with_description("Whether outbound Discord requests are paused by the guard")
                .build(),
            discord_blocks: meter
                .u64_counter("efg_discord_blocks_total")
                .with_description("Discord guard blocks and global rate limits by reason")
                .build(),
            discord_commands: meter
                .u64_counter("efg_discord_commands_total")
                .with_description("Incoming Discord commands by command name and outcome")
                .build(),
            guilds_configured: meter
                .u64_gauge("efg_guilds_configured")
                .with_description("Configured Discord guilds by delivery type")
                .build(),
            game_redirects: meter
                .u64_counter("efg_game_redirects_total")
                .with_description("Game link redirects by target surface")
                .build(),
            scraper_imports: meter
                .u64_counter("efg_scraper_imports_total")
                .with_description("Scraped game import results by outcome")
                .build(),
            scraper_last_import: meter
                .f64_gauge("efg_scraper_last_import_timestamp_seconds")
                .with_unit("s")
                .with_description("Unix timestamp of the last successful scraper import")
                .build(),
            push_sends: meter
                .u64_counter("efg_push_sends_total")
                .with_description("Admin web push delivery results by outcome")
                .build(),
        }
    }
}

fn instruments() -> &'static Instruments {
    static INSTRUMENTS: OnceLock<Instruments> = OnceLock::new();
    INSTRUMENTS.get_or_init(|| Instruments::new(&global::meter("epicfreegames")))
}

pub struct InFlightGuard {
    delivery_type: &'static str,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        instruments()
            .delivery_in_flight
            .add(-1, &[KeyValue::new("delivery_type", self.delivery_type)]);
    }
}

pub fn track_delivery_in_flight(delivery_type: &'static str) -> InFlightGuard {
    instruments()
        .delivery_in_flight
        .add(1, &[KeyValue::new("delivery_type", delivery_type)]);
    InFlightGuard { delivery_type }
}

pub fn record_delivery_result(delivery_type: &'static str, status: DeliveryStatus) {
    let outcome = match status {
        DeliveryStatus::Succeeded => "succeeded",
        DeliveryStatus::Disabled => "disabled",
        DeliveryStatus::Failed => "failed",
        DeliveryStatus::Pending => "retry",
        DeliveryStatus::Deferred => "deferred",
    };
    instruments().delivery_results.add(
        1,
        &[
            KeyValue::new("delivery_type", delivery_type),
            KeyValue::new("outcome", outcome),
        ],
    );
}

pub fn record_discord_request(is_bot: bool, status: &'static str, duration: Duration) {
    let client = if is_bot { "bot" } else { "webhook" };
    let metrics = instruments();
    metrics.discord_requests.add(
        1,
        &[
            KeyValue::new("client", client),
            KeyValue::new("status", status),
        ],
    );
    metrics
        .discord_request_duration
        .record(duration.as_secs_f64(), &[KeyValue::new("client", client)]);
}

pub fn record_discord_guard(invalid_window: u64, is_paused: bool) {
    let metrics = instruments();
    metrics
        .discord_invalid_requests_window
        .record(invalid_window, &[]);
    metrics.discord_paused.record(u64::from(is_paused), &[]);
}

pub fn record_discord_block(reason: &'static str) {
    instruments()
        .discord_blocks
        .add(1, &[KeyValue::new("reason", reason)]);
}

pub fn record_discord_command(command: &'static str, outcome: &'static str) {
    instruments().discord_commands.add(
        1,
        &[
            KeyValue::new("command", command),
            KeyValue::new("outcome", outcome),
        ],
    );
}

pub fn record_game_redirect(target: &'static str) {
    instruments()
        .game_redirects
        .add(1, &[KeyValue::new("target", target)]);
}

pub fn record_scraper_import(created: u64, changed: u64, unchanged: u64, unix_seconds: f64) {
    let metrics = instruments();
    metrics
        .scraper_imports
        .add(created, &[KeyValue::new("outcome", "created")]);
    metrics
        .scraper_imports
        .add(changed, &[KeyValue::new("outcome", "changed")]);
    metrics
        .scraper_imports
        .add(unchanged, &[KeyValue::new("outcome", "unchanged")]);
    metrics.scraper_last_import.record(unix_seconds, &[]);
}

pub fn record_push_sends(succeeded: u64, expired: u64, failed: u64) {
    let metrics = instruments();
    if succeeded > 0 {
        metrics
            .push_sends
            .add(succeeded, &[KeyValue::new("outcome", "succeeded")]);
    }
    if expired > 0 {
        metrics
            .push_sends
            .add(expired, &[KeyValue::new("outcome", "expired")]);
    }
    if failed > 0 {
        metrics
            .push_sends
            .add(failed, &[KeyValue::new("outcome", "failed")]);
    }
}

pub async fn run_db_metrics(data: Data, shutdown: CancellationToken) {
    let clock = data.clock().clone();
    let mut ticks = 0_u32;
    loop {
        let targets = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            result = clock.timeout(
                crate::delivery::STORE_TIMEOUT,
                update_broadcast_targets(&data, instruments()),
            ) => result,
        };
        match targets {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(?error, "could not collect broadcast target metrics"),
            Err(_) => tracing::warn!("timed out collecting broadcast target metrics"),
        }
        if ticks.is_multiple_of(GUILD_POLL_TICKS) {
            let guilds = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                result = clock.timeout(
                    crate::delivery::STORE_TIMEOUT,
                    update_guilds_configured(&data, instruments()),
                ) => result,
            };
            match guilds {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(?error, "could not collect configured guild metrics")
                }
                Err(_) => tracing::warn!("timed out collecting configured guild metrics"),
            }
        }
        ticks = ticks.wrapping_add(1);
        tokio::select! {
            _ = shutdown.cancelled() => return,
            () = clock.sleep(BROADCAST_POLL_INTERVAL) => {}
        }
    }
}

async fn update_broadcast_targets(data: &Data, metrics: &Instruments) -> Result<(), sqlx::Error> {
    let counts = data.active_broadcast_target_counts().await?;
    for delivery_type in ["webhook", "message"] {
        for status in ["pending", "sending", "succeeded", "failed", "disabled"] {
            let count = counts
                .iter()
                .find(|row| row.delivery_type == delivery_type && row.status == status)
                .map_or(0, |row| row.count);
            metrics.broadcast_targets.record(
                count,
                &[
                    KeyValue::new("delivery_type", delivery_type),
                    KeyValue::new("status", status),
                ],
            );
        }
    }
    Ok(())
}

async fn update_guilds_configured(data: &Data, metrics: &Instruments) -> Result<(), sqlx::Error> {
    let counts = data.configured_guild_counts().await?;
    metrics
        .guilds_configured
        .record(counts.webhook, &[KeyValue::new("delivery_type", "webhook")]);
    metrics
        .guilds_configured
        .record(counts.message, &[KeyValue::new("delivery_type", "message")]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_sdk::metrics::{InMemoryMetricExporter, SdkMeterProvider};

    use super::{Instruments, update_broadcast_targets, update_guilds_configured};
    use crate::{
        broadcast::{BroadcastCandidate, StartBroadcast, StartBroadcastResult},
        dashboard::DashboardReadStore,
        data::Data,
        game_review::{GameReview, review_game},
        imports::{Game, Import, Price},
    };

    #[sqlx::test(
        migrations = "./migrations",
        fixtures("../tests/fixtures/webhook_sender_guild.sql")
    )]
    async fn db_metric_collectors_export_active_broadcast_and_guild_counts(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_periodic_exporter(exporter.clone())
            .build();
        let meter = provider.meter("epicfreegames-test");
        let instruments = Instruments::new(&meter);

        let now = data.clock().utc();
        crate::imports::import_games(
            &data,
            Import {
                games: vec![Game {
                    name: "metric-game".to_owned(),
                    display_name: "Metric Game".to_owned(),
                    image_url: "https://images.example/game.jpg".to_owned(),
                    path: "/p/metric-game".to_owned(),
                    starts_at: now - chrono::Duration::hours(1),
                    ends_at: now + chrono::Duration::days(1),
                    prices: vec![Price {
                        currency_code: "USD".to_owned(),
                        amount_minor: 1999,
                    }],
                }],
            },
        )
        .await
        .unwrap();
        let game = data.dashboard_games(None, 1).await.unwrap().games.remove(0);
        review_game(
            &data,
            GameReview::ApproveGame {
                game_id: game.id.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            crate::broadcast::start_broadcast(
                &data,
                StartBroadcast {
                    candidates: vec![BroadcastCandidate {
                        game_id: game.id.clone(),
                        content_version: game.content_version,
                        giveaway_version: game.giveaway_version,
                    }],
                    game_ids: vec![game.id],
                    approved_by: "admin".to_owned(),
                },
            )
            .await
            .unwrap(),
            StartBroadcastResult::Started
        );

        update_broadcast_targets(&data, &instruments).await.unwrap();
        update_guilds_configured(&data, &instruments).await.unwrap();
        provider.force_flush().unwrap();

        let finished = exporter.get_finished_metrics().unwrap();
        let names: Vec<_> = finished
            .iter()
            .flat_map(|resource| resource.scope_metrics())
            .flat_map(|scope| scope.metrics())
            .map(|metric| metric.name().to_owned())
            .collect();
        assert!(names.contains(&"efg_broadcast_targets".to_owned()));
        assert!(names.contains(&"efg_guilds_configured".to_owned()));
        provider.shutdown().unwrap();
    }
}
