use std::collections::HashMap;

use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use super::{Data, workflow::lock_broadcast_workflow};
use crate::imports::{
    CurrentGame, CurrentGames, DecideImport, Game, ImportStore, ImportStoreError, ImportSummary,
};

#[derive(sqlx::FromRow)]
struct ExistingGameRow {
    id: String,
    name: String,
    display_name: String,
    image_url: String,
    path: String,
    starts_at: chrono::DateTime<chrono::Utc>,
    ends_at: chrono::DateTime<chrono::Utc>,
    currency_code: Option<String>,
    amount_minor: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct GameId {
    id: String,
    name: String,
}

#[async_trait::async_trait]
impl ImportStore for Data {
    #[tracing::instrument(name = "data::update_import", level = "info", skip_all)]
    async fn update_import(
        &self,
        games: &[Game],
        decide: DecideImport,
    ) -> Result<ImportSummary, ImportStoreError> {
        self.update_import_transaction(games, decide)
            .await
            .map_err(ImportStoreError::new)
    }
}

impl Data {
    async fn update_import_transaction(
        &self,
        games: &[Game],
        decide: DecideImport,
    ) -> Result<ImportSummary, sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        lock_broadcast_workflow(&mut transaction).await?;
        let now = self.clock.utc();

        let names = games
            .iter()
            .map(|game| game.name.as_str())
            .collect::<Vec<_>>();
        let rows = sqlx::query_as::<_, ExistingGameRow>(
            "SELECT games.id, games.name, games.display_name, games.image_url,
                    games.path, games.starts_at, games.ends_at,
                    game_prices.currency_code, game_prices.amount_minor
             FROM games
             LEFT JOIN game_prices ON game_prices.game_id = games.id
             WHERE games.store_id = 'epic_games' AND games.name = ANY($1)
             ORDER BY games.name, game_prices.currency_code",
        )
        .bind(&names)
        .fetch_all(&mut *transaction)
        .await?;
        let mut current_ids = HashMap::new();
        let mut existing = CurrentGames::new();
        for row in rows {
            current_ids
                .entry(row.name.clone())
                .or_insert_with(|| row.id.clone());
            let game = existing.entry(row.name).or_insert_with(|| CurrentGame {
                display_name: row.display_name,
                image_url: row.image_url,
                path: row.path,
                starts_at: row.starts_at,
                ends_at: row.ends_at,
                prices: HashMap::new(),
            });
            if let (Some(currency), Some(amount_minor)) = (row.currency_code, row.amount_minor) {
                game.prices.insert(currency, amount_minor);
            }
        }

        let plan = decide(games, &existing);
        let summary = plan.summary();
        let mut persisted_games = current_ids;
        let dirty_names = plan
            .created_names
            .iter()
            .chain(plan.changed_names.iter())
            .map(String::as_str)
            .collect::<std::collections::HashSet<_>>();
        let dirty_games = games
            .iter()
            .filter(|game| dirty_names.contains(game.name.as_str()))
            .collect::<Vec<_>>();

        if !dirty_games.is_empty() {
            let mut game_ids = HashMap::with_capacity(dirty_games.len());
            for game in &dirty_games {
                let id = persisted_games
                    .get(&game.name)
                    .cloned()
                    .unwrap_or_else(|| Uuid::now_v7().to_string());
                game_ids.insert(game.name.clone(), id);
            }

            let mut game_query = QueryBuilder::<Postgres>::new(
                "INSERT INTO games
                 (id, name, display_name, image_url, starts_at, ends_at, path, store_id, created_at) ",
            );
            game_query.push_values(&dirty_games, |mut values, game| {
                values
                    .push_bind(&game_ids[&game.name])
                    .push_bind(&game.name)
                    .push_bind(&game.display_name)
                    .push_bind(&game.image_url)
                    .push_bind(game.starts_at)
                    .push_bind(game.ends_at)
                    .push_bind(&game.path)
                    .push_bind("epic_games")
                    .push_bind(now);
            });
            game_query.push(
                " ON CONFLICT (store_id, name) DO UPDATE
                  SET display_name = excluded.display_name,
                      image_url = excluded.image_url,
                      starts_at = excluded.starts_at,
                      ends_at = excluded.ends_at,
                      path = excluded.path
                  RETURNING id, name",
            );
            for game in game_query
                .build_query_as::<GameId>()
                .fetch_all(&mut *transaction)
                .await?
            {
                persisted_games.insert(game.name, game.id);
            }

            let prices = dirty_games
                .iter()
                .flat_map(|game| game.prices.iter().map(move |price| (*game, price)))
                .collect::<Vec<_>>();
            if !prices.is_empty() {
                let mut price_query = QueryBuilder::<Postgres>::new(
                    "INSERT INTO game_prices
                     (id, amount_minor, currency_code, game_id) ",
                );
                price_query.push_values(prices, |mut values, (game, price)| {
                    values
                        .push_bind(Uuid::now_v7().to_string())
                        .push_bind(price.amount_minor)
                        .push_bind(&price.currency_code)
                        .push_bind(&persisted_games[&game.name]);
                });
                price_query.push(
                    " ON CONFLICT (game_id, currency_code) DO UPDATE
                      SET amount_minor = excluded.amount_minor",
                );
                price_query.build().execute(&mut *transaction).await?;
            }
        }

        if !plan.changed_names.is_empty() {
            sqlx::query(
                "UPDATE games
                 SET content_version = content_version + 1
                 WHERE store_id = 'epic_games' AND name = ANY($1)",
            )
            .bind(&plan.changed_names)
            .execute(&mut *transaction)
            .await?;
        }

        if !plan.new_giveaway_names.is_empty() {
            sqlx::query(
                "UPDATE games
                 SET giveaway_version = giveaway_version + 1,
                     approved_at = NULL,
                     rejected_at = NULL
                 WHERE store_id = 'epic_games' AND name = ANY($1)",
            )
            .bind(&plan.new_giveaway_names)
            .execute(&mut *transaction)
            .await?;
        }

        if let Some(review) = &plan.review {
            let import_id = Uuid::now_v7().to_string();
            sqlx::query(
                "INSERT INTO game_imports (id, store_id, created_at) VALUES ($1, 'epic_games', $2)",
            )
            .bind(&import_id)
            .bind(now)
            .execute(&mut *transaction)
            .await?;
            let mut import_games = QueryBuilder::<Postgres>::new(
                "INSERT INTO game_import_games (import_id, game_id) ",
            );
            import_games.push_values(&review.game_names, |mut values, name| {
                values
                    .push_bind(&import_id)
                    .push_bind(&persisted_games[name]);
            });
            import_games.build().execute(&mut *transaction).await?;

            sqlx::query(
                "INSERT INTO admin_notifications
                 (id, kind, game_import_id, title, body, path, next_attempt_at, created_at)
                 VALUES ($1, 'import_review', $2, $3, $4, $5, $6, $6)",
            )
            .bind(Uuid::now_v7().to_string())
            .bind(&import_id)
            .bind(review.title)
            .bind(&review.body)
            .bind(review.path(&import_id))
            .bind(now)
            .execute(&mut *transaction)
            .await?;
        }

        super::broadcasts::update_broadcast_prompt(
            &mut transaction,
            now,
            Box::new(crate::broadcast::plan_broadcast_prompt),
        )
        .await?;
        transaction.commit().await?;
        Ok(summary)
    }
}
