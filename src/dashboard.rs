use std::error::Error;

use chrono::{DateTime, Utc};
use thiserror::Error;

pub struct DashboardGame {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub image_url: String,
    pub path: String,
    pub store_id: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub approved_at: Option<DateTime<Utc>>,
    pub rejected_at: Option<DateTime<Utc>>,
    pub is_broadcast: bool,
    pub availability: String,
    pub content_version: i64,
    pub giveaway_version: i64,
    pub prices: Vec<DashboardGamePrice>,
}

pub const GAMES_PER_PAGE: u32 = 50;

pub struct DashboardGamePage {
    pub games: Vec<DashboardGame>,
    pub total: i64,
    pub pending: i64,
    pub approved: i64,
    pub rejected: i64,
}

pub struct DashboardGamePrice {
    pub currency_code: String,
    pub amount_minor: i64,
}

pub struct DashboardGameImport {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub pending_count: i64,
    pub approved_count: i64,
    pub rejected_count: i64,
}

pub struct DashboardBroadcast {
    pub id: String,
    pub status: String,
    pub game_count: i64,
    pub target_count: i64,
    pub webhook_target_count: i64,
    pub message_target_count: i64,
}

pub struct CompletedBroadcast {
    pub completed_at: DateTime<Utc>,
    pub games: Option<String>,
    pub sent_count: i64,
    pub failed_count: i64,
}

pub const SUPPORT_COMMANDS_PER_PAGE: u32 = 50;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SupportCommandFilter {
    All,
    ConfigOnly,
}

pub struct SupportCommandPage {
    pub commands: Vec<SupportCommand>,
    pub total: i64,
    pub page: u32,
}

pub struct SupportGuild {
    pub discord_id: String,
    pub settings: Option<SupportGuildSettings>,
    pub deliveries: Vec<SupportDelivery>,
    pub commands: SupportCommandPage,
}

pub struct SupportGuildSettings {
    pub channel_id: Option<String>,
    pub thread_id: Option<String>,
    pub role_id: Option<String>,
    pub webhook_id: Option<String>,
    pub language_code: String,
    pub currency_code: String,
    pub channel_updated_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub struct SupportUser {
    pub guild_ids: Vec<String>,
    pub commands: SupportCommandPage,
}

pub struct SupportDelivery {
    pub created_at: DateTime<Utc>,
    pub delivery_type: String,
    pub is_success: bool,
    pub status_code: i32,
    pub result: String,
    pub games: Option<String>,
}

pub struct SupportCommand {
    pub created_at: DateTime<Utc>,
    pub command: String,
    pub sender_id: String,
    pub guild_discord_id: Option<String>,
}

#[derive(Debug, Error)]
#[error("could not load dashboard data")]
pub struct DashboardReadError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl DashboardReadError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

#[async_trait::async_trait]
pub(crate) trait DashboardReadStore: Send + Sync {
    async fn dashboard_games(
        &self,
        import_id: Option<&str>,
        page: u32,
    ) -> Result<DashboardGamePage, DashboardReadError>;

    async fn current_broadcast(&self) -> Result<Option<DashboardBroadcast>, DashboardReadError>;

    async fn eligible_broadcast_games(&self) -> Result<Vec<DashboardGame>, DashboardReadError>;

    async fn broadcast_games(
        &self,
        broadcast_id: &str,
    ) -> Result<Vec<DashboardGame>, DashboardReadError>;

    async fn pending_game_imports(&self) -> Result<Vec<DashboardGameImport>, DashboardReadError>;

    async fn game_path(&self, game_id: &str) -> Result<Option<String>, DashboardReadError>;

    async fn support_guild(
        &self,
        discord_id: &str,
        command_filter: SupportCommandFilter,
        page: u32,
    ) -> Result<Option<SupportGuild>, DashboardReadError>;

    async fn support_user(
        &self,
        user_id: &str,
        command_filter: SupportCommandFilter,
        page: u32,
    ) -> Result<Option<SupportUser>, DashboardReadError>;

    async fn completed_broadcasts(&self) -> Result<Vec<CompletedBroadcast>, DashboardReadError>;
}
