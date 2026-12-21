pub mod fake_discord;

use std::sync::Arc;

use chrono::Duration;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::Value;
use sqlx::PgPool;
use tokio_util::task::TaskTracker;

use fake_discord::FakeDiscord;

use crate::{
    clock::Clock,
    config::Environment,
    dashboard::DashboardReadStore,
    data::Data,
    discord::{DiscordBotClient, DiscordState, guard::InvalidRequestGuard},
    game_review::{GameReview, review_game},
    imports::{Game, Import, Price, import_games},
    interactions,
};

pub struct TestApp {
    pub pool: PgPool,
    pub clock: Clock,
    pub data: Data,
    pub discord: FakeDiscord,
    pub bot: DiscordBotClient,
    tasks: TaskTracker,
    discord_key: SigningKey,
    interactions_url: String,
    http: reqwest::Client,
    server: tokio::task::JoinHandle<()>,
}

impl TestApp {
    pub async fn start(pool: PgPool) -> Self {
        Self::start_with_env(pool, Environment::Prod).await
    }

    pub async fn start_with_env(pool: PgPool, env: Environment) -> Self {
        let clock = Clock::fake();
        let data = Data::new(pool.clone(), clock.clone());
        let discord = FakeDiscord::start().await;
        let guard = InvalidRequestGuard::new(clock.clone());
        guard.load(&data).await.unwrap();
        let bot = DiscordBotClient::with_origin_and_state(
            discord.origin.clone(),
            "test-token",
            DiscordState::new(guard, clock.clone()),
        );
        let discord_key = SigningKey::from_bytes(&[7; 32]);
        let tasks = TaskTracker::new();
        let router = interactions::router(
            env,
            discord_key.verifying_key().to_bytes(),
            Arc::new(data.clone()),
            bot.clone(),
            tasks.clone(),
            false,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            topcoat::serve(listener, router).await.unwrap();
        });
        Self {
            pool,
            clock,
            data,
            discord,
            bot,
            tasks,
            discord_key,
            interactions_url: format!("http://{address}/interactions"),
            http: reqwest::Client::new(),
            server,
        }
    }

    pub async fn wait_tasks(&self) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !self.tasks.is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for interaction tasks"
            );
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    }

    pub async fn interaction(&self, body: &Value) -> Value {
        let response = self.interaction_signed_by(&self.discord_key, body).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        response.json().await.unwrap()
    }

    pub async fn interaction_signed_by(&self, key: &SigningKey, body: &Value) -> reqwest::Response {
        self.interaction_signed_at(key, self.clock.utc().timestamp(), body)
            .await
    }

    pub async fn interaction_signed_at(
        &self,
        key: &SigningKey,
        timestamp: i64,
        body: &Value,
    ) -> reqwest::Response {
        let timestamp = timestamp.to_string();
        let body = serde_json::to_vec(body).unwrap();
        let mut signed = timestamp.as_bytes().to_vec();
        signed.extend_from_slice(&body);
        self.http
            .post(&self.interactions_url)
            .header(
                "x-signature-ed25519",
                encode_hex(&key.sign(&signed).to_bytes()),
            )
            .header("x-signature-timestamp", timestamp)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap()
    }

    pub async fn interaction_with_timestamp(
        &self,
        timestamp: i64,
        body: &Value,
    ) -> reqwest::Response {
        self.interaction_signed_at(&self.discord_key, timestamp, body)
            .await
    }

    pub async fn add_guild(&self, discord_id: &str, language_code: &str, currency_code: &str) {
        sqlx::query(
            "INSERT INTO discord_guilds (id, discord_id, language_code, currency_code, created_at)
             VALUES ($1, $1, $2, $3, $4)",
        )
        .bind(discord_id)
        .bind(language_code)
        .bind(currency_code)
        .bind(self.clock.utc())
        .execute(&self.pool)
        .await
        .unwrap();
    }

    pub fn free_game(&self, display_name: &str, prices: &[(&str, i64)]) -> Game {
        let now = self.clock.utc();
        let name = display_name.to_lowercase().replace(' ', "-");
        Game {
            image_url: format!("https://images.example/{name}.jpg"),
            path: format!("/p/{name}"),
            name,
            display_name: display_name.to_owned(),
            starts_at: now - Duration::hours(1),
            ends_at: now + Duration::days(1),
            prices: prices
                .iter()
                .map(|(currency_code, amount_minor)| Price {
                    currency_code: (*currency_code).to_owned(),
                    amount_minor: *amount_minor,
                })
                .collect(),
        }
    }

    pub async fn publish_game(&self, game: Game) {
        let name = game.name.clone();
        import_games(&self.data, Import { games: vec![game] })
            .await
            .unwrap();
        let game_id = self
            .data
            .dashboard_games(None, 1)
            .await
            .unwrap()
            .games
            .into_iter()
            .find(|game| game.name == name)
            .unwrap()
            .id;
        review_game(&self.data, GameReview::ApproveGame { game_id })
            .await
            .unwrap();
    }
}

impl Drop for TestApp {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
