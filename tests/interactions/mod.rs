mod follow_ups;

use chrono::{DateTime, Duration, Utc};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};

use crate::{game_review::GameReviewStore, test_app::TestApp};

const MANAGE_SERVER: &str = "32";
const EPHEMERAL: u64 = 64;

fn dm_command(name: &str) -> Value {
    json!({
        "type": 2,
        "user": {"id": "user-1"},
        "data": {"name": name},
    })
}

fn guild_command(name: &str, permissions: &str) -> Value {
    json!({
        "type": 2,
        "guild_id": "guild-1",
        "member": {"user": {"id": "user-1"}, "permissions": permissions},
        "data": {"name": name},
    })
}

fn set_command(setting: &str, value: &str, permissions: &str) -> Value {
    json!({
        "type": 2,
        "guild_id": "guild-1",
        "member": {"user": {"id": "user-1"}, "permissions": permissions},
        "data": {
            "name": "set",
            "options": [{
                "name": setting,
                "type": 1,
                "options": [{"name": setting, "type": 3, "value": value}],
            }],
        },
    })
}

fn remove_command(setting: &str) -> Value {
    json!({
        "type": 2,
        "guild_id": "guild-1",
        "member": {"user": {"id": "user-1"}, "permissions": MANAGE_SERVER},
        "data": {
            "name": "remove",
            "options": [{"name": setting, "type": 1}],
        },
    })
}

async fn add_guild_with_destination(app: &TestApp) {
    app.add_guild("guild-1", "en", "USD").await;
    sqlx::query(
        "UPDATE discord_guilds
         SET channel_id = 'channel-1', thread_id = 'thread-1', role_id = 'role-1',
             webhook_id = 'webhook-1', webhook_token = 'token-1'
         WHERE discord_id = 'guild-1'",
    )
    .execute(&app.pool)
    .await
    .unwrap();
}

fn set_role_command(role_id: &str) -> Value {
    json!({
        "type": 2,
        "guild_id": "guild-1",
        "member": {"user": {"id": "user-1"}, "permissions": MANAGE_SERVER},
        "data": {
            "name": "set",
            "options": [{
                "name": "role",
                "type": 1,
                "options": [{"name": "role", "type": 8, "value": role_id}],
            }],
        },
    })
}

fn set_autocomplete(setting: &str, query: &str) -> Value {
    json!({
        "type": 4,
        "guild_id": "guild-1",
        "member": {"user": {"id": "user-1"}, "permissions": MANAGE_SERVER},
        "data": {
            "name": "set",
            "options": [{
                "name": setting,
                "type": 1,
                "options": [{"name": setting, "type": 3, "value": query, "focused": true}],
            }],
        },
    })
}

#[sqlx::test(migrations = "./migrations")]
async fn answers_discord_ping(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&json!({"type": 1})).await;

    assert_eq!(response, json!({"type": 1}));
}

#[sqlx::test(migrations = "./migrations")]
async fn rejects_requests_not_signed_by_discord(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    let stranger = SigningKey::from_bytes(&[9; 32]);

    let response = app
        .interaction_signed_by(&stranger, &json!({"type": 1}))
        .await;

    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "./migrations")]
