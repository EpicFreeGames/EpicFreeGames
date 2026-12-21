use serde_json::{Value, json};

use super::{EPHEMERAL, MANAGE_SERVER, guild_command, set_role_command};
use crate::{
    config::Environment,
    test_app::{
        TestApp,
        fake_discord::{
            Answer, BOT_ID, EMBED_LINKS, MANAGE_WEBHOOKS, MENTION_EVERYONE, SEND_MESSAGES,
            SEND_MESSAGES_IN_THREADS, VIEW_CHANNEL,
        },
    },
};

const BOT_ROLE: &str = "bot-role";

fn with_reply_token(mut interaction: Value, token: &str) -> Value {
    interaction["application_id"] = json!(BOT_ID);
    interaction["token"] = json!(token);
    interaction
}

fn set_channel_command(setting: &str, channel_id: &str, token: &str) -> Value {
    with_reply_token(
        json!({
            "type": 2,
            "guild_id": "guild-1",
            "member": {"user": {"id": "user-1"}, "permissions": MANAGE_SERVER},
            "data": {
                "name": "set",
                "options": [{
                    "name": setting,
                    "type": 1,
                    "options": [{"name": setting, "type": 7, "value": channel_id}],
                }],
            },
        }),
        token,
    )
}

fn test_command(token: &str) -> Value {
    with_reply_token(guild_command("test", MANAGE_SERVER), token)
}

fn add_guild_the_bot_can_use(app: &TestApp) {
    app.discord
        .add_guild("guild-1", VIEW_CHANNEL | SEND_MESSAGES | EMBED_LINKS);
    app.discord.give_bot_role(
        "guild-1",
        BOT_ROLE,
        MANAGE_WEBHOOKS | SEND_MESSAGES_IN_THREADS,
    );
    app.discord.add_channel("guild-1", "channel-1");
    app.discord.add_channel("guild-1", "channel-2");
}

fn description(embed: &Value) -> &str {
    embed["description"].as_str().unwrap()
}

fn permission<'a>(embed: &'a Value, name: &str) -> &'a str {
    description(embed)
        .lines()
        .map(|line| line.trim_matches('`'))
        .find(|line| line.starts_with(name))
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn set_channel_makes_a_webhook_and_posts_the_free_games(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.publish_game(app.free_game("A Game", &[("USD", 2999)]))
        .await;

    let response = app
        .interaction(&set_channel_command("channel", "channel-1", "set-1"))
        .await;

    assert_eq!(
        response,
        json!({"type": 5, "data": {
            "allowed_mentions": {"parse": [], "roles": []},
            "embeds": [],
            "flags": EPHEMERAL,
        }})
    );
    let reply = app.discord.reply("set-1").await;
    assert!(description(&reply["embeds"][0]).contains("<#channel-1>"));
    assert!(description(&reply["embeds"][1]).contains("<#channel-1>"));
    let webhooks = app.discord.webhooks("channel-1");
    assert_eq!(webhooks.len(), 1);
    assert_eq!(webhooks[0].owner_id, BOT_ID);
    assert_eq!(
        webhooks[0].name.as_deref(),
        Some("EpicFreeGames Notifications")
    );
    let games = app.discord.sent(0).await;
    assert_eq!(games.destination, webhooks[0].id);
    assert_eq!(games.thread_id, None);
    assert_eq!(games.body["embeds"][0]["title"], "A Game");
}

