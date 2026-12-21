use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use reqwest::{
    StatusCode,
    header::{HeaderMap, HeaderValue},
};
use tokio_util::sync::CancellationToken;

use super::store::MemoryStore;
use crate::{
    clock::Clock,
    discord::guard::{InvalidRequestGuard, SendDecision},
};

fn record_invalid(guard: &InvalidRequestGuard, count: usize) {
    let headers = HeaderMap::new();
    for _ in 0..count {
        guard.record_response(StatusCode::FORBIDDEN, &headers);
    }
}

fn wait_deadline(guard: &InvalidRequestGuard) -> tokio::time::Instant {
    match guard.decision() {
        SendDecision::WaitUntil(deadline) => deadline,
        decision => panic!("expected a cooldown, got {decision:?}"),
    }
}

#[tokio::test]
async fn loading_failure_never_allows_sending() {
    let clock = Clock::fake();
    let store = MemoryStore::new();
    let guard = InvalidRequestGuard::new(clock.clone());
    assert_eq!(guard.decision(), SendDecision::Paused);
    store.is_failing.store(true, Ordering::SeqCst);
    assert!(guard.load(&store).await.is_err());
    assert_eq!(guard.decision(), SendDecision::Paused);
    store.is_failing.store(false, Ordering::SeqCst);
    guard.load(&store).await.unwrap();
    assert_eq!(guard.decision(), SendDecision::Allowed);
}

#[tokio::test]
async fn shared_429s_do_not_consume_the_invalid_budget_but_401s_do() {
    let clock = Clock::fake();
    let store = MemoryStore::new();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&store).await.unwrap();
    let shared = HeaderMap::from_iter([(
        "x-ratelimit-scope".parse().unwrap(),
        HeaderValue::from_static("shared"),
    )]);
    for _ in 0..10_000 {
        guard.record_response(StatusCode::TOO_MANY_REQUESTS, &shared);
        guard.record_response(StatusCode::NOT_FOUND, &HeaderMap::new());
    }
    assert_eq!(guard.decision(), SendDecision::Allowed);
    record_invalid(&guard, 7_997);
    guard.record_response(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new());
    guard.record_response(StatusCode::UNAUTHORIZED, &shared);
    assert_eq!(guard.decision(), SendDecision::Allowed);
    guard.record_response(StatusCode::UNAUTHORIZED, &HeaderMap::new());
    let deadline = wait_deadline(&guard);
    assert!(deadline > clock.now() + Duration::from_secs(600));
    assert!(deadline <= clock.now() + Duration::from_secs(661));
}

#[tokio::test]
async fn the_window_expires_old_buckets_without_a_per_minute_quota() {
    let clock = Clock::fake();
    let store = MemoryStore::new();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&store).await.unwrap();
    record_invalid(&guard, 4_000);
    assert_eq!(guard.decision(), SendDecision::Allowed);
    guard.flush(&store).await.unwrap();
    clock.advance(Duration::from_secs(60));
    record_invalid(&guard, 4_000);
    guard.flush(&store).await.unwrap();
    let deadline = wait_deadline(&guard);
    clock.advance(deadline - Duration::from_millis(1) - clock.now());
    assert!(matches!(guard.decision(), SendDecision::WaitUntil(_)));
    clock.advance(deadline + Duration::from_millis(1) - clock.now());
    assert_eq!(guard.decision(), SendDecision::Allowed);
}

#[tokio::test]
async fn unsaved_history_pauses_until_checkpointing_recovers() {
    let clock = Clock::fake();
    let store = MemoryStore::new();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&store).await.unwrap();
    record_invalid(&guard, 1);
    clock.advance(Duration::from_secs(4));
    store.is_failing.store(true, Ordering::SeqCst);
    assert!(guard.flush(&store).await.is_err());
    assert_eq!(guard.decision(), SendDecision::Allowed);
    clock.advance(Duration::from_secs(1));
    assert_eq!(guard.decision(), SendDecision::Paused);
    store.is_failing.store(false, Ordering::SeqCst);
    guard.flush(&store).await.unwrap();
    assert_eq!(guard.decision(), SendDecision::Allowed);
    clock.advance(Duration::from_secs(3600));
    assert_eq!(guard.decision(), SendDecision::Allowed);
}

#[tokio::test]
async fn an_unknown_ip_block_survives_restart_and_expires_after_ten_minutes() {
    let clock = Clock::fake();
    let store = MemoryStore::new();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&store).await.unwrap();
    guard.record_ip_block(None);
    let original_deadline = wait_deadline(&guard);
    assert!(original_deadline >= clock.now() + Duration::from_secs(600));
    guard.flush(&store).await.unwrap();
    clock.advance(Duration::from_secs(60));
    let restarted = InvalidRequestGuard::new(clock.clone());
    restarted.load(&store).await.unwrap();
    let deadline = wait_deadline(&restarted);
    assert!(deadline >= original_deadline);
    assert!(deadline < original_deadline + Duration::from_secs(1));
    clock.advance(deadline + Duration::from_millis(1) - clock.now());
    assert_eq!(restarted.decision(), SendDecision::Allowed);
}

