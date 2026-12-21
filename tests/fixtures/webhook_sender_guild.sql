INSERT INTO discord_guilds
    (id, discord_id, role_id, channel_id, thread_id, webhook_id, webhook_token,
     language_code, currency_code, created_at)
VALUES
    ('webhook-sender-guild', '200000000000000010', '300000000000000010',
     '400000000000000010', '500000000000000010', '600000000000000010',
     'webhook-sender-token', 'de', 'EUR', now());
