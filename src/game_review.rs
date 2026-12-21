use std::error::Error;

use thiserror::Error;

use crate::broadcast::{DecideBroadcastPrompt, plan_broadcast_prompt};

pub async fn review_game(
    store: &(impl GameReviewStore + ?Sized),
    review: GameReview,
) -> Result<(), GameReviewError> {
    store
        .update_game_review(review, Box::new(plan_broadcast_prompt))
        .await
}

pub enum GameReview {
    ApproveGame { game_id: String },
    RejectGame { game_id: String },
    UndoReview { game_id: String },
    ApproveImport { import_id: String },
}

impl GameReview {
    pub(crate) fn updates_broadcast_prompt(&self) -> bool {
        !matches!(self, Self::RejectGame { .. })
    }
}

#[derive(Debug, Error)]
#[error("could not update game review")]
pub struct GameReviewError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl GameReviewError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

#[async_trait::async_trait]
pub(crate) trait GameReviewStore: Send + Sync {
    /// Applies the review and updates the broadcast prompt in the same transaction.
    async fn update_game_review(
        &self,
        review: GameReview,
        decide_prompt: DecideBroadcastPrompt,
    ) -> Result<(), GameReviewError>;

    async fn rename_game(
        &self,
        game_id: &str,
        display_name: Option<&str>,
    ) -> Result<(), GameReviewError>;
}
