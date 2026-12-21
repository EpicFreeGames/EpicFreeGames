use std::{
    collections::{HashMap, HashSet},
    error::Error,
};

use chrono::{DateTime, Timelike as _, Utc};
use thiserror::Error;
use url::Url;

const MAX_GAMES: usize = 1_000;
const MAX_PRICES_PER_GAME: usize = 100;
const MAX_TOTAL_PRICES: usize = 10_000;

pub async fn import_games(
    store: &(impl ImportStore + ?Sized),
    mut import: Import,
) -> Result<ImportSummary, ImportError> {
    for game in &mut import.games {
        game.starts_at = truncate_microseconds(game.starts_at);
        game.ends_at = truncate_microseconds(game.ends_at);
    }
    validate(&import)?;
    for game in &mut import.games {
        game.prices.retain(|price| {
            let is_supported = crate::money::is_supported(&price.currency_code);
            if !is_supported {
                tracing::warn!(
                    currency = %price.currency_code,
                    game = %game.name,
                    "dropping price in unsupported currency"
                );
            }
            is_supported
        });
    }
    if import.games.is_empty() {
        return Ok(ImportSummary {
            created: 0,
            changed: 0,
            unchanged: 0,
        });
    }
    store
        .update_import(&import.games, Box::new(ImportPlan::build))
        .await
        .map_err(Into::into)
}

pub struct Import {
    pub games: Vec<Game>,
}

pub struct Game {
    pub name: String,
    pub display_name: String,
    pub image_url: String,
    pub path: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub prices: Vec<Price>,
}

pub struct Price {
    pub currency_code: String,
    pub amount_minor: i64,
}

pub(crate) type CurrentGames = HashMap<String, CurrentGame>;

pub(crate) struct CurrentGame {
    pub display_name: String,
    pub image_url: String,
    pub path: String,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub prices: HashMap<String, i64>,
}

pub(crate) struct ImportPlan {
    pub created_names: Vec<String>,
    pub changed_names: Vec<String>,
    pub new_giveaway_names: Vec<String>,
    pub review: Option<ReviewPlan>,
    unchanged: usize,
}

pub(crate) struct ReviewPlan {
    pub game_names: Vec<String>,
    pub title: &'static str,
    pub body: String,
}

impl Game {
    fn starts_new_giveaway(&self, current: &CurrentGame) -> bool {
        (current.starts_at != self.starts_at || current.ends_at != self.ends_at)
            && self.starts_at >= current.ends_at
    }

    fn has_changes_from(&self, current: &CurrentGame) -> bool {
        current.display_name != self.display_name
            || current.image_url != self.image_url
            || current.path != self.path
            || current.starts_at != self.starts_at
            || current.ends_at != self.ends_at
            || self.prices.iter().any(|price| {
                current
                    .prices
                    .get(&price.currency_code)
                    .is_none_or(|amount_minor| *amount_minor != price.amount_minor)
            })
    }
}

impl ImportPlan {
    fn build(games: &[Game], current: &CurrentGames) -> Self {
        let mut created_names = Vec::new();
        let mut changed_names = Vec::new();
        let mut new_giveaway_names = Vec::new();
        let mut unchanged = 0;

        for game in games {
            match current.get(&game.name) {
                Some(current) => {
                    if game.starts_new_giveaway(current) {
                        new_giveaway_names.push(game.name.clone());
                    }
                    if game.has_changes_from(current) {
                        changed_names.push(game.name.clone());
                    } else {
                        unchanged += 1;
                    }
                }
                None => created_names.push(game.name.clone()),
            }
        }

        let review_names = created_names
            .iter()
            .cloned()
            .chain(new_giveaway_names.iter().cloned())
            .collect::<Vec<_>>();
        let review = if review_names.is_empty() {
            None
        } else {
            let count = review_names.len();
            let game_word = if count == 1 { "game" } else { "games" };
            Some(ReviewPlan {
                game_names: review_names,
                title: "New Epic games need review",
                body: format!("{count} new {game_word} imported"),
            })
        };

        Self {
            created_names,
            unchanged,
            changed_names,
            new_giveaway_names,
            review,
        }
    }

    pub fn summary(&self) -> ImportSummary {
        ImportSummary {
            created: self.created_names.len(),
            changed: self.changed_names.len(),
            unchanged: self.unchanged,
        }
    }
}

