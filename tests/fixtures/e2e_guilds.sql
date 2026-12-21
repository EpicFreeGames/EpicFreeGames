INSERT INTO discord_guilds (id, discord_id, channel_id, webhook_id, webhook_token, created_at)
VALUES
    ('e2e-webhook-guild', '200000000000000001', '300000000000000001', '400000000000000001', 'e2e-webhook-token', now()),
    ('e2e-message-guild', '200000000000000002', '300000000000000002', NULL, NULL, now());

INSERT INTO broadcasts (id, created_at, status, completed_at, sent_count, failed_count)
VALUES ('e2e-finished-broadcast', now(), 'completed', now(), 1, 1);

INSERT INTO broadcast_delivery_attempts
    (id, delivery_type, status_code, result, success, guild_id, broadcast_id, created_at)
VALUES
    ('e2e-failed-attempt', 'webhook', 404, 'Unknown Webhook', false, 'e2e-webhook-guild', 'e2e-finished-broadcast', now()),
    ('e2e-retried-attempt', 'message', 429, 'You are being rate limited.', false, 'e2e-message-guild', 'e2e-finished-broadcast', now()),
    ('e2e-sent-attempt', 'message', 200, 'OK', true, 'e2e-message-guild', 'e2e-finished-broadcast', now());

INSERT INTO discord_command_logs (id, command, sender_id, guild_discord_id, created_at)
VALUES
    ('e2e-set-channel', 'set channel', '500000000000000001', '200000000000000001', now()),
    ('e2e-free', 'free', '500000000000000001', '200000000000000001', now());
