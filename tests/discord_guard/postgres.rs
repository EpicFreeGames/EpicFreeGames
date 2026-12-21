use std::time::Duration;

use crate::{
    clock::Clock,
    data::Data,
    discord::guard::{
        GuardCheckpoint, GuardStore, InvalidRequestBucket, InvalidRequestGuard, SendDecision,
    },
};
use reqwest::{StatusCode, header::HeaderMap};

#[sqlx::test(migrations = "./migrations")]
async fn restart_restores_the_ip_block_without_restarting_its_clock(pool: sqlx::PgPool) {
    let clock = Clock::fake();
    let data = Data::new(pool, clock.clone());
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&data).await.unwrap();
    guard.record_ip_block(None);
    guard.flush(&data).await.unwrap();
    let restarted = InvalidRequestGuard::new(clock.clone());
    restarted.load(&data).await.unwrap();
    let SendDecision::WaitUntil(deadline) = restarted.decision() else {
        panic!("the persisted IP block must pause requests")
    };
    assert_eq!(deadline, clock.now() + Duration::from_secs(600));
}

#[sqlx::test(migrations = "./migrations")]
async fn retried_checkpoints_do_not_double_count_and_new_runs_add_their_counts(pool: sqlx::PgPool) {
    let clock = Clock::fake();
    let data = Data::new(pool, clock.clone());
    let now = clock.utc();
    let checkpoint = GuardCheckpoint {
        run_id: "previous-run".to_owned(),
        buckets: vec![InvalidRequestBucket {
            minute_started_at: now,
            invalid_count: 4_000,
        }],
        blocked_until: None,
    };
    data.save_discord_guard(&checkpoint).await.unwrap();
    data.save_discord_guard(&checkpoint).await.unwrap();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&data).await.unwrap();
    assert_eq!(guard.decision(), SendDecision::Allowed);
    for _ in 0..3_999 {
        guard.record_response(StatusCode::UNAUTHORIZED, &HeaderMap::new());
    }
    guard.flush(&data).await.unwrap();
    guard.flush(&data).await.unwrap();
    let restarted = InvalidRequestGuard::new(clock.clone());
    restarted.load(&data).await.unwrap();
    assert_eq!(restarted.decision(), SendDecision::Allowed);
    restarted.record_response(StatusCode::FORBIDDEN, &HeaderMap::new());
    assert!(matches!(restarted.decision(), SendDecision::WaitUntil(_)));
}

#[sqlx::test(migrations = "./migrations")]
async fn an_old_checkpoint_cannot_reduce_the_count_or_the_block(pool: sqlx::PgPool) {
    let clock = Clock::fake();
    let data = Data::new(pool, clock.clone());
    let now = clock.utc();
    let mut checkpoint = GuardCheckpoint {
        run_id: "run".to_owned(),
        buckets: vec![InvalidRequestBucket {
            minute_started_at: now,
            invalid_count: 8_000,
        }],
        blocked_until: Some(now + chrono::Duration::minutes(20)),
    };
    data.save_discord_guard(&checkpoint).await.unwrap();
    checkpoint.buckets[0].invalid_count = 1;
    checkpoint.blocked_until = Some(now + chrono::Duration::seconds(1));
    data.save_discord_guard(&checkpoint).await.unwrap();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&data).await.unwrap();
    let SendDecision::WaitUntil(deadline) = guard.decision() else {
        panic!("the older write must not remove protection")
    };
    assert_eq!(deadline, clock.now() + Duration::from_secs(20 * 60));
    let snapshot = data.load_discord_guard(None).await.unwrap();
    assert_eq!(
        snapshot
            .buckets
            .iter()
            .map(|bucket| bucket.invalid_count)
            .sum::<i64>(),
        8_000
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn stale_checkpoints_do_not_block_a_new_process(pool: sqlx::PgPool) {
    let clock = Clock::fake();
    let data = Data::new(pool, clock.clone());
    let now = clock.utc();
    let old = now - chrono::Duration::hours(1);
    data.save_discord_guard(&GuardCheckpoint {
        run_id: "stopped-an-hour-ago".to_owned(),
        buckets: vec![InvalidRequestBucket {
            minute_started_at: old,
            invalid_count: 8_000,
        }],
        blocked_until: Some(old + chrono::Duration::minutes(10)),
    })
    .await
    .unwrap();
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&data).await.unwrap();
    assert_eq!(guard.decision(), SendDecision::Allowed);
}

#[sqlx::test(migrations = "./migrations")]
async fn refresh_picks_up_ip_blocks_and_counts_from_peer_instances(pool: sqlx::PgPool) {
    let clock = Clock::fake();
    let data = Data::new(pool, clock.clone());
    let guard = InvalidRequestGuard::new(clock.clone());
    guard.load(&data).await.unwrap();
    assert_eq!(guard.decision(), SendDecision::Allowed);

    data.save_discord_guard(&GuardCheckpoint {
        run_id: "peer-instance".to_owned(),
        buckets: vec![InvalidRequestBucket {
            minute_started_at: clock.utc(),
            invalid_count: 8_000,
        }],
        blocked_until: Some(clock.utc() + chrono::Duration::minutes(10)),
    })
    .await
    .unwrap();

    guard.refresh(&data).await.unwrap();
    let SendDecision::WaitUntil(deadline) = guard.decision() else {
        panic!("guard refresh must pick up peer blocks")
    };
    assert_eq!(deadline, clock.now() + Duration::from_secs(660));
}
