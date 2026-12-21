use sqlx::{Postgres, Transaction};

const BROADCAST_WORKFLOW_LOCK: i64 = 7_482_662_141_708_123_141;

pub(super) async fn lock_broadcast_workflow(
    transaction: &mut Transaction<'_, Postgres>,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(BROADCAST_WORKFLOW_LOCK)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}