#[tokio::test]
async fn a_later_short_block_cannot_shorten_an_existing_block() {
    let clock = Clock::fake();
    let store = MemoryStore::new();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&store).await.unwrap();
    guard.record_ip_block(Some(Duration::from_secs(1200)));
    let deadline = wait_deadline(&guard);
    guard.flush(&store).await.unwrap();
    clock.advance(Duration::from_secs(60));
    guard.record_ip_block(Some(Duration::from_secs(30)));
    guard.flush(&store).await.unwrap();
    assert_eq!(wait_deadline(&guard), deadline);
    guard.record_ip_block(Some(Duration::from_secs(1800)));
    assert!(wait_deadline(&guard) > deadline);
}

#[tokio::test]
async fn startup_after_an_hour_does_not_restore_stale_counts_or_blocks() {
    let clock = Clock::fake();
    let store = MemoryStore::new();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&store).await.unwrap();
    record_invalid(&guard, 8_000);
    guard.record_ip_block(None);
    guard.flush(&store).await.unwrap();
    clock.advance(Duration::from_secs(3600));
    let restarted = InvalidRequestGuard::new(clock.clone());
    restarted.load(&store).await.unwrap();
    assert_eq!(restarted.decision(), SendDecision::Allowed);
}

#[tokio::test]
async fn a_failed_block_checkpoint_pauses_and_can_be_retried() {
    let clock = Clock::fake();
    let store = MemoryStore::new();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&store).await.unwrap();
    guard.record_ip_block(None);
    clock.advance(Duration::from_secs(4));
    store.is_failing.store(true, Ordering::SeqCst);
    assert!(guard.flush(&store).await.is_err());
    clock.advance(Duration::from_secs(1));
    assert_eq!(guard.decision(), SendDecision::Paused);
    store.is_failing.store(false, Ordering::SeqCst);
    guard.flush(&store).await.unwrap();
    let restarted = InvalidRequestGuard::new(clock.clone());
    restarted.load(&store).await.unwrap();
    assert!(wait_deadline(&restarted) > clock.now() + Duration::from_secs(590));
}

#[tokio::test]
async fn shutdown_checkpoints_the_last_responses() {
    let clock = Clock::fake();
    let store = MemoryStore::new();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&store).await.unwrap();
    record_invalid(&guard, 8_000);
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    guard.persist_until(&store, shutdown).await.unwrap();
    let restarted = InvalidRequestGuard::new(clock.clone());
    restarted.load(&store).await.unwrap();
    assert!(matches!(restarted.decision(), SendDecision::WaitUntil(_)));
}

#[tokio::test]
async fn responses_received_during_a_checkpoint_are_saved_by_the_next_one() {
    let clock = Clock::fake();
    let store = Arc::new(MemoryStore::new());
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(store.as_ref()).await.unwrap();
    record_invalid(&guard, 4_000);
    store.is_blocking_saves.store(true, Ordering::SeqCst);
    let saving = {
        let guard = guard.clone();
        let store = store.clone();
        tokio::spawn(async move { guard.flush(store.as_ref()).await.unwrap() })
    };
    store.save_started.notified().await;
    record_invalid(&guard, 4_000);
    store.is_blocking_saves.store(false, Ordering::SeqCst);
    store.save_release.notify_one();
    saving.await.unwrap();
    guard.flush(store.as_ref()).await.unwrap();
    let restarted = InvalidRequestGuard::new(clock.clone());
    restarted.load(store.as_ref()).await.unwrap();
    assert!(wait_deadline(&restarted) > clock.now() + Duration::from_secs(600));
    clock.advance(Duration::from_secs(661));
    assert_eq!(restarted.decision(), SendDecision::Allowed);
}

#[tokio::test]
async fn an_ip_block_wakes_checkpointing_without_waiting_for_the_next_tick() {
    let clock = Clock::fake();
    let store = Arc::new(MemoryStore::new());
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(store.as_ref()).await.unwrap();
    let shutdown = CancellationToken::new();
    let worker = {
        let guard = guard.clone();
        let store = store.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move { guard.persist_until(store.as_ref(), shutdown).await.unwrap() })
    };
    tokio::task::yield_now().await;
    store.is_blocking_saves.store(true, Ordering::SeqCst);
    guard.record_ip_block(None);
    store.save_started.notified().await;
    store.is_blocking_saves.store(false, Ordering::SeqCst);
    store.save_release.notify_one();
    shutdown.cancel();
    worker.await.unwrap();
    let restarted = InvalidRequestGuard::new(clock.clone());
    restarted.load(store.as_ref()).await.unwrap();
    assert!(matches!(restarted.decision(), SendDecision::WaitUntil(_)));
}