#[sqlx::test(migrations = "./migrations")]
async fn notprod_uses_distinct_webhook_name_and_avatar(pool: sqlx::PgPool) {
    let app = TestApp::start_with_env(pool, Environment::NotProd).await;
    add_guild_the_bot_can_use(&app);

    app.interaction(&set_channel_command("channel", "channel-1", "set-notprod"))
        .await;
    let _reply = app.discord.reply("set-notprod").await;

    let webhooks = app.discord.webhooks("channel-1");
    assert_eq!(webhooks.len(), 1);
    assert_eq!(
        webhooks[0].name.as_deref(),
        Some("notprod EpicFreeGames Notifications")
    );
    let avatar = webhooks[0].avatar.as_deref().unwrap();
    assert!(avatar.starts_with("data:image/png;base64,"));
    assert_ne!(
        avatar,
        format!(
            "data:image/png;base64,{}",
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                include_bytes!("../../src/interactions/webhook-avatar.png")
            )
        )
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn set_channel_lists_the_permissions_the_bot_is_missing(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.discord
        .overwrite("channel-1", BOT_ROLE, 0, MANAGE_WEBHOOKS);

    app.interaction(&set_channel_command("channel", "channel-1", "set-1"))
        .await;

    let reply = app.discord.reply("set-1").await;
    let embed = &reply["embeds"][0];
    assert!(permission(embed, "View channel").ends_with("✔️"));
    assert!(permission(embed, "Manage webhooks").ends_with("❌ Missing!"));
    assert!(app.discord.webhooks("channel-1").is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_member_overwrite_beats_a_role_overwrite(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.discord
        .overwrite("channel-1", BOT_ROLE, 0, MANAGE_WEBHOOKS);
    app.discord
        .overwrite("channel-1", BOT_ID, MANAGE_WEBHOOKS, 0);

    app.interaction(&set_channel_command("channel", "channel-1", "set-1"))
        .await;

    let reply = app.discord.reply("set-1").await;
    assert_eq!(reply["embeds"][0]["title"], "✅");
}

#[sqlx::test(migrations = "./migrations")]
async fn set_channel_does_not_require_mention_everyone_when_a_role_is_set(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.interaction(&set_role_command("role-2")).await;

    app.interaction(&set_channel_command("channel", "channel-1", "set-1"))
        .await;

    let reply = app.discord.reply("set-1").await;
    assert_eq!(reply["embeds"][0]["title"], "✅");
}

#[sqlx::test(migrations = "./migrations")]
async fn set_channel_reuses_the_bots_own_webhook(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    let existing = app.discord.add_webhook("channel-1", BOT_ID);

    app.interaction(&set_channel_command("channel", "channel-1", "set-1"))
        .await;

    app.discord.reply("set-1").await;
    assert_eq!(app.discord.webhooks("channel-1"), vec![existing]);
}

#[sqlx::test(migrations = "./migrations")]
async fn set_channel_refuses_a_channel_with_fifteen_webhooks(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    for _ in 0..15 {
        app.discord.add_webhook("channel-1", "someone-else");
    }

    app.interaction(&set_channel_command("channel", "channel-1", "set-1"))
        .await;

    let reply = app.discord.reply("set-1").await;
    assert_eq!(reply["embeds"][0]["title"], "Too many webhooks");
    assert_eq!(app.discord.webhooks("channel-1").len(), 15);
}

#[sqlx::test(migrations = "./migrations")]
async fn moving_to_another_channel_deletes_the_old_webhook(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.interaction(&set_channel_command("channel", "channel-1", "set-1"))
        .await;
    app.discord.reply("set-1").await;
    let old_webhook_id = app.discord.webhooks("channel-1")[0].id.clone();

    app.interaction(&set_channel_command("channel", "channel-2", "set-2"))
        .await;

    app.discord.reply("set-2").await;
    app.discord.webhook_deleted(&old_webhook_id).await;
    assert!(app.discord.webhooks("channel-1").is_empty());
    assert_eq!(app.discord.webhooks("channel-2").len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn set_thread_posts_through_the_parent_channels_webhook(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.discord.add_thread("guild-1", "thread-1", "channel-1");
    app.publish_game(app.free_game("A Game", &[("USD", 2999)]))
        .await;

    app.interaction(&set_channel_command("thread", "thread-1", "set-1"))
        .await;

    let reply = app.discord.reply("set-1").await;
    assert!(description(&reply["embeds"][0]).contains("<#thread-1>"));
    assert_eq!(app.discord.webhooks("channel-1").len(), 1);
    let games = app.discord.sent(0).await;
    assert_eq!(games.thread_id.as_deref(), Some("thread-1"));
}

#[sqlx::test(migrations = "./migrations")]
async fn set_thread_does_not_require_send_messages_in_threads(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.discord.add_thread("guild-1", "thread-1", "channel-1");
    app.discord
        .overwrite("channel-1", "guild-1", 0, SEND_MESSAGES_IN_THREADS);
    app.discord
        .overwrite("channel-1", BOT_ROLE, 0, SEND_MESSAGES_IN_THREADS);

    app.interaction(&set_channel_command("thread", "thread-1", "set-1"))
        .await;

    let reply = app.discord.reply("set-1").await;
    assert_eq!(reply["embeds"][0]["title"], "✅");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_asks_to_set_a_channel_first(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&test_command("test-1")).await;

    assert_eq!(response["data"]["flags"], EPHEMERAL);
    assert!(
        description(&response["data"]["embeds"][0]).starts_with("You have to set a channel first!")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_pings_the_role_in_the_set_channel(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.discord
        .give_bot_role("guild-1", "mention-role", MENTION_EVERYONE);
    app.interaction(&set_role_command("role-2")).await;
    app.interaction(&set_channel_command("channel", "channel-1", "set-1"))
        .await;
    app.discord.reply("set-1").await;

    let response = app.interaction(&test_command("test-1")).await;

    assert_eq!(response["type"], 5);
    assert_eq!(app.discord.reply("test-1").await["content"], "✅");
    let message = app.discord.sent(0).await;
    assert_eq!(message.body["content"], "<@&role-2>");
    assert_eq!(message.body["allowed_mentions"]["roles"], json!(["role-2"]));
    assert_eq!(message.body["embeds"][0]["title"], "Testing");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_refused_move_keeps_the_old_webhook(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.interaction(&set_channel_command("channel", "channel-1", "set-1"))
        .await;
    app.discord.reply("set-1").await;
    for _ in 0..15 {
        app.discord.add_webhook("channel-2", "someone-else");
    }

    app.interaction(&set_channel_command("channel", "channel-2", "set-2"))
        .await;

    app.discord.reply("set-2").await;
    assert_eq!(app.discord.webhooks("channel-1").len(), 1);
    let settings = app
        .interaction(&guild_command("settings", MANAGE_SERVER))
        .await;
    assert!(description(&settings["data"]["embeds"][0]).contains("<#channel-1>"));
}

#[sqlx::test(migrations = "./migrations")]
async fn set_channel_rejects_a_channel_from_another_guild(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.discord.add_guild(
        "guild-2",
        VIEW_CHANNEL | SEND_MESSAGES | EMBED_LINKS | MANAGE_WEBHOOKS,
    );
    app.discord.add_channel("guild-2", "victim-channel");

    app.interaction(&set_channel_command("channel", "victim-channel", "set-1"))
        .await;

    let reply = app.discord.reply("set-1").await;
    assert_eq!(reply["embeds"][0]["title"], "Error");
    assert!(app.discord.webhooks("victim-channel").is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn set_thread_rejects_a_thread_from_another_guild(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);
    app.discord.add_guild(
        "guild-2",
        VIEW_CHANNEL | SEND_MESSAGES | EMBED_LINKS | MANAGE_WEBHOOKS,
    );
    app.discord.add_channel("guild-2", "victim-channel");
    app.discord
        .add_thread("guild-2", "victim-thread", "victim-channel");

    app.interaction(&set_channel_command("thread", "victim-thread", "set-1"))
        .await;

    let reply = app.discord.reply("set-1").await;
    assert_eq!(reply["embeds"][0]["title"], "Error");
    assert!(app.discord.webhooks("victim-channel").is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn free_sends_more_than_ten_games_with_a_followup(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    for index in 0..11 {
        app.publish_game(app.free_game(&format!("Game {index:02}"), &[("USD", 999)]))
            .await;
    }

    let response = app
        .interaction(&with_reply_token(guild_command("free", "0"), "free-1"))
        .await;

    assert_eq!(response["data"]["embeds"].as_array().unwrap().len(), 10);
    let followup = app.discord.followup("free-1", 0).await;
    assert_eq!(followup["embeds"].as_array().unwrap().len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn heavy_commands_are_rate_limited_per_guild(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_the_bot_can_use(&app);

    for attempt in 1..=3 {
        let token = format!("set-{attempt}");
        let response = app
            .interaction(&set_channel_command("channel", "channel-1", &token))
            .await;
        assert_eq!(response["type"], 5);
        app.discord.reply(&token).await;
    }

    let throttled = app
        .interaction(&set_channel_command("channel", "channel-1", "set-4"))
        .await;
    assert_eq!(throttled["type"], 4);
    assert_eq!(throttled["data"]["flags"], EPHEMERAL);
    assert_eq!(throttled["data"]["embeds"][0]["title"], "Slow down");

    app.clock.advance(std::time::Duration::from_secs(61));
    let allowed_again = app
        .interaction(&set_channel_command("channel", "channel-1", "set-5"))
        .await;
    assert_eq!(allowed_again["type"], 5);
    app.discord.reply("set-5").await;
}

#[sqlx::test(migrations = "./migrations")]
async fn test_clears_a_missing_webhook(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.add_guild("guild-1", "en", "USD").await;
    sqlx::query(
        "UPDATE discord_guilds
         SET channel_id = 'channel-1', webhook_id = 'missing-webhook', webhook_token = 'dead-token'
         WHERE discord_id = 'guild-1'",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    app.discord.answer(
        "missing-webhook",
        [Answer::Status(
            reqwest::StatusCode::NOT_FOUND,
            r#"{"code":10015,"message":"Unknown Webhook"}"#,
        )],
    );

    let response = app.interaction(&test_command("test-1")).await;
    assert_eq!(response["type"], 5);
    let reply = app.discord.reply("test-1").await;
    assert!(description(&reply["embeds"][0]).contains("webhook is missing"));

    let retry = app.interaction(&test_command("test-2")).await;
    assert_eq!(retry["type"], 4);
    assert!(
        description(&retry["data"]["embeds"][0]).starts_with("You have to set a channel first!")
    );
}
