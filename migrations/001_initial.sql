CREATE TABLE games (
    id text PRIMARY KEY,
    name text NOT NULL,
    display_name text NOT NULL,
    custom_display_name text,
    image_url text NOT NULL,
    starts_at timestamptz NOT NULL,
    ends_at timestamptz NOT NULL,
    approved boolean NOT NULL DEFAULT false,
    approved_at timestamptz,
    rejected_at timestamptz,
    path text NOT NULL,
    store_id text NOT NULL,
    content_version bigint NOT NULL DEFAULT 1 CHECK (content_version > 0),
    giveaway_version bigint NOT NULL DEFAULT 1 CHECK (giveaway_version > 0),
    created_at timestamptz NOT NULL,
    CONSTRAINT games_review_state_check CHECK (
        (approved AND approved_at IS NOT NULL AND rejected_at IS NULL)
        OR
        (NOT approved AND approved_at IS NULL)
    )
);

CREATE UNIQUE INDEX games_store_id_name_key ON games (store_id, name);

CREATE TABLE game_prices (
    id text PRIMARY KEY,
    currency_code text NOT NULL,
    game_id text NOT NULL REFERENCES games (id) ON DELETE CASCADE ON UPDATE CASCADE,
    amount_minor bigint NOT NULL CHECK (amount_minor >= 0)
);

CREATE UNIQUE INDEX game_prices_game_id_currency_code_key
    ON game_prices (game_id, currency_code);

CREATE TABLE game_imports (
    id text PRIMARY KEY,
    store_id text NOT NULL,
    created_at timestamptz NOT NULL
);

CREATE TABLE game_import_games (
    import_id text NOT NULL REFERENCES game_imports (id) ON DELETE CASCADE,
    game_id text NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    PRIMARY KEY (import_id, game_id)
);

CREATE INDEX game_import_games_game_idx ON game_import_games (game_id);

CREATE TABLE discord_guilds (
    id text PRIMARY KEY,
    discord_id text NOT NULL,
    role_id text,
    channel_updated_at timestamptz,
    channel_id text,
    thread_id text,
    webhook_id text,
    webhook_token text,
    language_code text NOT NULL DEFAULT 'en',
    currency_code text NOT NULL DEFAULT 'USD',
    created_at timestamptz NOT NULL
);

CREATE UNIQUE INDEX discord_guilds_discord_id_key ON discord_guilds (discord_id);

CREATE TABLE discord_command_logs (
    id text PRIMARY KEY,
    command text NOT NULL,
    sender_id text NOT NULL,
    guild_discord_id text,
    details text,
    created_at timestamptz NOT NULL
);

CREATE INDEX discord_command_logs_sender_idx
    ON discord_command_logs (sender_id, created_at);

CREATE INDEX discord_command_logs_guild_idx
    ON discord_command_logs (guild_discord_id, created_at);

CREATE TABLE broadcasts (
    id text PRIMARY KEY,
    created_at timestamptz NOT NULL,
    status text NOT NULL DEFAULT 'queued',
    approved_at timestamptz,
    approved_by text,
    started_at timestamptz,
    completed_at timestamptz,
    cancelled_at timestamptz,
    target_count bigint,
    webhook_target_count bigint,
    message_target_count bigint,
    sent_count bigint,
    failed_count bigint,
    disabled_count bigint,
    CONSTRAINT broadcasts_status_check CHECK (
        status IN ('queued', 'running', 'completed', 'cancelled')
    )
);

CREATE UNIQUE INDEX broadcasts_one_active_idx
    ON broadcasts ((true))
    WHERE status IN ('queued', 'running');

CREATE TABLE broadcast_games (
    game_id text NOT NULL REFERENCES games (id) ON UPDATE CASCADE,
    broadcast_id text NOT NULL REFERENCES broadcasts (id) ON DELETE CASCADE ON UPDATE CASCADE,
    name text NOT NULL,
    display_name text NOT NULL,
    image_url text NOT NULL,
    path text NOT NULL,
    store_id text NOT NULL,
    starts_at timestamptz NOT NULL,
    ends_at timestamptz NOT NULL,
    content_version bigint NOT NULL,
    giveaway_version bigint NOT NULL,
    PRIMARY KEY (game_id, broadcast_id)
);

