mod client;
mod decisions;
mod header_limits;
mod postgres;
pub(crate) mod stalled_body;
mod store;

use crate::{
    clock::Clock,
    discord::{DiscordState, guard::InvalidRequestGuard},
};
use store::MemoryStore;

pub async fn ready_state(clock: Clock) -> DiscordState {
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&MemoryStore::new()).await.unwrap();
    DiscordState::new(guard, clock)
}
