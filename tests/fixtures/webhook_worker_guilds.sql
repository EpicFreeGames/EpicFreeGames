INSERT INTO discord_guilds (id, discord_id, webhook_id, webhook_token, created_at)
SELECT 'guild-' || lpad(id::text, 3, '0'),
       'discord-' || id,
       lpad(id::text, 3, '0'),
       'secret',
       now()
FROM generate_series(0, 104) AS id;
