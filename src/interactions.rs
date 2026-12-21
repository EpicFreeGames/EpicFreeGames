mod follow_up;
pub(crate) mod texts;

use std::{error::Error, sync::Arc, time::Duration};

use async_trait::async_trait;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use texts::{TextKey, t};
use thiserror::Error;
use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;
use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{
        Body, Router, StatusCode,
        content::Json,
        error::{bad_request, unauthorized},
        request::headers,
        route,
    },
};

use crate::{
    config::Environment,
    delivery::DeliveryGame,
    discord::{
        AllowedMentions, DiscordBotClient, EVERYONE, Embed, Message, broadcast, role_mention,
    },
    money,
};

const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_SIGNATURE_AGE_SECONDS: u64 = 300;
const HEAVY_COMMAND_WINDOW: Duration = Duration::from_secs(60);
const HEAVY_COMMAND_GUILD_LIMIT: i64 = 3;
const HEAVY_COMMAND_SENDER_LIMIT: i64 = 5;
const MAX_BACKGROUND_TASKS: usize = 64;
const ADMINISTRATOR: u64 = 1 << 3;
const MANAGE_GUILD: u64 = 1 << 5;
const EPHEMERAL: u32 = 1 << 6;
const RED: u32 = 0xce3e3e;
const GRAY: u32 = 0x2f3136;
const GREEN: u32 = 0x008000;
const MAX_CHOICES: usize = 20;
const SITE: &str = "https://epicfreegames.net";
const INVITE: &str = "https://epicfreegames.net/invite";
const SUPPORT_SERVER: &str = "https://discord.gg/49UQcJe";
const SEPARATOR: &str = "\u{202f}\u{202f}\u{202f}•\u{202f}\u{202f}\u{202f}";

pub struct PreviousWebhook {
    pub webhook_id: String,
    pub webhook_token: String,
}

pub struct GuildUpdateResult {
    pub guild: Option<GuildSettings>,
    pub replaced_webhook: Option<PreviousWebhook>,
}

pub struct GuildSettings {
    pub role_id: Option<String>,
    pub channel_id: Option<String>,
    pub thread_id: Option<String>,
    pub webhook_id: Option<String>,
    pub webhook_token: Option<String>,
    pub language_code: String,
    pub currency_code: String,
}

