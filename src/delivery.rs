use std::time::Duration;

use chrono::{DateTime, Utc};

pub const DELIVERY_TIMEOUT: Duration = Duration::from_secs(15 * 60);
pub const SEND_TURN: Duration = Duration::from_secs(20);
pub const STORE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct DeliveryGame {
    pub id: String,
    pub display_name: String,
    pub image_url: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub prices: Vec<DeliveryPrice>,
}

#[derive(Clone)]
pub struct DeliveryPrice {
    pub currency_code: String,
    pub amount_minor: i64,
}

#[derive(Clone, Copy)]
pub enum DeliveryStatus {
    Pending,
    Deferred,
    Succeeded,
    Failed,
    Disabled,
}