CREATE INDEX broadcast_games_broadcast_id_idx ON broadcast_games (broadcast_id);

CREATE TABLE broadcast_game_prices (
    broadcast_id text NOT NULL,
    game_id text NOT NULL,
    currency_code text NOT NULL,
    amount_minor bigint NOT NULL CHECK (amount_minor >= 0),
    PRIMARY KEY (broadcast_id, game_id, currency_code),
    FOREIGN KEY (game_id, broadcast_id)
        REFERENCES broadcast_games (game_id, broadcast_id)
        ON DELETE CASCADE
);

CREATE TABLE broadcast_review_prompts (
    id text PRIMARY KEY,
    opened_at timestamptz NOT NULL,
    closed_at timestamptz
);

CREATE UNIQUE INDEX broadcast_review_prompts_one_open_idx
    ON broadcast_review_prompts ((true))
    WHERE closed_at IS NULL;

CREATE TABLE discord_invalid_request_counts (
    run_id text NOT NULL,
    minute_started_at timestamptz NOT NULL,
    invalid_count bigint NOT NULL CHECK (invalid_count >= 0),
    PRIMARY KEY (run_id, minute_started_at)
);

CREATE TABLE discord_ip_cooldown (
    id boolean PRIMARY KEY CHECK (id),
    blocked_until timestamptz NOT NULL
);

CREATE TABLE broadcast_targets (
    broadcast_id text NOT NULL REFERENCES broadcasts (id) ON DELETE CASCADE,
    guild_id text NOT NULL,
    guild_discord_id text NOT NULL,
    role_id text,
    channel_id text,
    thread_id text,
    webhook_id text,
    webhook_token text,
    language_code text NOT NULL,
    currency_code text NOT NULL,
    delivery_type text NOT NULL,
    status text NOT NULL DEFAULT 'pending',
    next_message_index integer NOT NULL DEFAULT 0 CHECK (next_message_index >= 0),
    delivery_deadline_at timestamptz,
    lease_owner text,
    lease_expires_at timestamptz,
    attempt_count integer NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    next_attempt_at timestamptz NOT NULL,
    last_status_code integer,
    last_error text,
    sent_at timestamptz,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (broadcast_id, guild_id),
    CONSTRAINT broadcast_targets_delivery_type_check CHECK (
        delivery_type IN ('webhook', 'message')
    ),
    CONSTRAINT broadcast_targets_status_check CHECK (
        status IN ('pending', 'sending', 'succeeded', 'failed', 'disabled')
    ),
    CONSTRAINT broadcast_targets_destination_check CHECK (
        (delivery_type = 'webhook'
            AND webhook_id IS NOT NULL
            AND (
                webhook_token IS NOT NULL
                OR status IN ('succeeded', 'failed', 'disabled')
            ))
        OR
        (delivery_type = 'message' AND channel_id IS NOT NULL)
    )
);

CREATE INDEX broadcast_targets_pending_idx
    ON broadcast_targets (broadcast_id, delivery_type, updated_at, guild_id)
    INCLUDE (next_attempt_at, delivery_deadline_at)
    WHERE status = 'pending';

CREATE INDEX broadcast_targets_expired_idx
    ON broadcast_targets (broadcast_id, delivery_type, delivery_deadline_at, guild_id)
    WHERE status = 'pending' AND delivery_deadline_at IS NOT NULL;

CREATE INDEX broadcast_targets_sending_idx
    ON broadcast_targets (broadcast_id, delivery_type, lease_expires_at, guild_id)
    WHERE status = 'sending';

CREATE INDEX broadcast_targets_lease_owner_idx
    ON broadcast_targets (lease_owner)
    WHERE status = 'sending';

