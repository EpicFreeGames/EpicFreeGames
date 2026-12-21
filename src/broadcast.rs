use std::{collections::HashSet, error::Error, time::Duration};

use thiserror::Error;
use tokio_util::sync::CancellationToken;

pub async fn start_broadcast(
    store: &(impl BroadcastStore + ?Sized),
    mut command: StartBroadcast,
) -> Result<StartBroadcastResult, StartBroadcastError> {
    command.game_ids.sort();
    command.game_ids.dedup();
    command.candidates.sort();
    command.candidates.dedup();

    if command.game_ids.is_empty() {
        return Ok(StartBroadcastResult::NoGamesSelected);
    }
    let reviewed_game_ids = command
        .candidates
        .iter()
        .map(|candidate| candidate.game_id.as_str())
        .collect::<HashSet<_>>();
    if command
        .game_ids
        .iter()
        .any(|game_id| !reviewed_game_ids.contains(game_id.as_str()))
    {
        return Ok(StartBroadcastResult::SelectionChanged);
    }

    let StartBroadcast {
        candidates,
        game_ids,
        approved_by,
    } = command;
    store
        .update_broadcast_start(Box::new(move |mut current| {
            current.candidates.sort();
            if current.active {
                return StartBroadcastPlan::AlreadyRunning;
            }
            if current.candidates != candidates {
                return StartBroadcastPlan::SelectionChanged;
            }
            StartBroadcastPlan::Start {
                game_ids,
                approved_by,
            }
        }))
        .await
}

pub async fn run_scheduler(store: impl BroadcastStore, shutdown: CancellationToken) {
    while !shutdown.is_cancelled() {
        let span = tracing::debug_span!("broadcast::scheduler_tick");
        let tick = async {
            let result = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                result = tokio::time::timeout(Duration::from_secs(30), advance_broadcasts(&store)) => result,
            };
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::error!(?error, "broadcast workflow check failed"),
                Err(_) => tracing::error!("broadcast workflow check timed out"),
            }
        };
        tracing::Instrument::instrument(tick, span).await;
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
    }
}

const TARGET_CLEANUP_BATCH_SIZE: i64 = 5_000;
const TARGET_CLEANUP_INTERVAL: Duration = Duration::from_secs(60 * 60);

pub async fn run_target_cleanup(data: crate::data::Data, shutdown: CancellationToken) {
    while !shutdown.is_cancelled() {
        let span = tracing::debug_span!("broadcast::target_cleanup");
        let tick = async {
            loop {
                let result = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return,
                    result = tokio::time::timeout(
                        Duration::from_secs(30),
                        data.prune_old_broadcast_targets(TARGET_CLEANUP_BATCH_SIZE),
                    ) => result,
                };
                match result {
                    Ok(Ok(deleted)) if deleted >= TARGET_CLEANUP_BATCH_SIZE as u64 => {}
                    Ok(Ok(_)) => return,
                    Ok(Err(error)) => {
                        tracing::error!(?error, "old broadcast target cleanup failed");
                        return;
                    }
                    Err(_) => {
                        tracing::error!("old broadcast target cleanup timed out");
                        return;
                    }
                }
            }
        };
        tracing::Instrument::instrument(tick, span).await;
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(TARGET_CLEANUP_INTERVAL) => {}
        }
    }
}

pub async fn advance_broadcasts(
    store: &(impl BroadcastStore + ?Sized),
) -> Result<(), AdvanceBroadcastsError> {
    store
        .advance_broadcasts(
            Box::new(completion_notification),
            Box::new(plan_broadcast_prompt),
        )
        .await
}

pub struct StartBroadcast {
    pub candidates: Vec<BroadcastCandidate>,
    pub game_ids: Vec<String>,
    pub approved_by: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BroadcastCandidate {
    pub game_id: String,
    pub content_version: i64,
    pub giveaway_version: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartBroadcastResult {
    Started,
    AlreadyRunning,
    NoGamesSelected,
    NoDestinations,
    SelectionChanged,
}

pub(crate) struct CurrentBroadcastStart {
    pub active: bool,
    pub candidates: Vec<BroadcastCandidate>,
}

pub(crate) enum StartBroadcastPlan {
    Start {
        game_ids: Vec<String>,
        approved_by: String,
    },
    AlreadyRunning,
    SelectionChanged,
}

pub(crate) struct BroadcastPromptState {
    pub active_broadcast: bool,
    pub eligible_game_count: usize,
    pub has_open_prompt: bool,
}

pub(crate) enum BroadcastPromptPlan {
    Keep,
    Close,
    Open {
        title: &'static str,
        body: String,
        path: &'static str,
    },
}

pub(crate) struct CompletedBroadcast {
    pub id: String,
    pub succeeded: i64,
    pub failed: i64,
    pub disabled: i64,
}

pub(crate) struct CompletionNotification {
    pub broadcast_id: String,
    pub title: &'static str,
    pub body: String,
    pub path: &'static str,
}

pub(crate) fn plan_broadcast_prompt(state: BroadcastPromptState) -> BroadcastPromptPlan {
    if state.active_broadcast || state.eligible_game_count == 0 {
        return if state.has_open_prompt {
            BroadcastPromptPlan::Close
        } else {
            BroadcastPromptPlan::Keep
        };
    }
    if state.has_open_prompt {
        return BroadcastPromptPlan::Keep;
    }

    let body = if state.eligible_game_count == 1 {
        "1 approved game is ready".to_owned()
    } else {
        format!("{} approved games are ready", state.eligible_game_count)
    };
    BroadcastPromptPlan::Open {
        title: "Broadcast ready for review",
        body,
        path: "/broadcasts",
    }
}

fn completion_notification(
    completed: Option<CompletedBroadcast>,
) -> Option<CompletionNotification> {
    completed.map(|completed| CompletionNotification {
        broadcast_id: completed.id,
        title: "Broadcast complete",
        body: format!(
            "{} succeeded, {} failed, {} disabled",
            completed.succeeded, completed.failed, completed.disabled
        ),
        path: "/broadcasts",
    })
}

#[derive(Debug, Error)]
#[error("could not start broadcast")]
pub struct StartBroadcastError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl StartBroadcastError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

#[derive(Debug, Error)]
#[error("could not advance broadcasts")]
pub struct AdvanceBroadcastsError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl AdvanceBroadcastsError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

pub(crate) type DecideBroadcastStart =
    Box<dyn FnOnce(CurrentBroadcastStart) -> StartBroadcastPlan + Send>;
pub(crate) type DecideBroadcastCompletion =
    Box<dyn FnOnce(Option<CompletedBroadcast>) -> Option<CompletionNotification> + Send>;
pub(crate) type DecideBroadcastPrompt =
    Box<dyn FnOnce(BroadcastPromptState) -> BroadcastPromptPlan + Send>;

#[async_trait::async_trait]
pub(crate) trait BroadcastStore: Send + Sync {
    /// Loads the locked workflow state, calls `decide`, and applies its plan atomically.
    async fn update_broadcast_start(
        &self,
        decide: DecideBroadcastStart,
    ) -> Result<StartBroadcastResult, StartBroadcastError>;

    /// Completes ready broadcasts and applies the returned notification and prompt plans.
    async fn advance_broadcasts(
        &self,
        completion: DecideBroadcastCompletion,
        prompt: DecideBroadcastPrompt,
    ) -> Result<(), AdvanceBroadcastsError>;
}