pub enum GuildUpdate<'a> {
    Language(&'a str),
    Currency(&'a str),
    Role(&'a str),
    RemoveRole,
    RemoveChannel,
    Destination {
        channel_id: &'a str,
        thread_id: Option<&'a str>,
        webhook_id: &'a str,
        webhook_token: &'a str,
    },
}

#[derive(Debug, Error)]
#[error("could not load interaction data")]
pub struct InteractionStoreError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl InteractionStoreError {
    pub(crate) fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

pub struct HeavyCommandLog<'a> {
    pub command: &'a str,
    pub sender_id: &'a str,
    pub guild_id: &'a str,
    pub details: Option<&'a str>,
    pub window: Duration,
    pub guild_limit: i64,
    pub sender_limit: i64,
}

#[async_trait]
pub(crate) trait InteractionStore: Send + Sync {
    async fn guild_settings(
        &self,
        guild_id: &str,
    ) -> Result<Option<GuildSettings>, InteractionStoreError>;

    async fn free_games(&self) -> Result<Vec<DeliveryGame>, InteractionStoreError>;

    async fn upcoming_games(&self) -> Result<Vec<DeliveryGame>, InteractionStoreError>;

    async fn update_guild(
        &self,
        guild_id: &str,
        update: GuildUpdate<'_>,
    ) -> Result<GuildUpdateResult, InteractionStoreError>;

    async fn log_command(
        &self,
        command: &str,
        sender_id: &str,
        guild_id: Option<&str>,
        details: Option<&str>,
    ) -> Result<(), InteractionStoreError>;

    async fn try_log_heavy_command(
        &self,
        entry: HeavyCommandLog<'_>,
    ) -> Result<bool, InteractionStoreError>;

    async fn clear_dead_webhook(
        &self,
        guild_id: &str,
        webhook_id: &str,
        webhook_token: &str,
    ) -> Result<(), InteractionStoreError>;
}

struct Interactions {
    env: Environment,
    public_key: VerifyingKey,
    store: Arc<dyn InteractionStore>,
    discord: DiscordBotClient,
    tasks: TaskTracker,
    task_permits: Arc<Semaphore>,
    log_permits: Arc<Semaphore>,
}

#[derive(Deserialize)]
struct Interaction {
    #[serde(rename = "type")]
    kind: u8,
    application_id: Option<String>,
    token: Option<String>,
    guild_id: Option<String>,
    member: Option<Member>,
    user: Option<User>,
    data: Option<InteractionData>,
}

#[derive(Deserialize)]
struct Member {
    user: User,
    #[serde(default)]
    permissions: String,
}

#[derive(Deserialize)]
struct User {
    id: String,
}

#[derive(Deserialize)]
struct InteractionData {
    name: Option<String>,
    #[serde(default)]
    options: Vec<CommandOption>,
}

#[derive(Deserialize)]
struct CommandOption {
    name: String,
    #[serde(rename = "type")]
    kind: u8,
    value: Option<Value>,
    #[serde(default)]
    options: Vec<CommandOption>,
}

impl Interaction {
    fn subcommand(&self) -> Option<&CommandOption> {
        self.data
            .as_ref()?
            .options
            .first()
            .filter(|option| option.kind == 1)
    }
}

impl CommandOption {
    fn string(&self, name: &str) -> Option<&str> {
        self.options
            .iter()
            .find(|option| option.name == name)?
            .value
            .as_ref()?
            .as_str()
    }
}

#[derive(Serialize)]
struct InteractionResponse {
    #[serde(rename = "type")]
    kind: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<ResponseData>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ResponseData {
    Message(Message),
    Choices { choices: Vec<Choice> },
}

#[derive(Serialize)]
struct Choice {
    name: &'static str,
    value: &'static str,
}

pub fn router(
    env: Environment,
    public_key: [u8; 32],
    store: Arc<dyn InteractionStore>,
    discord: DiscordBotClient,
    tasks: TaskTracker,
    exports_otlp: bool,
) -> Router {
    let public_key =
        VerifyingKey::from_bytes(&public_key).expect("Discord public key is a valid key");
    let builder = Router::builder().app_context(Interactions {
        env,
        public_key,
        store,
        discord,
        tasks,
        task_permits: Arc::new(Semaphore::new(MAX_BACKGROUND_TASKS)),
        log_permits: Arc::new(Semaphore::new(MAX_BACKGROUND_TASKS)),
    });
    crate::http::register_api(builder, false, exports_otlp)
        .route(interaction)
        .build()
}

#[route(POST "/interactions")]
async fn interaction(cx: &Cx, body: Body) -> Result<(StatusCode, Json<InteractionResponse>)> {
    let bytes = crate::http::read_body(body, MAX_BODY_BYTES).await?;
    require_signature(cx, &bytes)?;
    let Json(payload) = Json::<Interaction>::from_bytes(&bytes)?;
    let name = payload.data.as_ref().and_then(|data| data.name.as_deref());
    if payload.kind == 2 && !is_heavy_command(&payload, name) {
        spawn_command_log(cx, &payload);
    }
    let response = match (payload.kind, name) {
        (1, _) => InteractionResponse {
            kind: 1,
            data: None,
        },
        (2, Some(name)) => {
            let metric_name = command_metric_name(&payload, name);
            match command(cx, &payload, name).await {
                Ok(result) => {
                    crate::metrics::record_discord_command(metric_name, result.outcome);
                    result.response
                }
                Err(error) => {
                    crate::metrics::record_discord_command(metric_name, "error");
                    return Err(error);
                }
            }
        }
        (4, Some("set")) => match autocomplete(&payload) {
            Ok(response) => {
                crate::metrics::record_discord_command("autocomplete", "ok");
                response
            }
            Err(error) => {
                crate::metrics::record_discord_command("autocomplete", "error");
                return Err(error);
            }
        },
        _ => return Err(bad_request("unsupported interaction").into()),
    };
    Ok((StatusCode::OK, Json(response)))
}

fn command_metric_name(payload: &Interaction, name: &str) -> &'static str {
    let subcommand = payload.subcommand().map(|option| option.name.as_str());
    match (name, subcommand) {
        ("free", _) => "free",
        ("up", _) => "up",
        ("help", _) => "help",
        ("invite", _) => "invite",
        ("debug", _) => "debug",
        ("settings", _) => "settings",
        ("test", _) => "test",
        ("set", Some("channel")) => "set channel",
        ("set", Some("thread")) => "set thread",
        ("set", Some("role")) => "set role",
        ("set", Some("language")) => "set language",
        ("set", Some("currency")) => "set currency",
        ("remove", Some("channel")) => "remove channel",
        ("remove", Some("role")) => "remove role",
        _ => "other",
    }
}

fn is_heavy_command(payload: &Interaction, name: Option<&str>) -> bool {
    let subcommand = payload.subcommand().map(|option| option.name.as_str());
    matches!(
        (name, subcommand),
        (Some("set"), Some("channel" | "thread"))
            | (Some("remove"), Some("channel"))
            | (Some("test"), _)
    )
}

fn command_log_entry(payload: &Interaction) -> Option<(String, Option<String>, String)> {
    let data = payload.data.as_ref()?;
    let name = data.name.as_ref()?;
    let sender = payload
        .member
        .as_ref()
        .map(|member| &member.user)
        .or(payload.user.as_ref())?;
    let (command, details) = match data.options.first() {
        Some(option) if option.kind == 1 => {
            let details = option
                .string(&option.name)
                .map(|value| format!("{} {value}", option.name));
            (format!("{name} {}", option.name), details)
        }
        _ => (name.clone(), None),
    };
    Some((command, details, sender.id.clone()))
}

fn spawn_command_log(cx: &Cx, payload: &Interaction) {
    let Some((command, details, sender_id)) = command_log_entry(payload) else {
        return;
    };
    let guild_id = payload.guild_id.clone();
    let Interactions {
        store,
        tasks,
        log_permits,
        ..
    } = interactions(cx);
    let Ok(permit) = Arc::clone(log_permits).try_acquire_owned() else {
        tracing::warn!(
            command,
            "skipping command log while interaction tasks are busy"
        );
        return;
    };
    let store = Arc::clone(store);
    tasks.spawn(async move {
        let _permit = permit;
        let result = store
            .log_command(
                &command,
                &sender_id,
                guild_id.as_deref(),
                details.as_deref(),
            )
            .await;
        if let Err(error) = result {
            tracing::warn!(?error, command, "could not log command");
        }
    });
}

struct CommandResult {
    response: InteractionResponse,
    outcome: &'static str,
}

impl CommandResult {
    fn ok(response: InteractionResponse) -> Self {
        Self {
            response,
            outcome: "ok",
        }
    }

    fn rejected(response: InteractionResponse) -> Self {
        Self {
            response,
            outcome: "rejected",
        }
    }

    fn rate_limited() -> Self {
        Self {
            response: reply(vec![command_rate_limited()], Some(EPHEMERAL)),
            outcome: "rate_limited",
        }
    }

    fn error() -> Self {
        Self {
            response: reply(vec![generic_error()], Some(EPHEMERAL)),
            outcome: "error",
        }
    }
}

enum HeavyCommandAccess {
    Allowed,
    RateLimited,
    Error,
}

async fn command(cx: &Cx, payload: &Interaction, name: &str) -> Result<CommandResult> {
    let Interactions {
        env,
        store,
        discord,
        tasks,
        task_permits,
        ..
    } = interactions(cx);
    if name == "debug" {
        let description = match payload.guild_id.as_deref() {
            Some(guild_id) => format!("**Guild ID:** {guild_id}"),
            None => "This command only shows a server ID inside a server.".to_owned(),
        };
        return Ok(CommandResult::ok(reply(
            vec![Embed {
                title: "Debug".to_owned(),
                description,
                color: GRAY,
                image: None,
            }],
            Some(EPHEMERAL),
        )));
    }
    let guild = match payload.guild_id.as_deref() {
        Some(guild_id) => match store.guild_settings(guild_id).await {
            Ok(guild) => guild,
            Err(error) => {
                tracing::warn!(?error, command = name, "could not load guild settings");
                if matches!(name, "help" | "invite") {
                    None
                } else {
                    return Ok(CommandResult::error());
                }
            }
        },
        None => None,
    };
    let (language, currency) = locale(guild.as_ref());

    let is_manage_guild_command = matches!(name, "settings" | "set" | "remove" | "test");
    if is_manage_guild_command && !can_manage_guild(payload) {
        return Ok(CommandResult::rejected(reply(
            manage_guild_needed(language),
            Some(EPHEMERAL),
        )));
    }

    let subcommand = payload.subcommand().map(|option| option.name.as_str());
    let result = match (name, subcommand) {
        ("free", _) => match store.free_games().await {
            Ok(games) => CommandResult::ok(games_response(
                cx,
                payload,
                &games,
                language,
                currency,
                t(language, TextKey::NoFreeGames),
            )),
            Err(error) => {
                tracing::warn!(?error, "could not load free games");
                CommandResult::error()
            }
        },
        ("up", _) => match store.upcoming_games().await {
            Ok(games) => CommandResult::ok(games_response(
                cx,
                payload,
                &games,
                language,
                currency,
                t(language, TextKey::NoUpcomingGames),
            )),
            Err(error) => {
                tracing::warn!(?error, "could not load upcoming games");
                CommandResult::error()
            }
        },
        ("help", _) => CommandResult::ok(reply(vec![help(language)], None)),
        ("invite", _) => CommandResult::ok(reply(vec![invite(language)], None)),
        ("settings", _) => CommandResult::ok(reply(
            vec![settings(guild.as_ref(), language, currency)],
            Some(EPHEMERAL),
        )),
        ("set", Some(setting @ ("channel" | "thread"))) => {
            let guild_id = payload
                .guild_id
                .clone()
                .ok_or_else(|| bad_request("set needs a guild"))?;
            let picked_id = payload
                .subcommand()
                .and_then(|option| option.string(setting))
                .ok_or_else(|| bad_request("set needs a channel"))?
                .to_owned();
            let follow_up = follow_up(store, discord, payload)?;
            let Ok(task_permit) = Arc::clone(task_permits).try_acquire_owned() else {
                tracing::warn!(command = "set", "interaction task permits exhausted");
                return Ok(CommandResult::error());
            };
            match allow_heavy_command(store.as_ref(), payload, &guild_id).await {
                HeavyCommandAccess::Allowed => {}
                HeavyCommandAccess::RateLimited => return Ok(CommandResult::rate_limited()),
                HeavyCommandAccess::Error => return Ok(CommandResult::error()),
            }
            CommandResult::ok(follow_up.set_destination(
                tasks,
                task_permit,
                *env,
                guild_id,
                guild,
                picked_id,
                setting == "thread",
            ))
        }
        ("test", _) => match guild {
            Some(guild) if guild.webhook_id.is_some() && guild.webhook_token.is_some() => {
                let guild_id = payload
                    .guild_id
                    .clone()
                    .ok_or_else(|| bad_request("test needs a guild"))?;
                let follow_up = follow_up(store, discord, payload)?;
                let Ok(task_permit) = Arc::clone(task_permits).try_acquire_owned() else {
                    tracing::warn!(command = "test", "interaction task permits exhausted");
                    return Ok(CommandResult::error());
                };
                match allow_heavy_command(store.as_ref(), payload, &guild_id).await {
                    HeavyCommandAccess::Allowed => {}
                    HeavyCommandAccess::RateLimited => return Ok(CommandResult::rate_limited()),
                    HeavyCommandAccess::Error => return Ok(CommandResult::error()),
                }
                CommandResult::ok(follow_up.test(tasks, task_permit, guild_id, guild))
            }
            Some(ref guild) if guild.channel_id.is_some() => CommandResult::rejected(reply(
                vec![webhook_upgrade_needed(language)],
                Some(EPHEMERAL),
            )),
            _ => CommandResult::rejected(reply(vec![set_channel_first(language)], Some(EPHEMERAL))),
        },
        ("remove", Some("channel")) => {
            let guild_id = payload
                .guild_id
                .as_deref()
                .ok_or_else(|| bad_request("settings need a guild"))?;
            match allow_heavy_command(store.as_ref(), payload, guild_id).await {
                HeavyCommandAccess::Allowed => {}
                HeavyCommandAccess::RateLimited => return Ok(CommandResult::rate_limited()),
                HeavyCommandAccess::Error => return Ok(CommandResult::error()),
            }
            let (result, replaced_webhook) = update_guild(store.as_ref(), payload, name).await?;
            if let Some(previous) = replaced_webhook {
                follow_up::remove_webhook(
                    tasks,
                    Arc::clone(task_permits),
                    discord.clone(),
                    previous.webhook_id,
                    previous.webhook_token,
                );
            }
            result
        }
        ("set" | "remove", _) => update_guild(store.as_ref(), payload, name).await?.0,
        _ => return Err(bad_request("unsupported command").into()),
    };
    Ok(result)
}

async fn update_guild(
    store: &dyn InteractionStore,
    payload: &Interaction,
    command: &str,
) -> Result<(CommandResult, Option<PreviousWebhook>)> {
    let guild_id = payload
        .guild_id
        .as_deref()
        .ok_or_else(|| bad_request("settings need a guild"))?;
    let subcommand = payload
        .subcommand()
        .ok_or_else(|| bad_request("settings need a subcommand"))?;
    let value = subcommand.string(&subcommand.name);
    let update = match (command, subcommand.name.as_str(), value) {
        ("set", "language", Some(code))
            if texts::LANGUAGES
                .iter()
                .any(|language| language.code == code) =>
        {
            GuildUpdate::Language(code)
        }
        ("set", "currency", Some(code)) if money::is_supported(code) => GuildUpdate::Currency(code),
        ("set", "language" | "currency", _) => {
            return Ok((
                CommandResult::rejected(reply(vec![generic_error()], Some(EPHEMERAL))),
                None,
            ));
        }
        ("set", "role", Some(role_id)) if role_id == guild_id => GuildUpdate::Role(EVERYONE),
        ("set", "role", Some(role_id)) => GuildUpdate::Role(role_id),
        ("remove", "role", _) => GuildUpdate::RemoveRole,
        ("remove", "channel", _) => GuildUpdate::RemoveChannel,
        _ => return Err(bad_request("unsupported settings subcommand").into()),
    };
    let is_role_update = matches!(update, GuildUpdate::Role(_));
    let GuildUpdateResult {
        guild,
        replaced_webhook,
    } = match store.update_guild(guild_id, update).await {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(?error, command, "could not update guild settings");
            return Ok((CommandResult::error(), None));
        }
    };
    let (language, currency) = locale(guild.as_ref());
    let set_role = guild
        .as_ref()
        .and_then(|guild| guild.role_id.as_deref())
        .filter(|_| is_role_update);
    let confirmation = match set_role {
        Some(role_id) => role_set(language, role_id),
        None => updated_settings(language),
    };
    Ok((
        CommandResult::ok(reply(
            vec![confirmation, settings(guild.as_ref(), language, currency)],
            Some(EPHEMERAL),
        )),
        replaced_webhook,
    ))
}

fn autocomplete(payload: &Interaction) -> Result<InteractionResponse> {
    let subcommand = payload
        .subcommand()
        .ok_or_else(|| bad_request("autocomplete needs a subcommand"))?;
    let query = subcommand
        .string(&subcommand.name)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let options: Vec<(&'static str, &'static str)> = match subcommand.name.as_str() {
        "language" => texts::LANGUAGES
            .iter()
            .map(|language| (language.name, language.code))
            .collect(),
        "currency" => money::currencies()
            .map(|(code, name)| (name, code))
            .collect(),
        _ => return Err(bad_request("unsupported autocomplete").into()),
    };
    let mut matches: Vec<_> = options
        .into_iter()
        .filter_map(|(name, value)| {
            let name_lower = name.to_lowercase();
            let match_key = if let Some(index) = name_lower.find(&query) {
                (0_u8, name_lower[..index].chars().count())
            } else {
                let value_lower = value.to_lowercase();
                let index = value_lower.find(&query)?;
                (1_u8, value_lower[..index].chars().count())
            };
            Some((match_key, name, value))
        })
        .collect();
    matches.sort_by_key(|(key, _, _)| *key);
    let choices = matches
        .into_iter()
        .take(MAX_CHOICES)
        .map(|(_, name, value)| Choice { name, value })
        .collect();
    Ok(InteractionResponse {
        kind: 8,
        data: Some(ResponseData::Choices { choices }),
    })
}

fn locale(guild: Option<&GuildSettings>) -> (&str, &str) {
    guild.map_or(("en", "USD"), |guild| {
        (guild.language_code.as_str(), guild.currency_code.as_str())
    })
}

fn follow_up(
    store: &Arc<dyn InteractionStore>,
    discord: &DiscordBotClient,
    payload: &Interaction,
) -> Result<follow_up::FollowUp> {
    let (Some(application_id), Some(token)) = (&payload.application_id, &payload.token) else {
        return Err(bad_request("interaction has no reply token").into());
    };
    Ok(follow_up::FollowUp::new(
        Arc::clone(store),
        discord.clone(),
        application_id.clone(),
        token.clone(),
    ))
}

fn set_channel_first(language: &str) -> Embed {
    Embed {
        title: "❌".to_owned(),
        description: format!(
            "{}{}",
            t(language, TextKey::SetChannelFirst),
            footer(language)
        ),
        color: RED,
        image: None,
    }
}

fn webhook_upgrade_needed(language: &str) -> Embed {
    Embed {
        title: "❌".to_owned(),
        description: format!(
            "{}{}",
            t(language, TextKey::WebhooksNotification),
            footer(language)
        ),
        color: RED,
        image: None,
    }
}

fn can_manage_guild(payload: &Interaction) -> bool {
    payload
        .member
        .as_ref()
        .and_then(|member| member.permissions.parse::<u64>().ok())
        .is_some_and(|permissions| permissions & (MANAGE_GUILD | ADMINISTRATOR) != 0)
}

fn reply(embeds: Vec<Embed>, flags: Option<u32>) -> InteractionResponse {
    InteractionResponse {
        kind: 4,
        data: Some(ResponseData::Message(Message {
            content: None,
            allowed_mentions: AllowedMentions::default(),
            embeds,
            flags,
        })),
    }
}

fn games_response(
    cx: &Cx,
    payload: &Interaction,
    games: &[DeliveryGame],
    language: &str,
    currency: &str,
    empty_title: &str,
) -> InteractionResponse {
    let Interactions {
        store,
        discord,
        tasks,
        task_permits,
        ..
    } = interactions(cx);
    let mut messages =
        broadcast::messages(games, None, language, currency, discord.clock().utc()).into_iter();
    let Some(first) = messages.next() else {
        return reply(
            vec![Embed {
                title: empty_title.to_owned(),
                description: ":(".to_owned(),
                color: RED,
                image: None,
            }],
            None,
        );
    };
    let rest: Vec<Message> = messages.collect();
    if !rest.is_empty() {
        match follow_up(store, discord, payload) {
            Ok(follow_up) => match Arc::clone(task_permits).try_acquire_owned() {
                Ok(permit) => follow_up.send_followups(tasks, permit, rest),
                Err(_) => tracing::warn!(
                    dropped_messages = rest.len(),
                    "dropping extra game followup messages while interaction tasks are busy"
                ),
            },
            Err(error) => tracing::warn!(
                ?error,
                dropped_messages = rest.len(),
                "dropping extra game followup messages without reply token"
            ),
        }
    }
    reply(first.embeds, None)
}

fn help(language: &str) -> Embed {
    let description = [
        format!("👋 {}", t(language, TextKey::HelpDesc)),
        format!(
            "📋 {}",
            t(language, TextKey::LookingForCommands)
                .replace("<commandsLink>", &format!("{SITE}/commands"))
        ),
        format!(
            "🎮 {}",
            t(language, TextKey::HowToTutorial)
                .replace("<tutorialLink>", &format!("{SITE}/tutorial"))
        ),
        format!(
            "⁉️ {}",
            t(language, TextKey::HavingProblems).replace("<serverInvite>", SUPPORT_SERVER)
        ),
        format!(
            "🚩 **{}**\n- {}",
            t(language, TextKey::WouldYouLikeToTranslate).replace("<botName>", "EpicFreeGames"),
            t(language, TextKey::IfWouldYouLikeToTranslate)
                .replace("<serverInvite>", SUPPORT_SERVER)
        ),
    ]
    .join("\n\n");
    Embed {
        title: t(language, TextKey::Help).to_owned(),
        description,
        color: GRAY,
        image: None,
    }
}

fn invite(language: &str) -> Embed {
    Embed {
        title: t(language, TextKey::Invite).to_owned(),
        description: format!("{INVITE}\n\n{}", t(language, TextKey::ThankYou)),
        color: GRAY,
        image: None,
    }
}

fn settings(guild: Option<&GuildSettings>, language: &str, currency: &str) -> Embed {
    let destination = guild
        .and_then(|guild| guild.thread_id.as_ref().or(guild.channel_id.as_ref()))
        .map_or_else(
            || t(language, TextKey::ChannelThreadNotSet).to_owned(),
            |id| format!("<#{id}>"),
        );
    let role = guild
        .and_then(|guild| guild.role_id.as_deref())
        .map_or_else(|| t(language, TextKey::RoleNotSet).to_owned(), role_mention);
    let description = format!(
        "**{}/{}:**\n{destination}\n\n**{}:**\n{role}\n\n**{}:**\n{}\n\n**{}:**\n{}{}",
        t(language, TextKey::Channel),
        t(language, TextKey::Thread),
        t(language, TextKey::Role),
        t(language, TextKey::Language),
        texts::language(language).name,
        t(language, TextKey::Currency),
        money::name(currency).unwrap_or(currency),
        footer(language),
    );
    Embed {
        title: t(language, TextKey::Settings).to_owned(),
        description,
        color: GRAY,
        image: None,
    }
}

fn role_set(language: &str, role_id: &str) -> Embed {
    Embed {
        title: "✅".to_owned(),
        description: format!(
            "{}\n\n**{}**",
            t(language, TextKey::RoleSetSuccessDesc).replace("<role>", &role_mention(role_id)),
            t(language, TextKey::UpdatedSettings),
        ),
        color: GREEN,
        image: None,
    }
}

fn updated_settings(language: &str) -> Embed {
    Embed {
        title: "✅".to_owned(),
        description: format!("**{}**", t(language, TextKey::UpdatedSettings)),
        color: GREEN,
        image: None,
    }
}

fn generic_error() -> Embed {
    Embed {
        title: "Error".to_owned(),
        description: "An error occurred. :( Please try again later.".to_owned(),
        color: RED,
        image: None,
    }
}

fn command_rate_limited() -> Embed {
    Embed {
        title: "Slow down".to_owned(),
        description: "Please wait a minute before running this command again.".to_owned(),
        color: RED,
        image: None,
    }
}

async fn allow_heavy_command(
    store: &dyn InteractionStore,
    payload: &Interaction,
    guild_id: &str,
) -> HeavyCommandAccess {
    let Some((command, details, sender_id)) = command_log_entry(payload) else {
        return HeavyCommandAccess::Error;
    };
    match store
        .try_log_heavy_command(HeavyCommandLog {
            command: &command,
            sender_id: &sender_id,
            guild_id,
            details: details.as_deref(),
            window: HEAVY_COMMAND_WINDOW,
            guild_limit: HEAVY_COMMAND_GUILD_LIMIT,
            sender_limit: HEAVY_COMMAND_SENDER_LIMIT,
        })
        .await
    {
        Ok(true) => HeavyCommandAccess::Allowed,
        Ok(false) => HeavyCommandAccess::RateLimited,
        Err(error) => {
            tracing::warn!(?error, command, "could not check command rate limit");
            HeavyCommandAccess::Error
        }
    }
}

fn manage_guild_needed(language: &str) -> Vec<Embed> {
    vec![Embed {
        title: "❌".to_owned(),
        description: format!(
            "{}\n\n{}{}",
            t(language, TextKey::ManageGuildNeeded),
            t(language, TextKey::SupportClickHere).replace("<serverInvite>", SUPPORT_SERVER),
            footer(language),
        ),
        color: RED,
        image: None,
    }]
}

pub(crate) fn footer(language: &str) -> String {
    let links = [
        (t(language, TextKey::Invite), INVITE),
        (t(language, TextKey::Support), SUPPORT_SERVER),
        (t(language, TextKey::Website), SITE),
    ];
    let names = links.map(|(name, _)| name).join(SEPARATOR);
    let links = links.map(|(name, url)| format!("[{name}]({url})"));
    if names.chars().count() >= 39 {
        format!("\n\n{}\n{}", links[..2].join(SEPARATOR), links[2])
    } else {
        format!("\n\n{}", links.join(SEPARATOR))
    }
}

pub fn commands() -> Value {
    json!([
        {
            "name": "set",
            "description": "Modify my settings on this server",
            "contexts": [0],
            "integration_types": [0],
            "default_member_permissions": MANAGE_GUILD.to_string(),
            "options": [
                {
                    "name": "channel",
                    "description": "Pick a channel I'll post new free games on",
                    "type": 1,
                    "options": [{
                        "name": "channel",
                        "description": "A channel of your choice",
                        "type": 7,
                        "channel_types": [5, 0],
                        "required": true,
                    }],
                },
                {
                    "name": "thread",
                    "description": "Pick a thread I'll post new free games on",
                    "type": 1,
                    "options": [{
                        "name": "thread",
                        "description": "A public active thread of your choice",
                        "type": 7,
                        "channel_types": [10, 11],
                        "required": true,
                    }],
                },
                {
                    "name": "role",
                    "description": "Pick a role I'll ping when a new game comes free",
                    "type": 1,
                    "options": [{
                        "name": "role",
                        "description": "A role of your choice",
                        "type": 8,
                        "required": true,
                    }],
                },
                {
                    "name": "language",
                    "description": "Pick a language for my messages on this server",
                    "type": 1,
                    "options": [{
                        "name": "language",
                        "description": "The language",
                        "type": 3,
                        "required": true,
                        "autocomplete": true,
                    }],
                },
                {
                    "name": "currency",
                    "description": "Pick a currency for the games' prices on this server",
                    "type": 1,
                    "options": [{
                        "name": "currency",
                        "description": "The currency",
                        "type": 3,
                        "required": true,
                        "autocomplete": true,
                    }],
                },
            ],
        },
        {
            "name": "remove",
            "description": "Modify my settings on this server",
            "contexts": [0],
            "integration_types": [0],
            "default_member_permissions": MANAGE_GUILD.to_string(),
            "options": [
                {
                    "name": "channel",
                    "description": "Remove the set channel (or thread)",
                    "type": 1,
                },
                {
                    "name": "role",
                    "description": "Remove the set role",
                    "type": 1,
                },
            ],
        },
        {
            "name": "invite",
            "description": "Get my invite link",
            "contexts": [0, 1, 2],
            "integration_types": [0],
        },
        {
            "name": "help",
            "description": "Use this if you need some help",
            "contexts": [0, 1, 2],
            "integration_types": [0],
        },
        {
            "name": "debug",
            "description": "Used for debugging",
            "contexts": [0],
            "integration_types": [0],
        },
        {
            "name": "up",
            "description": "See the upcoming free games",
            "contexts": [0, 1, 2],
            "integration_types": [0],
        },
        {
            "name": "free",
            "description": "See the current free games",
            "contexts": [0, 1, 2],
            "integration_types": [0],
        },
        {
            "name": "settings",
            "description": "See the settings",
            "contexts": [0],
            "integration_types": [0],
            "default_member_permissions": MANAGE_GUILD.to_string(),
        },
        {
            "name": "test",
            "description": "Sends a test message to the set channel and pings the set role",
            "contexts": [0],
            "integration_types": [0],
            "default_member_permissions": MANAGE_GUILD.to_string(),
        },
    ])
}

fn require_signature(cx: &Cx, body: &[u8]) -> Result<()> {
    let headers = headers(cx);
    let signature = headers
        .get("x-signature-ed25519")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(unauthorized)?;
    if signature.len() != 128 {
        return Err(unauthorized().into());
    }
    let timestamp = headers
        .get("x-signature-timestamp")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(unauthorized)?;
    let parsed_timestamp = timestamp.parse::<i64>().map_err(|_| unauthorized())?;
    let now = interactions(cx).discord.clock().utc().timestamp();
    if now.abs_diff(parsed_timestamp) > MAX_SIGNATURE_AGE_SECONDS {
        return Err(unauthorized().into());
    }
    let signature = decode_hex(signature).ok_or_else(unauthorized)?;
    let signature = Signature::from_slice(&signature).map_err(|_| unauthorized())?;

    let mut signed = Vec::with_capacity(timestamp.len() + body.len());
    signed.extend_from_slice(timestamp.as_bytes());
    signed.extend_from_slice(body);

    interactions(cx)
        .public_key
        .verify_strict(&signed, &signature)
        .map_err(|_| unauthorized())?;
    Ok(())
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) || value.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(value.len() / 2);
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let high = hex_value(bytes[index])?;
        let low = hex_value(bytes[index + 1])?;
        out.push(high << 4 | low);
        index += 2;
    }
    Some(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn decode_public_key(value: &str) -> Option<[u8; 32]> {
    let trimmed = value.trim();
    if trimmed.len() != 64 {
        return None;
    }
    let bytes: [u8; 32] = decode_hex(trimmed)?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()?;
    Some(bytes)
}

fn interactions(cx: &Cx) -> &Interactions {
    app_context(cx)
}
