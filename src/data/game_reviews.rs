use super::{Data, broadcasts::update_broadcast_prompt, workflow::lock_broadcast_workflow};
use crate::{
    broadcast::DecideBroadcastPrompt,
    game_review::{GameReview, GameReviewError, GameReviewStore},
};

#[async_trait::async_trait]
impl GameReviewStore for Data {
    #[tracing::instrument(name = "data::update_game_review", level = "info", skip_all)]
    async fn update_game_review(
        &self,
        review: GameReview,
        decide_prompt: DecideBroadcastPrompt,
    ) -> Result<(), GameReviewError> {
        self.update_game_review_transaction(review, decide_prompt)
            .await
            .map_err(GameReviewError::new)
    }

    #[tracing::instrument(name = "data::rename_game", level = "info", skip_all)]
    async fn rename_game(
        &self,
        game_id: &str,
        display_name: Option<&str>,
    ) -> Result<(), GameReviewError> {
        self.rename_game_transaction(game_id, display_name)
            .await
            .map_err(GameReviewError::new)
    }
}

impl Data {
    async fn rename_game_transaction(
        &self,
        game_id: &str,
        display_name: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        lock_broadcast_workflow(&mut transaction).await?;
        sqlx::query(
            "UPDATE games
             SET custom_display_name = NULLIF($2, display_name),
                 content_version = content_version + 1
             WHERE id = $1
               AND custom_display_name IS DISTINCT FROM NULLIF($2, display_name)",
        )
        .bind(game_id)
        .bind(display_name)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await
    }

    async fn update_game_review_transaction(
        &self,
        review: GameReview,
        decide_prompt: DecideBroadcastPrompt,
    ) -> Result<(), sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        let updates_prompt = review.updates_broadcast_prompt();
        if updates_prompt {
            lock_broadcast_workflow(&mut transaction).await?;
        }
        let now = self.clock.utc();

        match review {
            GameReview::ApproveGame { game_id } => {
                sqlx::query(
                    "UPDATE games
                     SET approved_at = $2
                     WHERE id = $1
                       AND approved_at IS NULL
                       AND rejected_at IS NULL",
                )
                .bind(game_id)
                .bind(now)
                .execute(&mut *transaction)
                .await?;
            }
            GameReview::RejectGame { game_id } => {
                sqlx::query(
                    "UPDATE games
                     SET rejected_at = $2
                     WHERE id = $1
                       AND approved_at IS NULL
                       AND rejected_at IS NULL",
                )
                .bind(game_id)
                .bind(now)
                .execute(&mut *transaction)
                .await?;
            }
            GameReview::UndoReview { game_id } => {
                sqlx::query(
                    "UPDATE games
                     SET approved_at = NULL, rejected_at = NULL
                     WHERE id = $1
                       AND (approved_at IS NOT NULL OR rejected_at IS NOT NULL)
                       AND NOT EXISTS (
                           SELECT 1
                           FROM broadcast_games
                           JOIN broadcasts ON broadcasts.id = broadcast_games.broadcast_id
                           WHERE broadcast_games.game_id = games.id
                             AND broadcast_games.giveaway_version = games.giveaway_version
                             AND broadcasts.status <> 'cancelled'
                       )",
                )
                .bind(game_id)
                .execute(&mut *transaction)
                .await?;
            }
            GameReview::ApproveImport { import_id } => {
                sqlx::query(
                    "UPDATE games
                     SET approved_at = $2
                     FROM game_import_games
                     WHERE game_import_games.game_id = games.id
                       AND game_import_games.import_id = $1
                       AND games.approved_at IS NULL
                       AND games.rejected_at IS NULL",
                )
                .bind(import_id)
                .bind(now)
                .execute(&mut *transaction)
                .await?;
            }
        }

        if updates_prompt {
            update_broadcast_prompt(&mut transaction, now, decide_prompt).await?;
        }
        transaction.commit().await
    }
}
