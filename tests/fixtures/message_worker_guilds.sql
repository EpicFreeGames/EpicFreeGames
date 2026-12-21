INSERT INTO discord_guilds (id, discord_id, channel_id, created_at)
SELECT 'guild-' || lpad(id::text, 3, '0'),
       'discord-' || id,
       lpad(id::text, 3, '0'),
       now()
FROM generate_series(0, 104) AS id;