CREATE INDEX broadcast_targets_active_broadcast_idx
    ON broadcast_targets (broadcast_id)
    WHERE status IN ('pending', 'sending');

CREATE TABLE broadcast_delivery_attempts (
    id text PRIMARY KEY,
    delivery_type text NOT NULL,
    status_code integer NOT NULL,
    result text NOT NULL,
    success boolean NOT NULL,
    guild_id text NOT NULL,
    broadcast_id text NOT NULL REFERENCES broadcasts (id) ON DELETE CASCADE ON UPDATE CASCADE,
    created_at timestamptz NOT NULL
);

CREATE INDEX broadcast_delivery_attempts_guild_idx
    ON broadcast_delivery_attempts (guild_id, created_at);

CREATE INDEX broadcast_delivery_attempts_broadcast_idx
    ON broadcast_delivery_attempts (broadcast_id, guild_id);

CREATE TABLE dashboard_sessions (
    id text PRIMARY KEY,
    token_hash bytea NOT NULL UNIQUE,
    discord_user_id text NOT NULL,
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL
);

CREATE INDEX dashboard_sessions_expires_idx ON dashboard_sessions (expires_at);

CREATE TABLE push_subscriptions (
    endpoint text PRIMARY KEY,
    discord_user_id text NOT NULL,
    p256dh text NOT NULL,
    auth text NOT NULL,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    last_success_at timestamptz
);

CREATE TABLE admin_notifications (
    id text PRIMARY KEY,
    kind text NOT NULL,
    game_import_id text REFERENCES game_imports (id) ON DELETE CASCADE,
    broadcast_id text REFERENCES broadcasts (id) ON DELETE CASCADE,
    broadcast_prompt_id text REFERENCES broadcast_review_prompts (id) ON DELETE CASCADE,
    title text NOT NULL,
    body text NOT NULL,
    path text NOT NULL,
    attempt_count integer NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    next_attempt_at timestamptz NOT NULL,
    lease_owner text,
    lease_expires_at timestamptz,
    sent_at timestamptz,
    cancelled_at timestamptz,
    last_error text,
    created_at timestamptz NOT NULL,
    CONSTRAINT admin_notifications_kind_check CHECK (
        kind IN ('test', 'import_review', 'broadcast_ready', 'broadcast_complete')
    ),
    CONSTRAINT admin_notifications_subject_check CHECK (
        (kind = 'test'
            AND game_import_id IS NULL
            AND broadcast_id IS NULL
            AND broadcast_prompt_id IS NULL)
        OR
        (kind = 'import_review'
            AND game_import_id IS NOT NULL
            AND broadcast_id IS NULL
            AND broadcast_prompt_id IS NULL)
        OR
        (kind = 'broadcast_ready'
            AND game_import_id IS NULL
            AND broadcast_id IS NULL
            AND broadcast_prompt_id IS NOT NULL)
        OR
        (kind = 'broadcast_complete'
            AND game_import_id IS NULL
            AND broadcast_id IS NOT NULL
            AND broadcast_prompt_id IS NULL)
    )
);

CREATE UNIQUE INDEX admin_notifications_import_key
    ON admin_notifications (kind, game_import_id)
    WHERE game_import_id IS NOT NULL;
CREATE UNIQUE INDEX admin_notifications_broadcast_key
    ON admin_notifications (kind, broadcast_id)
    WHERE broadcast_id IS NOT NULL;
CREATE UNIQUE INDEX admin_notifications_broadcast_prompt_key
    ON admin_notifications (kind, broadcast_prompt_id)
    WHERE broadcast_prompt_id IS NOT NULL;
CREATE INDEX admin_notifications_pending_idx
    ON admin_notifications (next_attempt_at, created_at)
    WHERE sent_at IS NULL AND cancelled_at IS NULL;
CREATE INDEX admin_notifications_lease_idx
    ON admin_notifications (lease_expires_at)
    WHERE sent_at IS NULL AND cancelled_at IS NULL;