impl ReviewPlan {
    pub fn path(&self, import_id: &str) -> String {
        format!("/?import={import_id}")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ImportSummary {
    pub created: usize,
    pub changed: usize,
    pub unchanged: usize,
}

#[derive(Debug, Error)]
pub enum ImportError {
    #[error(transparent)]
    Invalid(#[from] ImportValidationError),
    #[error(transparent)]
    Store(#[from] ImportStoreError),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ImportValidationError {
    #[error("an import may contain at most {max} games")]
    TooManyGames { max: usize },
    #[error("game {game} has an invalid {field}")]
    InvalidText { game: usize, field: &'static str },
    #[error("game {game} duplicates name {name:?}")]
    DuplicateName { game: usize, name: String },
    #[error("game {game} has an invalid image_url")]
    InvalidImageUrl { game: usize },
    #[error("game {game} image_url must be an HTTPS URL")]
    UnsafeImageUrl { game: usize },
    #[error("game {game} must end after it starts")]
    InvalidDates { game: usize },
    #[error("game {game} has too many prices")]
    TooManyPrices { game: usize },
    #[error("an import may contain at most {max} prices")]
    TooManyTotalPrices { max: usize },
    #[error("game {game} contains currency {currency:?} more than once")]
    DuplicateCurrency { game: usize, currency: String },
    #[error("game {game} price {price} has an invalid amount_minor")]
    InvalidAmount { game: usize, price: usize },
    #[error("game {game} has an invalid Epic path")]
    InvalidEpicPath { game: usize },
}

#[derive(Debug, Error)]
#[error("could not store imported games")]
pub struct ImportStoreError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl ImportStoreError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

pub(crate) type DecideImport = Box<dyn FnOnce(&[Game], &CurrentGames) -> ImportPlan + Send>;

#[async_trait::async_trait]
pub(crate) trait ImportStore: Send + Sync {
    /// Loads current games, calls `decide`, and applies its plan atomically.
    async fn update_import(
        &self,
        games: &[Game],
        decide: DecideImport,
    ) -> Result<ImportSummary, ImportStoreError>;
}

fn validate(import: &Import) -> Result<(), ImportValidationError> {
    if import.games.len() > MAX_GAMES {
        return Err(ImportValidationError::TooManyGames { max: MAX_GAMES });
    }

    let mut names = HashSet::new();
    let mut total_prices = 0;
    for (game_index, game) in import.games.iter().enumerate() {
        validate_text(&game.name, "name", 300, game_index)?;
        if game.name != game.name.trim() {
            return Err(ImportValidationError::InvalidText {
                game: game_index,
                field: "name",
            });
        }
        validate_text(&game.display_name, "display_name", 500, game_index)?;
        if game.display_name != game.display_name.trim() {
            return Err(ImportValidationError::InvalidText {
                game: game_index,
                field: "display_name",
            });
        }
        validate_text(&game.path, "path", 2_048, game_index)?;
        validate_epic_path(&game.path, game_index)?;
        validate_text(&game.image_url, "image_url", 2_048, game_index)?;
        if game.image_url != game.image_url.trim() {
            return Err(ImportValidationError::InvalidText {
                game: game_index,
                field: "image_url",
            });
        }
        if !names.insert(&game.name) {
            return Err(ImportValidationError::DuplicateName {
                game: game_index,
                name: game.name.clone(),
            });
        }
        let image_url = Url::parse(&game.image_url)
            .map_err(|_| ImportValidationError::InvalidImageUrl { game: game_index })?;
        if image_url.scheme() != "https"
            || image_url.host_str().is_none()
            || !image_url.username().is_empty()
            || image_url.password().is_some()
            || image_url.fragment().is_some()
        {
            return Err(ImportValidationError::UnsafeImageUrl { game: game_index });
        }
        if game.starts_at >= game.ends_at {
            return Err(ImportValidationError::InvalidDates { game: game_index });
        }
        if game.prices.len() > MAX_PRICES_PER_GAME {
            return Err(ImportValidationError::TooManyPrices { game: game_index });
        }
        total_prices += game.prices.len();
        if total_prices > MAX_TOTAL_PRICES {
            return Err(ImportValidationError::TooManyTotalPrices {
                max: MAX_TOTAL_PRICES,
            });
        }

        let mut currencies = HashSet::new();
        for (price_index, price) in game.prices.iter().enumerate() {
            if !currencies.insert(&price.currency_code) {
                return Err(ImportValidationError::DuplicateCurrency {
                    game: game_index,
                    currency: price.currency_code.clone(),
                });
            }
            if price.amount_minor < 0 {
                return Err(ImportValidationError::InvalidAmount {
                    game: game_index,
                    price: price_index,
                });
            }
        }
    }
    Ok(())
}

fn truncate_microseconds(time: DateTime<Utc>) -> DateTime<Utc> {
    let nanos = time.timestamp_subsec_micros() * 1_000;
    time.with_nanosecond(nanos).unwrap_or(time)
}

fn validate_text(
    value: &str,
    field: &'static str,
    max: usize,
    game: usize,
) -> Result<(), ImportValidationError> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(ImportValidationError::InvalidText { game, field });
    }
    Ok(())
}

pub(crate) fn is_valid_epic_path(path: &str) -> bool {
    if !path.starts_with('/')
        || path.starts_with("//")
        || !path
            .bytes()
            .all(|byte| matches!(byte, 0x21..=0x7e) && byte != b'\\')
    {
        return false;
    }
    let Ok(url) = Url::parse(&format!("https://store.epicgames.com{path}")) else {
        return false;
    };
    url.scheme() == "https"
        && url.host_str() == Some("store.epicgames.com")
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

fn validate_epic_path(path: &str, game: usize) -> Result<(), ImportValidationError> {
    if !is_valid_epic_path(path) {
        return Err(ImportValidationError::InvalidEpicPath { game });
    }
    Ok(())
}
