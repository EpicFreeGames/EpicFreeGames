use std::{collections::HashSet, time::Duration};

use super::start_broadcast;
use crate::{
    data::Data,
    delivery::{DELIVERY_TIMEOUT, DeliveryStatus},
    legacy_sender::{LegacyDeliveryStore, MessageClaimResult, MessageTargetResult},
    webhook_sender::WebhookDeliveryStore,
};

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/webhook_worker_guilds.sql")
)]
async fn concurrent_webhook_claims_do_not_overlap(pool: sqlx::PgPool) {
    let data = Data::from_pool(pool);
    start_broadcast(&data).await;
    let (first, second) = tokio::join!(
        data.claim_webhook_targets(
            "first",
            60,
            Duration::from_secs(60),
            DELIVERY_TIMEOUT,
            false
        ),
        data.claim_webhook_targets(
            "second",
            60,
            Duration::from_secs(60),
            DELIVERY_TIMEOUT,
            false
        ),
    );
    let first = first.unwrap().unwrap();
    let second = second.unwrap().unwrap();
    assert_eq!(first.targets.len() + second.targets.len(), 105);
    let ids: HashSet<_> = first
        .targets
        .iter()
        .chain(&second.targets)
        .map(|target| &target.guild_id)
        .collect();
    assert_eq!(ids.len(), 105);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_worker_guilds.sql")
)]
async fn concurrent_message_claims_do_not_overlap(pool: sqlx::PgPool) {
    let data = Data::from_pool(pool);
    start_broadcast(&data).await;
    let (first, second) = tokio::join!(
        data.claim_message_targets(
            "first",
            60,
            Duration::from_secs(60),
            DELIVERY_TIMEOUT,
            false
        ),
        data.claim_message_targets(
            "second",
            60,
            Duration::from_secs(60),
            DELIVERY_TIMEOUT,
            false
        ),
    );
    let first = first.unwrap().unwrap();
    let second = second.unwrap().unwrap();
    assert_eq!(first.targets.len() + second.targets.len(), 105);
    let ids: HashSet<_> = first
        .targets
        .iter()
        .chain(&second.targets)
        .map(|target| &target.guild_id)
        .collect();
    assert_eq!(ids.len(), 105);
}

#[sqlx::test(
    migrations = "./migrations",
    fixtures("../fixtures/message_worker_guilds.sql")
)]
async fn an_old_message_worker_cannot_save_after_another_worker_reclaims(pool: sqlx::PgPool) {
    let data = Data::from_pool(pool);
    start_broadcast(&data).await;
    let old = data
        .claim_message_targets("old", 1, Duration::ZERO, DELIVERY_TIMEOUT, false)
        .await
        .unwrap()
        .unwrap();
    let current = data
        .claim_message_targets(
            "current",
            1,
            Duration::from_secs(60),
            DELIVERY_TIMEOUT,
            false,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.targets[0].guild_id, current.targets[0].guild_id);
    let target = &old.targets[0];
    let result = MessageTargetResult {
        attempt_id: "attempt".to_owned(),
        broadcast_id: target.broadcast_id.clone(),
        guild_id: target.guild_id.clone(),
        channel_id: target.channel_id.clone(),
        thread_id: None,
        next_message_index: 1,
        status: DeliveryStatus::Succeeded,
        status_code: Some(200),
        detail: "accepted".to_owned(),
        retry_after: Duration::ZERO,
    };
    assert_eq!(
        data.finish_message_claims(&[MessageClaimResult {
            lease_owner: "old".to_owned(),
            result,
        }])
        .await
        .unwrap(),
        0
    );
    let target = &current.targets[0];
    let result = MessageTargetResult {
        next_message_index: 1,
        attempt_id: "attempt".to_owned(),
        broadcast_id: target.broadcast_id.clone(),
        guild_id: target.guild_id.clone(),
        channel_id: target.channel_id.clone(),
        thread_id: None,
        status: DeliveryStatus::Succeeded,
        status_code: Some(200),
        detail: "accepted".to_owned(),
        retry_after: Duration::ZERO,
    };
    assert_eq!(
        data.finish_message_claims(&[MessageClaimResult {
            lease_owner: "current".to_owned(),
            result,
        }])
        .await
        .unwrap(),
        1
    );
}
