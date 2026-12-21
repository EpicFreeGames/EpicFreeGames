#[cfg(test)]
use chrono::{DateTime, Utc};
use sqlx::{PgPool, postgres::PgPoolOptions};
use thiserror::Error;

use crate::clock::Clock;

mod admin_notifications;
mod broadcasts;
mod dashboard;
mod dashboard_sessions;
mod deliveries;
mod discord_guard;
mod game_reviews;
mod health;
mod imports;
mod interactions;
mod legacy_deliveries;
mod metrics;
mod push_subscriptions;
mod webhook_deliveries;
mod workflow;

#[cfg(test)]
#[derive(Debug, sqlx::FromRow)]
pub struct AdminNotificationState {
    pub attempt_count: i32,
    pub sent_at: Option<DateTime<Utc>>,
    pub failed_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

#[derive(Clone)]
pub struct Data {
    pool: PgPool,
    clock: Clock,
}

#[derive(Debug, Error)]
#[error("could not connect to Postgres")]
pub struct DataConnectError {
    #[source]
    source: sqlx::Error,
}

#[derive(Debug, Error)]
#[error("database migration failed")]
pub struct DataMigrationError {
    #[source]
    source: sqlx::migrate::MigrateError,
}

impl Data {
    #[cfg(test)]
    pub fn from_pool(pool: PgPool) -> Self {
        Self::new(pool, Clock::System)
    }

