use std::collections::HashMap;

use chrono::{DateTime, Utc};

use crate::delivery::{DeliveryGame, DeliveryPrice, DeliveryStatus};

impl DeliveryStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Pending | Self::Deferred => "pending",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Disabled => "disabled",
        }
    }
}

#[derive(sqlx::FromRow)]
pub(super) struct DeliveryGameRow {
    id: String,
    display_name: String,
    image_url: String,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    currency_code: Option<String>,
    amount_minor: Option<i64>,
}

pub(super) fn delivery_games_from_rows(rows: Vec<DeliveryGameRow>) -> Vec<DeliveryGame> {
    let mut games = Vec::<DeliveryGame>::new();
    let mut indexes = HashMap::<String, usize>::new();
    for row in rows {
        let index = match indexes.get(&row.id) {
            Some(index) => *index,
            None => {
                let index = games.len();
                indexes.insert(row.id.clone(), index);
                games.push(DeliveryGame {
                    id: row.id,
                    display_name: row.display_name,
                    image_url: row.image_url,
                    starts_at: row.starts_at,
                    ends_at: row.ends_at,
                    prices: Vec::new(),
                });
                index
            }
        };
        if let (Some(currency_code), Some(amount_minor)) = (row.currency_code, row.amount_minor) {
            games[index].prices.push(DeliveryPrice {
                currency_code,
                amount_minor,
            });
        }
    }
    games
}
