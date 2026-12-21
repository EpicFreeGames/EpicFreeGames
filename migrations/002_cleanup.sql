ALTER TABLE games
    DROP CONSTRAINT games_review_state_check,
    DROP COLUMN approved,
    ADD CONSTRAINT games_review_state_check CHECK (
        NOT (approved_at IS NOT NULL AND rejected_at IS NOT NULL)
    );

ALTER TABLE admin_notifications
    ADD COLUMN delivered_endpoints text[] NOT NULL DEFAULT '{}',
    ADD COLUMN failed_at timestamptz,
    ADD CONSTRAINT admin_notifications_terminal_check CHECK (
        (CASE WHEN sent_at IS NOT NULL THEN 1 ELSE 0 END)
        + (CASE WHEN failed_at IS NOT NULL THEN 1 ELSE 0 END)
        + (CASE WHEN cancelled_at IS NOT NULL THEN 1 ELSE 0 END) <= 1
    );

DROP INDEX admin_notifications_pending_idx;
DROP INDEX admin_notifications_lease_idx;

CREATE INDEX admin_notifications_pending_idx
    ON admin_notifications (next_attempt_at, created_at)
    WHERE sent_at IS NULL AND failed_at IS NULL AND cancelled_at IS NULL;

CREATE INDEX admin_notifications_lease_idx
    ON admin_notifications (lease_expires_at)
    WHERE sent_at IS NULL AND failed_at IS NULL AND cancelled_at IS NULL;

DROP INDEX broadcast_targets_pending_idx;

CREATE INDEX broadcast_targets_fresh_idx
    ON broadcast_targets (broadcast_id, delivery_type, updated_at, guild_id)
    INCLUDE (next_attempt_at)
    WHERE status = 'pending' AND delivery_deadline_at IS NULL;

CREATE INDEX broadcast_targets_retry_idx
    ON broadcast_targets (broadcast_id, delivery_type, updated_at, guild_id)
    INCLUDE (next_attempt_at, delivery_deadline_at)
    WHERE status = 'pending' AND delivery_deadline_at IS NOT NULL;