    #[cfg(test)]
    pub fn new(pool: PgPool, clock: Clock) -> Self {
        Self { pool, clock }
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub async fn connect(
        database_url: &str,
        max_connections: u32,
        clock: Clock,
    ) -> Result<Self, DataConnectError> {
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(std::time::Duration::from_secs(10))
            .connect(database_url)
            .await
            .map_err(|source| DataConnectError { source })?;
        Ok(Self { pool, clock })
    }

    pub async fn migrate(&self) -> Result<(), DataMigrationError> {
        sqlx::migrate!()
            .run(&self.pool)
            .await
            .map_err(|source| DataMigrationError { source })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration as StdDuration;

    use chrono::{Duration, Utc};

    use super::Data;
    use crate::broadcast::{BroadcastCandidate, StartBroadcast, StartBroadcastResult};
    use crate::game_review::{GameReview, review_game};
    use crate::imports::{Game as ImportedGame, Import as GameImport, Price as ImportedPrice};
    use crate::push::PushSubscription;
    use crate::{
        auth::DashboardSessionStore,
        dashboard::{DashboardGame, DashboardReadStore, SupportCommandFilter},
        delivery::DeliveryStatus,
        legacy_sender::{
            LegacyDeliveryStore, MessageClaimResult, MessageTarget, MessageTargetResult,
        },
        push::PushSubscriptionStore,
        webhook_sender::{
            WebhookClaimResult, WebhookDeliveryStore, WebhookTarget, WebhookTargetResult,
        },
    };

    #[sqlx::test(migrations = "./migrations")]
    async fn dashboard_session_can_be_loaded_and_deleted(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let token_hash = [7_u8; 32];
        let expires_at = data
            .create_dashboard_session("session", &token_hash, "123")
            .await
            .unwrap();
        let lifetime = expires_at - chrono::Utc::now();

        assert!(lifetime > chrono::Duration::days(14) - chrono::Duration::seconds(5));
        assert!(lifetime < chrono::Duration::days(14) + chrono::Duration::seconds(5));
        let user_id = data
            .dashboard_session_user(&token_hash)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user_id, "123");
        assert!(
            data.dashboard_session_user(&[8_u8; 32])
                .await
                .unwrap()
                .is_none()
        );

        data.delete_dashboard_session(&token_hash).await.unwrap();
        assert!(
            data.dashboard_session_user(&token_hash)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn broadcast_without_destinations_does_not_consume_games(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        import_game(&data, game("Original", "original.jpg", 2999)).await;
        let dashboard_game = data.dashboard_games(None, 1).await.unwrap().games.remove(0);
        approve_game(&data, &dashboard_game.id).await;
        let candidate = BroadcastCandidate {
            game_id: dashboard_game.id.clone(),
            content_version: dashboard_game.content_version,
            giveaway_version: dashboard_game.giveaway_version,
        };
        assert_eq!(
            crate::broadcast::start_broadcast(
                &data,
                StartBroadcast {
                    candidates: vec![candidate],
                    game_ids: vec![dashboard_game.id.clone()],
                    approved_by: "admin".to_owned(),
                },
            )
            .await
            .unwrap(),
            StartBroadcastResult::NoDestinations
        );
        assert!(data.current_broadcast().await.unwrap().is_none());
        assert_eq!(data.eligible_broadcast_games().await.unwrap().len(), 1);
    }

    #[sqlx::test(
        migrations = "./migrations",
        fixtures("../tests/fixtures/webhook_sender_guild.sql")
    )]
    async fn stale_game_selection_does_not_start_a_broadcast(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let game = ready_game(&data, "changed-game").await;

        let result = crate::broadcast::start_broadcast(
            &data,
            StartBroadcast {
                candidates: vec![BroadcastCandidate {
                    game_id: game.id.clone(),
                    content_version: game.content_version + 1,
                    giveaway_version: game.giveaway_version,
                }],
                game_ids: vec![game.id],
                approved_by: "admin".to_owned(),
            },
        )
        .await
        .unwrap();

        assert_eq!(result, StartBroadcastResult::SelectionChanged);
        assert!(data.current_broadcast().await.unwrap().is_none());
    }

    #[sqlx::test(
        migrations = "./migrations",
        fixtures("../tests/fixtures/webhook_sender_guild.sql")
    )]
    async fn reclaimed_target_rejects_the_old_workers_result(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let game = ready_game(&data, "leased-game").await;
        start_test_broadcast(&data, &game).await;

        let old_batch = data
            .claim_webhook_targets(
                "old-worker",
                1,
                StdDuration::ZERO,
                crate::delivery::DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .unwrap();
        let new_batch = data
            .claim_webhook_targets(
                "new-worker",
                1,
                StdDuration::from_secs(60),
                crate::delivery::DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            data.finish_webhook_claims(&[WebhookClaimResult {
                lease_owner: "old-worker".to_owned(),
                result: target_result(
                    old_batch.targets[0].clone(),
                    DeliveryStatus::Succeeded,
                    Some(204),
                ),
            }])
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            data.finish_webhook_claims(&[WebhookClaimResult {
                lease_owner: "new-worker".to_owned(),
                result: target_result(
                    new_batch.targets[0].clone(),
                    DeliveryStatus::Succeeded,
                    Some(204),
                ),
            }])
            .await
            .unwrap(),
            1
        );
        crate::broadcast::advance_broadcasts(&data).await.unwrap();
        assert!(data.current_broadcast().await.unwrap().is_none());
    }

    #[sqlx::test(
        migrations = "./migrations",
        fixtures("../tests/fixtures/webhook_sender_guild.sql")
    )]
    async fn old_webhook_failure_does_not_remove_a_rotated_webhook(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let game = ready_game(&data, "old-webhook-game").await;
        start_test_broadcast(&data, &game).await;
        let old_batch = data
            .claim_webhook_targets(
                "worker",
                1,
                StdDuration::from_secs(60),
                crate::delivery::DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .unwrap();

        sqlx::query(
            "UPDATE discord_guilds
             SET webhook_id = 'rotated-webhook', webhook_token = 'rotated-token'
             WHERE id = 'webhook-sender-guild'",
        )
        .execute(&data.pool)
        .await
        .unwrap();
        assert_eq!(
            data.finish_webhook_claims(&[WebhookClaimResult {
                lease_owner: "worker".to_owned(),
                result: target_result(
                    old_batch.targets[0].clone(),
                    DeliveryStatus::Disabled,
                    Some(404),
                ),
            }])
            .await
            .unwrap(),
            1
        );
        crate::broadcast::advance_broadcasts(&data).await.unwrap();

        let next_game = ready_game(&data, "rotated-webhook-game").await;
        start_test_broadcast(&data, &next_game).await;
        let next_batch = data
            .claim_webhook_targets(
                "next-worker",
                1,
                StdDuration::from_secs(60),
                crate::delivery::DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next_batch.targets[0].webhook_id, "rotated-webhook");
        assert_eq!(next_batch.targets[0].webhook_token, "rotated-token");
    }

    #[sqlx::test(
        migrations = "./migrations",
        fixtures("../tests/fixtures/message_sender_guild.sql")
    )]
    async fn old_message_failure_does_not_remove_a_changed_channel(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let game = ready_game(&data, "old-message-game").await;
        start_test_broadcast(&data, &game).await;
        let old_batch = data
            .claim_message_targets(
                "worker",
                1,
                StdDuration::from_secs(60),
                crate::delivery::DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .unwrap();

        sqlx::query(
            "UPDATE discord_guilds
             SET channel_id = 'changed-channel', thread_id = NULL
             WHERE id = 'message-sender-guild'",
        )
        .execute(&data.pool)
        .await
        .unwrap();
        assert_eq!(
            data.finish_message_claims(&[MessageClaimResult {
                lease_owner: "worker".to_owned(),
                result: message_target_result(
                    old_batch.targets[0].clone(),
                    DeliveryStatus::Disabled,
                    Some(404),
                ),
            }])
            .await
            .unwrap(),
            1
        );
        crate::broadcast::advance_broadcasts(&data).await.unwrap();

        let next_game = ready_game(&data, "changed-channel-game").await;
        start_test_broadcast(&data, &next_game).await;
        let next_batch = data
            .claim_message_targets(
                "next-worker",
                1,
                StdDuration::from_secs(60),
                crate::delivery::DELIVERY_TIMEOUT,
                false,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next_batch.targets[0].channel_id, "changed-channel");
        assert_eq!(next_batch.targets[0].thread_id, None);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_later_free_period_gets_a_new_giveaway_version(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        import_game(&data, game("Game", "game.jpg", 0)).await;
        let first = data.dashboard_games(None, 1).await.unwrap().games.remove(0);

        let mut extended = game("Game", "game.jpg", 0);
        extended.ends_at = Utc::now() + Duration::days(2);
        import_game(&data, extended).await;
        let same_giveaway = data.dashboard_games(None, 1).await.unwrap().games.remove(0);
        assert_eq!(same_giveaway.giveaway_version, first.giveaway_version);

        let mut later = game("Game", "game.jpg", 0);
        later.starts_at = Utc::now() + Duration::days(3);
        later.ends_at = Utc::now() + Duration::days(4);
        import_game(&data, later).await;
        let next_giveaway = data.dashboard_games(None, 1).await.unwrap().games.remove(0);
        assert_eq!(next_giveaway.giveaway_version, first.giveaway_version + 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn empty_review_prompt_closes_and_can_open_again(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        import_game(&data, game("Game", "game.jpg", 0)).await;
        let game_id = data
            .dashboard_games(None, 1)
            .await
            .unwrap()
            .games
            .remove(0)
            .id;
        approve_game(&data, &game_id).await;
        assert!(data.current_broadcast().await.unwrap().is_none());
        let mut expired = game("Game", "game.jpg", 0);
        expired.starts_at = Utc::now() - Duration::days(2);
        expired.ends_at = Utc::now() - Duration::days(1);
        import_game(&data, expired).await;
        assert!(data.eligible_broadcast_games().await.unwrap().is_empty());
        let open_prompts = "SELECT count(*) FROM broadcast_review_prompts WHERE closed_at IS NULL";
        let open_count: i64 = sqlx::query_scalar(open_prompts)
            .fetch_one(&data.pool)
            .await
            .unwrap();
        assert_eq!(open_count, 0);
        assert!(data.ensure_broadcast_prompt().await.unwrap().is_none());

        import_game(&data, game("Game", "game.jpg", 0)).await;
        approve_game(&data, &game_id).await;
        let open_count: i64 = sqlx::query_scalar(open_prompts)
            .fetch_one(&data.pool)
            .await
            .unwrap();
        assert_eq!(open_count, 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn undoing_the_last_approval_closes_the_review_prompt(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let game = ready_game(&data, "game").await;
        let open_prompts = "SELECT count(*) FROM broadcast_review_prompts WHERE closed_at IS NULL";
        let open_prompt_count: i64 = sqlx::query_scalar(open_prompts)
            .fetch_one(&data.pool)
            .await
            .unwrap();
        assert_eq!(open_prompt_count, 1);

        review_game(&data, GameReview::UndoReview { game_id: game.id })
            .await
            .unwrap();

        assert!(data.eligible_broadcast_games().await.unwrap().is_empty());
        let open_prompt_count: i64 = sqlx::query_scalar(open_prompts)
            .fetch_one(&data.pool)
            .await
            .unwrap();
        assert_eq!(open_prompt_count, 0);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn push_subscription_can_be_saved_updated_and_deleted(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let mut subscription = PushSubscription {
            discord_user_id: "123".to_owned(),
            endpoint: "https://push.example/subscription".to_owned(),
            p256dh: "first-key".to_owned(),
            auth: "first-auth".to_owned(),
        };
        data.save_push_subscription(&subscription).await.unwrap();

        subscription.p256dh = "next-key".to_owned();
        subscription.auth = "next-auth".to_owned();
        data.save_push_subscription(&subscription).await.unwrap();

        let subscriptions = data.push_subscriptions().await.unwrap();
        assert_eq!(subscriptions.len(), 1);
        assert_eq!(subscriptions[0].endpoint, subscription.endpoint);
        assert_eq!(subscriptions[0].p256dh, "next-key");
        assert_eq!(subscriptions[0].auth, "next-auth");

        data.delete_push_subscription(&subscription.endpoint)
            .await
            .unwrap();
        assert!(data.push_subscriptions().await.unwrap().is_empty());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn import_drops_prices_in_unsupported_currencies(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let mut input = game("Game", "game.jpg", 2999);
        input.prices.push(ImportedPrice {
            currency_code: "CHF".to_owned(),
            amount_minor: 2999,
        });
        import_game(&data, input).await;

        let games = data.dashboard_games(None, 1).await.unwrap().games;
        let currencies = games[0]
            .prices
            .iter()
            .map(|price| price.currency_code.as_str())
            .collect::<Vec<_>>();
        assert_eq!(currencies, ["USD"]);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn dashboard_games_are_paged(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let games = (0..51)
            .map(|index| ImportedGame {
                name: format!("game-{index}"),
                ..game(&format!("Game {index}"), "game.jpg", 2999)
            })
            .collect();
        crate::imports::import_games(&data, GameImport { games })
            .await
            .unwrap();
        let first = data.dashboard_games(None, 1).await.unwrap();
        approve_game(&data, &first.games[0].id).await;

        let first = data.dashboard_games(None, 1).await.unwrap();
        let second = data.dashboard_games(None, 2).await.unwrap();
        assert_eq!(first.games.len(), 50);
        assert_eq!(second.games.len(), 1);
        assert_eq!(
            (
                second.total,
                second.pending,
                second.approved,
                second.rejected
            ),
            (51, 50, 1, 0)
        );
        assert!(second.games[0].approved_at.is_some());
        assert!(first.games.iter().all(|game| game.prices.len() == 1));
    }

    fn game(display_name: &str, image: &str, amount_minor: i64) -> ImportedGame {
        ImportedGame {
            name: "stable-game".to_owned(),
            display_name: display_name.to_owned(),
            image_url: format!("https://images.example/{image}"),
            path: format!("/p/{}", display_name.to_lowercase().replace(' ', "-")),
            starts_at: Utc::now() - Duration::hours(1),
            ends_at: Utc::now() + Duration::days(1),
            prices: vec![ImportedPrice {
                currency_code: "USD".to_owned(),
                amount_minor,
            }],
        }
    }

    async fn import_game(data: &Data, game: ImportedGame) {
        crate::imports::import_games(data, GameImport { games: vec![game] })
            .await
            .unwrap();
    }

    async fn approve_game(data: &Data, game_id: &str) {
        review_game(
            data,
            GameReview::ApproveGame {
                game_id: game_id.to_owned(),
            },
        )
        .await
        .unwrap();
    }

    async fn ready_game(data: &Data, name: &str) -> DashboardGame {
        let mut input = game(name, &format!("{name}.jpg"), 2999);
        input.name = name.to_owned();
        import_game(data, input).await;
        let game = data
            .dashboard_games(None, 1)
            .await
            .unwrap()
            .games
            .into_iter()
            .find(|game| game.name == name)
            .unwrap();
        approve_game(data, &game.id).await;
        game
    }

    async fn start_test_broadcast(data: &Data, game: &DashboardGame) {
        assert_eq!(
            crate::broadcast::start_broadcast(
                data,
                StartBroadcast {
                    candidates: vec![BroadcastCandidate {
                        game_id: game.id.clone(),
                        content_version: game.content_version,
                        giveaway_version: game.giveaway_version,
                    }],
                    game_ids: vec![game.id.clone()],
                    approved_by: "admin".to_owned(),
                },
            )
            .await
            .unwrap(),
            StartBroadcastResult::Started
        );
    }

    fn target_result(
        target: WebhookTarget,
        status: DeliveryStatus,
        status_code: Option<i32>,
    ) -> WebhookTargetResult {
        WebhookTargetResult {
            attempt_id: uuid::Uuid::now_v7().to_string(),
            broadcast_id: target.broadcast_id,
            guild_id: target.guild_id,
            webhook_id: target.webhook_id,
            webhook_token: target.webhook_token,
            next_message_index: target.next_message_index,
            status,
            status_code,
            detail: "test result".to_owned(),
            retry_after: StdDuration::ZERO,
        }
    }

    fn message_target_result(
        target: MessageTarget,
        status: DeliveryStatus,
        status_code: Option<i32>,
    ) -> MessageTargetResult {
        MessageTargetResult {
            attempt_id: uuid::Uuid::now_v7().to_string(),
            broadcast_id: target.broadcast_id,
            guild_id: target.guild_id,
            channel_id: target.channel_id,
            thread_id: target.thread_id,
            next_message_index: target.next_message_index,
            status,
            status_code,
            detail: "test result".to_owned(),
            retry_after: StdDuration::ZERO,
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn legacy_disable_does_not_wipe_guild_upgraded_to_webhook(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool.clone());
        sqlx::query(
            "INSERT INTO discord_guilds (id, discord_id, channel_id, created_at)
             VALUES ('guild-1', '100', 'channel-1', $1)",
        )
        .bind(data.clock.utc())
        .execute(&pool)
        .await
        .unwrap();
        let game = ready_game(&data, "upgraded-game").await;
        start_test_broadcast(&data, &game).await;

        let batch = data
            .claim_message_targets(
                "worker-1",
                10,
                StdDuration::from_secs(60),
                StdDuration::from_secs(600),
                false,
            )
            .await
            .unwrap()
            .unwrap();
        let target = batch.targets.into_iter().next().unwrap();

        sqlx::query(
            "UPDATE discord_guilds
             SET webhook_id = 'webhook-1', webhook_token = 'secret-token'
             WHERE id = 'guild-1'",
        )
        .execute(&pool)
        .await
        .unwrap();

        data.finish_message_claims(&[MessageClaimResult {
            lease_owner: "worker-1".to_owned(),
            result: message_target_result(target, DeliveryStatus::Disabled, Some(403)),
        }])
        .await
        .unwrap();

        let (channel_id, webhook_id, webhook_token): (
            Option<String>,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT channel_id, webhook_id, webhook_token
             FROM discord_guilds
             WHERE id = 'guild-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(channel_id.as_deref(), Some("channel-1"));
        assert_eq!(webhook_id.as_deref(), Some("webhook-1"));
        assert_eq!(webhook_token.as_deref(), Some("secret-token"));
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn support_queries_filter_and_paginate_commands(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool.clone());
        let base = chrono::Utc::now();

        for i in 0..55_i64 {
            let command = if i % 10 == 0 { "set channel" } else { "free" };
            let guild_id = if i == 54 {
                None
            } else {
                Some("guild-unconfigured")
            };
            sqlx::query(
                "INSERT INTO discord_command_logs (id, command, sender_id, guild_discord_id, created_at)
                 VALUES ($1, $2, 'user-1', $3, $4)",
            )
            .bind(format!("cmd-{i:03}"))
            .bind(command)
            .bind(guild_id)
            .bind(base + chrono::Duration::seconds(i))
            .execute(&pool)
            .await
            .unwrap();
        }

        let guild_page_1 = data
            .support_guild("guild-unconfigured", SupportCommandFilter::All, 1)
            .await
            .unwrap()
            .unwrap();
        assert!(guild_page_1.settings.is_none());
        assert_eq!(guild_page_1.commands.total, 54);
        assert_eq!(guild_page_1.commands.commands.len(), 50);

        let guild_page_2 = data
            .support_guild("guild-unconfigured", SupportCommandFilter::All, 2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(guild_page_2.commands.total, 54);
        assert_eq!(guild_page_2.commands.commands.len(), 4);

        let guild_config = data
            .support_guild("guild-unconfigured", SupportCommandFilter::ConfigOnly, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(guild_config.commands.total, 6);
        assert!(
            guild_config
                .commands
                .commands
                .iter()
                .all(|cmd| cmd.command == "set channel")
        );

        let user_page_1 = data
            .support_user("user-1", SupportCommandFilter::All, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user_page_1.guild_ids, vec!["guild-unconfigured"]);
        assert_eq!(user_page_1.commands.total, 55);
        assert_eq!(user_page_1.commands.commands.len(), 50);
        assert_eq!(user_page_1.commands.commands[0].guild_discord_id, None);

        let user_config = data
            .support_user("user-1", SupportCommandFilter::ConfigOnly, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user_config.commands.total, 6);
        assert_eq!(user_config.commands.commands.len(), 6);

        assert!(
            data.support_user("unknown-user", SupportCommandFilter::All, 1)
                .await
                .unwrap()
                .is_none()
        );
    }
}