async fn successful_checkpoints_with_new_changes(is_ip_block: bool) {
    let clock = Clock::fake();
    let store = Arc::new(MemoryStore::new());
    store.is_blocking_saves.store(true, Ordering::SeqCst);
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(store.as_ref()).await.unwrap();
    if is_ip_block {
        guard.record_ip_block(None);
    } else {
        record_invalid(&guard, 1);
    }
    for _ in 0..8 {
        let saving = {
            let guard = guard.clone();
            let store = store.clone();
            tokio::spawn(async move { guard.flush(store.as_ref()).await.unwrap() })
        };
        store.save_started.notified().await;
        clock.advance(Duration::from_millis(800));
        if is_ip_block {
            guard.record_ip_block(None);
        } else {
            record_invalid(&guard, 1);
        }
        clock.advance(Duration::from_millis(100));
        store.save_release.notify_one();
        saving.await.unwrap();
        if is_ip_block {
            assert!(matches!(guard.decision(), SendDecision::WaitUntil(_)));
        } else {
            assert_eq!(guard.decision(), SendDecision::Allowed);
        }
    }
    clock.advance(Duration::from_secs(5));
    assert_eq!(guard.decision(), SendDecision::Paused);
    store.is_blocking_saves.store(false, Ordering::SeqCst);
    guard.flush(store.as_ref()).await.unwrap();
    assert_ne!(guard.decision(), SendDecision::Paused);
}

#[tokio::test]
async fn successful_checkpoints_keep_new_responses_fresh() {
    successful_checkpoints_with_new_changes(false).await;
}

#[tokio::test]
async fn successful_checkpoints_keep_new_block_extensions_fresh() {
    successful_checkpoints_with_new_changes(true).await;
}

async fn slow_checkpoint_keeps_the_age_of_remaining_changes(is_ip_block: bool) {
    let clock = Clock::fake();
    let store = Arc::new(MemoryStore::new());
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(store.as_ref()).await.unwrap();
    if is_ip_block {
        guard.record_ip_block(None);
    } else {
        record_invalid(&guard, 1);
    }
    clock.advance(Duration::from_secs(3));
    store.is_blocking_saves.store(true, Ordering::SeqCst);
    let saving = {
        let guard = guard.clone();
        let store = store.clone();
        tokio::spawn(async move { guard.flush(store.as_ref()).await.unwrap() })
    };
    store.save_started.notified().await;
    clock.advance(Duration::from_millis(100));
    if is_ip_block {
        guard.record_ip_block(None);
    } else {
        record_invalid(&guard, 1);
    }
    clock.advance(Duration::from_millis(3900));
    store.save_release.notify_one();
    saving.await.unwrap();
    assert_ne!(guard.decision(), SendDecision::Paused);
    clock.advance(Duration::from_millis(1200));
    assert_eq!(guard.decision(), SendDecision::Paused);
}

#[tokio::test]
async fn a_slow_save_does_not_make_remaining_responses_look_new() {
    slow_checkpoint_keeps_the_age_of_remaining_changes(false).await;
}

#[tokio::test]
async fn a_slow_save_does_not_make_remaining_block_extensions_look_new() {
    slow_checkpoint_keeps_the_age_of_remaining_changes(true).await;
}

async fn late_checkpoint_keeps_newer_change_age(is_ip_block: bool) {
    let clock = Clock::fake();
    let store = Arc::new(MemoryStore::new());
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(store.as_ref()).await.unwrap();
    if is_ip_block {
        guard.record_ip_block(None);
    } else {
        record_invalid(&guard, 1);
    }
    store.is_blocking_saves.store(true, Ordering::SeqCst);
    let old_save = {
        let guard = guard.clone();
        let store = store.clone();
        tokio::spawn(async move { guard.flush(store.as_ref()).await.unwrap() })
    };
    store.save_started.notified().await;
    clock.advance(Duration::from_secs(1));
    if is_ip_block {
        guard.record_ip_block(None);
    } else {
        record_invalid(&guard, 1);
    }
    store.is_blocking_saves.store(false, Ordering::SeqCst);
    guard.flush(store.as_ref()).await.unwrap();
    clock.advance(Duration::from_secs(1));
    if is_ip_block {
        guard.record_ip_block(None);
    } else {
        record_invalid(&guard, 1);
    }
    clock.advance(Duration::from_secs(2));
    store.save_release.notify_one();
    old_save.await.unwrap();
    clock.advance(Duration::from_secs(1));
    assert_ne!(guard.decision(), SendDecision::Paused);
    clock.advance(Duration::from_secs(2));
    assert_eq!(guard.decision(), SendDecision::Paused);
}

#[tokio::test]
async fn an_old_save_reply_does_not_age_newer_responses() {
    late_checkpoint_keeps_newer_change_age(false).await;
}

#[tokio::test]
async fn an_old_save_reply_does_not_age_newer_block_extensions() {
    late_checkpoint_keeps_newer_change_age(true).await;
}