async fn rejects_stale_interaction_timestamps(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    let stale = app.clock.utc().timestamp() - 400;

    let response = app
        .interaction_with_timestamp(stale, &json!({"type": 1}))
        .await;

    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);

    for extreme in [i64::MIN, app.clock.utc().timestamp().wrapping_sub(i64::MIN)] {
        let response = app
            .interaction_with_timestamp(extreme, &json!({"type": 1}))
            .await;
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn commands_are_logged(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    app.interaction(&set_command("language", "de", MANAGE_SERVER))
        .await;
    app.wait_tasks().await;

    let log: (
        String,
        String,
        Option<String>,
        Option<String>,
        DateTime<Utc>,
    ) = sqlx::query_as(
        "SELECT command, sender_id, guild_discord_id, details, created_at
         FROM discord_command_logs",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(
        log,
        (
            "set language".to_owned(),
            "user-1".to_owned(),
            Some("guild-1".to_owned()),
            Some("language de".to_owned()),
            app.clock.utc(),
        )
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn free_says_when_there_are_no_games(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&dm_command("free")).await;

    assert_eq!(response["type"], 4);
    assert_eq!(
        response["data"]["embeds"][0]["title"],
        "No free games at the moment"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn free_shows_games_in_the_guild_language_and_currency(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.add_guild("guild-1", "de", "EUR").await;
    app.publish_game(app.free_game("A Game", &[("USD", 2999), ("EUR", 2499)]))
        .await;

    let response = app.interaction(&guild_command("free", "0")).await;

    let embed = &response["data"]["embeds"][0];
    assert_eq!(embed["title"], "A Game");
    let description = embed["description"].as_str().unwrap();
    assert!(description.contains("~~24,99 €~~"));
    assert!(description.contains("Kostenlos!"));
    assert!(description.contains("https://epicfreegames.net/invite"));
    assert!(description.contains("https://discord.gg/49UQcJe"));
    assert!(description.contains("https://epicfreegames.net)"));
    assert!(response["data"].get("content").is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn free_keeps_the_name_set_on_the_dashboard_after_a_new_scrape(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.publish_game(app.free_game("A Game", &[("USD", 2999)]))
        .await;
    let game_id: String = sqlx::query_scalar("SELECT id FROM games")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    app.data
        .rename_game(&game_id, Some("A Better Name"))
        .await
        .unwrap();
    app.publish_game(app.free_game("A Game", &[("USD", 1999)]))
        .await;

    let response = app.interaction(&dm_command("free")).await;

    assert_eq!(response["data"]["embeds"][0]["title"], "A Better Name");
}

#[sqlx::test(migrations = "./migrations")]
async fn up_shows_only_upcoming_games_with_their_start(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    let starts_at = app.clock.utc() + Duration::days(2);
    let mut upcoming = app.free_game("Next Game", &[("USD", 1999)]);
    upcoming.starts_at = starts_at;
    upcoming.ends_at = starts_at + Duration::days(7);
    app.publish_game(upcoming).await;
    app.publish_game(app.free_game("Current Game", &[("USD", 2999)]))
        .await;

    let response = app.interaction(&dm_command("up")).await;

    let embeds = response["data"]["embeds"].as_array().unwrap();
    assert_eq!(embeds.len(), 1);
    assert_eq!(embeds[0]["title"], "Next Game");
    let description = embeds[0]["description"].as_str().unwrap();
    assert!(description.contains(&format!("🟢 <t:{}:R>", starts_at.timestamp())));
}

#[sqlx::test(migrations = "./migrations")]
async fn up_says_when_there_are_no_upcoming_games(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.publish_game(app.free_game("Current Game", &[("USD", 2999)]))
        .await;

    let response = app.interaction(&dm_command("up")).await;

    assert_eq!(
        response["data"]["embeds"][0]["title"],
        "No upcoming free games at the moment"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn help_links_to_commands_and_support(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&dm_command("help")).await;

    let embed = &response["data"]["embeds"][0];
    assert_eq!(embed["title"], "Help");
    let description = embed["description"].as_str().unwrap();
    assert!(description.contains("https://epicfreegames.net/commands"));
    assert!(description.contains("https://discord.gg/49UQcJe"));
    assert!(!description.contains('<'));
}

#[sqlx::test(migrations = "./migrations")]
async fn help_uses_the_guild_language(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.add_guild("guild-1", "de", "EUR").await;

    let response = app.interaction(&guild_command("help", "0")).await;

    assert_eq!(response["data"]["embeds"][0]["title"], "Hilfe");
}

#[sqlx::test(migrations = "./migrations")]
async fn invite_links_to_the_invite_page(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&dm_command("invite")).await;

    let embed = &response["data"]["embeds"][0];
    assert_eq!(embed["title"], "Invite");
    assert!(
        embed["description"]
            .as_str()
            .unwrap()
            .starts_with("https://epicfreegames.net/invite")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn settings_needs_the_manage_server_permission(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&guild_command("settings", "0")).await;

    assert_eq!(response["data"]["flags"], EPHEMERAL);
    let description = response["data"]["embeds"][0]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("**manage server**"));
}

#[sqlx::test(migrations = "./migrations")]
async fn administrator_permission_allows_manage_guild_commands(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&guild_command("settings", "8")).await;

    assert_eq!(response["data"]["embeds"][0]["title"], "Settings");
}

#[sqlx::test(migrations = "./migrations")]
async fn settings_shows_defaults_for_a_new_guild(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app
        .interaction(&guild_command("settings", MANAGE_SERVER))
        .await;

    assert_eq!(response["data"]["flags"], EPHEMERAL);
    let description = response["data"]["embeds"][0]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("Not set, you can set one with `/set channel`"));
    assert!(description.contains("Not set, you can set one with `/set role`"));
    assert!(description.contains("English"));
    assert!(description.contains("$ Dollar (USD)"));
}

#[sqlx::test(migrations = "./migrations")]
async fn settings_shows_the_guild_settings(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.add_guild("guild-1", "de", "EUR").await;
    sqlx::query(
        "UPDATE discord_guilds
         SET channel_id = 'channel-1', thread_id = 'thread-1', role_id = '1'
         WHERE discord_id = 'guild-1'",
    )
    .execute(&app.pool)
    .await
    .unwrap();

    let response = app
        .interaction(&guild_command("settings", MANAGE_SERVER))
        .await;

    let embed = &response["data"]["embeds"][0];
    assert_eq!(embed["title"], "Einstellungen");
    let description = embed["description"].as_str().unwrap();
    assert!(description.contains("<#thread-1>"));
    assert!(description.contains("@everyone"));
    assert!(description.contains("Deutsch"));
    assert!(description.contains("€ Euro (EUR)"));
}

#[sqlx::test(migrations = "./migrations")]
async fn set_language_switches_the_guild_language(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app
        .interaction(&set_command("language", "de", MANAGE_SERVER))
        .await;

    assert_eq!(response["data"]["flags"], EPHEMERAL);
    let embeds = response["data"]["embeds"].as_array().unwrap();
    assert_eq!(embeds[0]["title"], "✅");
    assert_eq!(embeds[1]["title"], "Einstellungen");
    let help = app.interaction(&guild_command("help", "0")).await;
    assert_eq!(help["data"]["embeds"][0]["title"], "Hilfe");
}

#[sqlx::test(migrations = "./migrations")]
async fn set_currency_changes_the_prices_free_shows(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    app.publish_game(app.free_game("A Game", &[("USD", 2999), ("EUR", 2499)]))
        .await;

    app.interaction(&set_command("currency", "EUR", MANAGE_SERVER))
        .await;

    let free = app.interaction(&guild_command("free", "0")).await;
    let description = free["data"]["embeds"][0]["description"].as_str().unwrap();
    assert!(description.contains("~~24,99 €~~"));
}

#[sqlx::test(migrations = "./migrations")]
async fn set_keeps_the_other_settings(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    app.interaction(&set_command("language", "de", MANAGE_SERVER))
        .await;
    app.interaction(&set_command("currency", "EUR", MANAGE_SERVER))
        .await;

    let settings = app
        .interaction(&guild_command("settings", MANAGE_SERVER))
        .await;
    let description = settings["data"]["embeds"][0]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("Deutsch"));
    assert!(description.contains("€ Euro (EUR)"));
}

#[sqlx::test(migrations = "./migrations")]
async fn set_rejects_an_unknown_language(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app
        .interaction(&set_command("language", "xx", MANAGE_SERVER))
        .await;

    assert_eq!(response["data"]["flags"], EPHEMERAL);
    assert_eq!(response["data"]["embeds"][0]["title"], "Error");
    let help = app.interaction(&guild_command("help", "0")).await;
    assert_eq!(help["data"]["embeds"][0]["title"], "Help");
}

#[sqlx::test(migrations = "./migrations")]
async fn set_needs_the_manage_server_permission(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    app.interaction(&set_command("language", "de", "0")).await;

    let help = app.interaction(&guild_command("help", "0")).await;
    assert_eq!(help["data"]["embeds"][0]["title"], "Help");
}

#[sqlx::test(migrations = "./migrations")]
async fn language_autocomplete_finds_languages_by_name(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&set_autocomplete("language", "deu")).await;

    assert_eq!(response["type"], 8);
    assert_eq!(
        response["data"]["choices"],
        json!([{"name": "Deutsch", "value": "de"}])
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn language_autocomplete_finds_languages_by_code(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&set_autocomplete("language", "ja")).await;

    assert_eq!(response["type"], 8);
    assert_eq!(
        response["data"]["choices"],
        json!([{"name": "日本語", "value": "ja"}])
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn currency_autocomplete_lists_the_first_twenty_without_a_query(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&set_autocomplete("currency", "")).await;

    let choices = response["data"]["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 20);
    assert_eq!(
        choices[0],
        json!({"name": "$ Dollar (USD)", "value": "USD"})
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn currency_autocomplete_puts_earlier_matches_first(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&set_autocomplete("currency", "ru")).await;

    let values: Vec<_> = response["data"]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["value"].as_str().unwrap())
        .collect();
    assert_eq!(values, ["RUB", "BYN", "INR", "IDR"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn remove_role_stops_pinging_the_role(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_with_destination(&app).await;

    let response = app.interaction(&remove_command("role")).await;

    let description = response["data"]["embeds"][1]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("Not set, you can set one with `/set role`"));
    assert!(description.contains("<#thread-1>"));
}

#[sqlx::test(migrations = "./migrations")]
async fn remove_channel_forgets_the_destination_and_webhook(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;
    add_guild_with_destination(&app).await;
    let webhook = app.discord.add_webhook("channel-1", "application-1");
    sqlx::query("UPDATE discord_guilds SET webhook_id = $1, webhook_token = $2")
        .bind(&webhook.id)
        .bind(&webhook.token)
        .execute(&app.pool)
        .await
        .unwrap();

    let response = app.interaction(&remove_command("channel")).await;

    let description = response["data"]["embeds"][1]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("Not set, you can set one with `/set channel`"));
    assert!(description.contains("<@&role-1>"));
    let destination: (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT channel_id, thread_id, webhook_id, webhook_token
             FROM discord_guilds WHERE discord_id = 'guild-1'",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(destination, (None, None, None, None));
    app.discord.webhook_deleted(&webhook.id).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn remove_in_a_new_guild_shows_defaults_without_saving_it(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&remove_command("role")).await;

    assert_eq!(response["data"]["embeds"][0]["title"], "✅");
    let guilds: i64 = sqlx::query_scalar("SELECT count(*) FROM discord_guilds")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(guilds, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn debug_shows_the_guild_id_to_anyone(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&guild_command("debug", "0")).await;

    assert_eq!(response["data"]["flags"], EPHEMERAL);
    assert_eq!(
        response["data"]["embeds"][0]["description"],
        "**Guild ID:** guild-1"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn set_role_pings_the_role(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    let response = app.interaction(&set_role_command("role-2")).await;

    let embeds = response["data"]["embeds"].as_array().unwrap();
    assert!(
        embeds[0]["description"]
            .as_str()
            .unwrap()
            .starts_with("I'll mention/ping <@&role-2>")
    );
    assert!(
        embeds[1]["description"]
            .as_str()
            .unwrap()
            .contains("<@&role-2>")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn set_role_to_the_guild_role_pings_everyone(pool: sqlx::PgPool) {
    let app = TestApp::start(pool).await;

    app.interaction(&set_role_command("guild-1")).await;

    let settings = app
        .interaction(&guild_command("settings", MANAGE_SERVER))
        .await;
    let description = settings["data"]["embeds"][0]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("@everyone"));
    assert!(!description.contains("<@&"));
}
