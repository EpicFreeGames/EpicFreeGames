use std::{sync::Arc, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::StatusCode;
use serde::{Deserialize, de::DeserializeOwned};
use thiserror::Error;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};
use tokio_util::task::TaskTracker;

use super::{
    EPHEMERAL, GRAY, GREEN, GuildSettings, GuildUpdate, GuildUpdateResult, InteractionResponse,
    InteractionStore, InteractionStoreError, PreviousWebhook, RED, ResponseData, SUPPORT_SERVER,
    TextKey, footer, generic_error, locale, settings, t,
};
use crate::{
    config::Environment,
    discord::{
        AllowedMentions, DiscordBotClient, DiscordResponse, Embed, Message, RequestError,
        broadcast, role_mention,
    },
};

const ADMINISTRATOR: u64 = 1 << 3;
const VIEW_CHANNEL: u64 = 1 << 10;
const MANAGE_WEBHOOKS: u64 = 1 << 29;
const GUILD_TEXT: u8 = 0;
const GUILD_ANNOUNCEMENT: u8 = 5;
const ANNOUNCEMENT_THREAD: u8 = 10;
const PUBLIC_THREAD: u8 = 11;
const GUILD_FORUM: u8 = 15;
const UNKNOWN_CHANNEL: i64 = 10003;
const UNKNOWN_WEBHOOK: i64 = 10015;
const MAX_WEBHOOKS_ERROR: i64 = 30007;
const MISSING_ACCESS: i64 = 50001;
const INVALID_WEBHOOK_TOKEN: i64 = 50027;
const THREAD_ARCHIVED: i64 = 50083;
const MAX_WEBHOOKS: usize = 15;
const PROD_WEBHOOK_NAME: &str = "EpicFreeGames Notifications";
const NOTPROD_WEBHOOK_NAME: &str = "notprod EpicFreeGames Notifications";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub(super) struct FollowUp {
    store: Arc<dyn InteractionStore>,
    discord: DiscordBotClient,
    application_id: String,
    token: String,
}

#[derive(Debug, Error)]
enum FollowUpError {
    #[error(transparent)]
    Request(#[from] RequestError),
    #[error(transparent)]
    Store(#[from] InteractionStoreError),
    #[error("Discord answered {status}: {error:?}")]
    Rejected {
        status: StatusCode,
        error_code: Option<i64>,
        error: Option<String>,
    },
    #[error("could not read Discord's answer")]
    Body(#[from] serde_json::Error),
    #[error("{0}")]
    Unexpected(&'static str),
}

enum Outcome {
    Saved {
        guild: GuildSettings,
        replaced_webhook: Option<PreviousWebhook>,
    },
    Refused(Embed),
}

#[derive(Deserialize)]
struct Channel {
    #[serde(rename = "type")]
    kind: u8,
    guild_id: Option<String>,
    parent_id: Option<String>,
    thread_metadata: Option<ThreadMetadata>,
    #[serde(default)]
    permission_overwrites: Vec<Overwrite>,
}

#[derive(Deserialize)]
struct ThreadMetadata {
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    locked: bool,
}

#[derive(Deserialize)]
struct Overwrite {
    id: String,
    allow: String,
    deny: String,
}

#[derive(Deserialize)]
struct Guild {
    owner_id: Option<String>,
    roles: Vec<Role>,
}

#[derive(Deserialize)]
struct Role {
    id: String,
    permissions: String,
}

#[derive(Deserialize)]
struct Member {
    roles: Vec<String>,
}

#[derive(Deserialize)]
struct Webhook {
    id: String,
    token: Option<String>,
    user: Option<WebhookUser>,
}

#[derive(Deserialize)]
struct WebhookUser {
    id: String,
}

impl FollowUp {
    pub(super) fn new(
        store: Arc<dyn InteractionStore>,
        discord: DiscordBotClient,
        application_id: String,
        token: String,
    ) -> Self {
        Self {
            store,
            discord,
            application_id,
            token,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn set_destination(
        self,
        tasks: &TaskTracker,
        task_permit: OwnedSemaphorePermit,
        env: Environment,
        guild_id: String,
        guild: Option<GuildSettings>,
        picked_id: String,
        is_thread: bool,
    ) -> InteractionResponse {
        let fallback = self.clone();
        tasks.spawn(async move {
            let _task_permit = task_permit;
            let result = tokio::spawn(async move {
                let (language, currency) = locale(guild.as_ref());
                let (language, currency) = (language.to_owned(), currency.to_owned());
                let deadline = self.discord.clock().now() + COMMAND_TIMEOUT;
                let outcome = self
                    .save_destination(
                        env,
                        &guild_id,
                        guild.as_ref(),
                        &picked_id,
                        is_thread,
                        deadline,
                    )
                    .await;
                let (guild, replaced_webhook) = match outcome {
                    Ok(Outcome::Saved {
                        guild,
                        replaced_webhook,
                    }) => (guild, replaced_webhook),
                    Ok(Outcome::Refused(embed)) => return self.reply(vec![embed], None).await,
                    Err(error) => {
                        tracing::warn!(?error, "could not set the notification channel");
                        return self.reply(vec![generic_error()], None).await;
                    }
                };
                self.reply(
                    vec![
                        destination_set(&language, &picked_id),
                        settings(Some(&guild), &language, &currency),
                    ],
                    None,
                )
                .await;
                if let Some(previous) = replaced_webhook {
                    delete_webhook(&self.discord, &previous.webhook_id, &previous.webhook_token)
                        .await;
                }
                if let Err(error) = self.post_free_games(&guild).await {
                    tracing::warn!(?error, "could not post the free games to the new channel");
                }
            })
            .await;
            if let Err(error) = result {
                tracing::error!(?error, "set destination interaction task panicked");
                fallback.reply(vec![generic_error()], None).await;
            }
        });
        deferred()
    }

    pub(super) fn test(
        self,
        tasks: &TaskTracker,
        task_permit: OwnedSemaphorePermit,
        guild_id: String,
        guild: GuildSettings,
    ) -> InteractionResponse {
        let fallback = self.clone();
        tasks.spawn(async move {
            let _task_permit = task_permit;
            let result = tokio::spawn(async move {
                let language = guild.language_code.clone();
                let message = Message {
                    content: guild.role_id.as_deref().map(role_mention),
                    allowed_mentions: AllowedMentions::role(guild.role_id.as_deref()),
                    embeds: vec![Embed {
                        title: "Testing".to_owned(),
                        description: "Testing testing...".to_owned(),
                        color: GRAY,
                        image: None,
                    }],
                    flags: None,
                };
                let deadline = self.discord.clock().now() + COMMAND_TIMEOUT;
                match self.execute_webhook(&guild, &message, deadline).await {
                    Ok(()) => self.reply(Vec::new(), Some("✅")).await,
                    Err(FollowUpError::Rejected {
                        error_code: Some(UNKNOWN_CHANNEL | UNKNOWN_WEBHOOK | INVALID_WEBHOOK_TOKEN),
                        ..
                    }) => {
                        if let (Some(webhook_id), Some(webhook_token)) =
                            (guild.webhook_id.as_deref(), guild.webhook_token.as_deref())
                            && let Err(error) = self
                                .store
                                .clear_dead_webhook(&guild_id, webhook_id, webhook_token)
                                .await
                        {
                            tracing::warn!(?error, "could not clear the dead webhook");
                        }
                        self.reply(vec![webhook_missing(&language)], None).await;
                    }
                    Err(FollowUpError::Rejected {
                        error_code: Some(THREAD_ARCHIVED),
                        ..
                    }) => {
                        let embed = match guild.thread_id.as_deref() {
                            Some(thread_id) => thread_unavailable(&language, thread_id),
                            None => generic_error(),
                        };
                        self.reply(vec![embed], None).await;
                    }
                    Err(error) => {
                        tracing::warn!(?error, "could not send the test message");
                        self.reply(vec![generic_error()], None).await;
                    }
                }
            })
            .await;
            if let Err(error) = result {
                tracing::error!(?error, "test interaction task panicked");
                fallback.reply(vec![generic_error()], None).await;
            }
        });
        deferred()
    }

    pub(super) fn send_followups(
        self,
        tasks: &TaskTracker,
        task_permit: OwnedSemaphorePermit,
        messages: Vec<Message>,
    ) {
        tasks.spawn(async move {
            let _task_permit = task_permit;
            for message in messages {
                if !self.send_reply_with_retries(&message, true).await {
                    break;
                }
            }
        });
    }

    async fn save_destination(
        &self,
        env: Environment,
        guild_id: &str,
        previous: Option<&GuildSettings>,
        picked_id: &str,
        is_thread: bool,
        deadline: Instant,
    ) -> Result<Outcome, FollowUpError> {
        let (language, _) = locale(previous);
        let needed = [
            (VIEW_CHANNEL, "View channel   "),
            (MANAGE_WEBHOOKS, "Manage webhooks"),
        ];

        let channel_id = if is_thread {
            let thread: Channel = match decode(self.discord.get_channel(picked_id, deadline).await?)
            {
                Ok(thread) => thread,
                Err(FollowUpError::Rejected {
                    error_code: Some(MISSING_ACCESS),
                    ..
                }) => {
                    return Ok(Outcome::Refused(missing_permissions(
                        language,
                        picked_id,
                        &needed[..1],
                        0,
                    )));
                }
                Err(error) => return Err(error),
            };
            if thread.guild_id.as_deref() != Some(guild_id) {
                return Err(FollowUpError::Unexpected(
                    "the picked thread belongs to another guild",
                ));
            }
            if ![ANNOUNCEMENT_THREAD, PUBLIC_THREAD].contains(&thread.kind) {
                return Err(FollowUpError::Unexpected("the picked thread is not public"));
            }
            if thread
                .thread_metadata
                .as_ref()
                .is_some_and(|metadata| metadata.archived || metadata.locked)
            {
                return Ok(Outcome::Refused(thread_unavailable(language, picked_id)));
            }
            thread
                .parent_id
                .ok_or(FollowUpError::Unexpected("the thread has no parent"))?
        } else {
            picked_id.to_owned()
        };

        let permissions = self
            .permissions(guild_id, &channel_id, is_thread, deadline)
            .await?;
        if needed
            .iter()
            .any(|(permission, _)| permissions & permission != *permission)
        {
            return Ok(Outcome::Refused(missing_permissions(
                language,
                &channel_id,
                &needed,
                permissions,
            )));
        }

        let webhooks: Vec<Webhook> = decode(
            self.discord
                .list_channel_webhooks(&channel_id, deadline)
                .await?,
        )?;
        let webhook_count = webhooks.len();
        let own_webhook = webhooks
            .into_iter()
            .filter(|webhook| {
                webhook
                    .user
                    .as_ref()
                    .is_some_and(|user| user.id == self.application_id)
            })
            .find_map(|webhook| Some((webhook.id, webhook.token?)));
        let (webhook_id, webhook_token, is_new_webhook) = match own_webhook {
            Some((id, token)) => (id, token, false),
            None if webhook_count >= MAX_WEBHOOKS => {
                return Ok(Outcome::Refused(too_many_webhooks(language)));
            }
            None => {
                let (webhook_name, webhook_avatar) = match env {
                    Environment::Prod => (
                        PROD_WEBHOOK_NAME,
                        include_bytes!("webhook-avatar.png").as_slice(),
                    ),
                    Environment::NotProd => (
                        NOTPROD_WEBHOOK_NAME,
                        include_bytes!("webhook-avatar-notprod.png").as_slice(),
                    ),
                };
                let avatar = format!("data:image/png;base64,{}", STANDARD.encode(webhook_avatar));
                let webhook: Webhook = match decode(
                    self.discord
                        .create_webhook(&channel_id, webhook_name, &avatar, deadline)
                        .await?,
                ) {
                    Ok(webhook) => webhook,
                    Err(FollowUpError::Rejected {
                        error_code: Some(MAX_WEBHOOKS_ERROR),
                        ..
                    }) => {
                        return Ok(Outcome::Refused(too_many_webhooks(language)));
                    }
                    Err(error) => return Err(error),
                };
                let token = webhook
                    .token
                    .ok_or(FollowUpError::Unexpected("the new webhook has no token"))?;
                (webhook.id, token, true)
            }
        };

        let thread_id = is_thread.then_some(picked_id);
        let updated = self
            .store
            .update_guild(
                guild_id,
                GuildUpdate::Destination {
                    channel_id: &channel_id,
                    thread_id,
                    webhook_id: &webhook_id,
                    webhook_token: &webhook_token,
                },
            )
            .await;
        let GuildUpdateResult {
            guild,
            replaced_webhook,
        } = match updated {
            Ok(result) => result,
            Err(error) => {
                if is_new_webhook {
                    delete_webhook(&self.discord, &webhook_id, &webhook_token).await;
                }
                return Err(error.into());
            }
        };
        let Some(guild) = guild else {
            if is_new_webhook {
                delete_webhook(&self.discord, &webhook_id, &webhook_token).await;
            }
            return Err(FollowUpError::Unexpected("the guild was not saved"));
        };
        Ok(Outcome::Saved {
            guild,
            replaced_webhook,
        })
    }

    async fn permissions(
        &self,
        guild_id: &str,
        channel_id: &str,
        is_thread: bool,
        deadline: Instant,
    ) -> Result<u64, FollowUpError> {
        let (channel, guild, member) = tokio::join!(
            self.discord.get_channel(channel_id, deadline),
            self.discord.get_guild(guild_id, deadline),
            self.discord
                .get_guild_member(guild_id, &self.application_id, deadline),
        );
        let channel: Channel = match decode(channel?) {
            Err(FollowUpError::Rejected {
                error_code: Some(MISSING_ACCESS),
                ..
            }) => return Ok(0),
            channel => channel?,
        };
        let guild: Guild = decode(guild?)?;
        let member: Member = decode(member?)?;
        if channel.guild_id.as_deref() != Some(guild_id) {
            return Err(FollowUpError::Unexpected(
                "the channel belongs to another guild",
            ));
        }
        let is_supported = if is_thread {
            [GUILD_TEXT, GUILD_ANNOUNCEMENT, GUILD_FORUM].contains(&channel.kind)
        } else {
            [GUILD_TEXT, GUILD_ANNOUNCEMENT].contains(&channel.kind)
        };
        if !is_supported {
            return Err(FollowUpError::Unexpected(
                "the channel cannot hold webhooks",
            ));
        }
        if guild.owner_id.as_deref() == Some(self.application_id.as_str()) {
            return Ok(u64::MAX);
        }
        let role_permissions = |id: &str| {
            guild
                .roles
                .iter()
                .find(|role| role.id == id)
                .map(|role| bits(&role.permissions))
        };
        let mut permissions = role_permissions(guild_id)
            .ok_or(FollowUpError::Unexpected("the guild has no @everyone role"))?;
        for role_id in &member.roles {
            permissions |= role_permissions(role_id).unwrap_or(0);
        }
        if permissions & ADMINISTRATOR == ADMINISTRATOR {
            return Ok(u64::MAX);
        }

        let overwrite = |id: &str| {
            channel
                .permission_overwrites
                .iter()
                .find(|overwrite| overwrite.id == id)
                .map(|overwrite| (bits(&overwrite.allow), bits(&overwrite.deny)))
        };
        if let Some((allow, deny)) = overwrite(guild_id) {
            permissions = permissions & !deny | allow;
        }
        let (roles_allow, roles_deny) = member
            .roles
            .iter()
            .filter_map(|role_id| overwrite(role_id))
            .fold((0, 0), |(allow, deny), (role_allow, role_deny)| {
                (allow | role_allow, deny | role_deny)
            });
        permissions = permissions & !roles_deny | roles_allow;
        if let Some((allow, deny)) = overwrite(&self.application_id) {
            permissions = permissions & !deny | allow;
        }
        Ok(permissions)
    }

    async fn post_free_games(&self, guild: &GuildSettings) -> Result<(), FollowUpError> {
        let games = self.store.free_games().await?;
        let (language, currency) = locale(Some(guild));
        let messages =
            broadcast::messages(&games, None, language, currency, self.discord.clock().utc());
        let deadline = self.discord.clock().now() + COMMAND_TIMEOUT;
        for message in &messages {
            self.execute_webhook(guild, message, deadline).await?;
        }
        Ok(())
    }

    async fn execute_webhook(
        &self,
        guild: &GuildSettings,
        message: &Message,
        deadline: Instant,
    ) -> Result<(), FollowUpError> {
        let (Some(webhook_id), Some(webhook_token)) = (&guild.webhook_id, &guild.webhook_token)
        else {
            return Err(FollowUpError::Unexpected("the guild has no webhook"));
        };
        let response = self
            .discord
            .webhooks()
            .execute_webhook(
                webhook_id,
                webhook_token,
                guild.thread_id.as_deref(),
                message,
                deadline,
            )
            .await?;
        accepted(response.status, response.error_code, response.error)?;
        Ok(())
    }

    async fn reply(&self, embeds: Vec<Embed>, content: Option<&str>) {
        let message = Message {
            content: content.map(str::to_owned),
            allowed_mentions: AllowedMentions::default(),
            embeds,
            flags: Some(EPHEMERAL),
        };
        let _ = self.send_reply_with_retries(&message, false).await;
    }

    async fn send_reply_with_retries(&self, message: &Message, is_followup: bool) -> bool {
        let delays = [Duration::from_secs(1), Duration::from_secs(2)];
        let deadline = self.discord.clock().now() + REPLY_TIMEOUT;
        let mut attempt = 0;
        loop {
            let response = if is_followup {
                self.discord
                    .webhooks()
                    .create_interaction_followup(
                        &self.application_id,
                        &self.token,
                        message,
                        deadline,
                    )
                    .await
            } else {
                self.discord
                    .webhooks()
                    .edit_interaction_reply(&self.application_id, &self.token, message, deadline)
                    .await
            };
            match response {
                Ok(response) if response.status.is_success() => return true,
                Ok(response) if response.status.is_server_error() && attempt < delays.len() => {
                    tracing::warn!(
                        status = %response.status,
                        error = ?response.error,
                        attempt = attempt + 1,
                        "Discord returned a server error for the interaction reply, retrying"
                    );
                }
                Ok(response) => {
                    tracing::warn!(
                        status = %response.status,
                        error = ?response.error,
                        "Discord refused the interaction reply"
                    );
                    return false;
                }
                Err(error @ RequestError::Network(_)) if attempt < delays.len() => {
                    tracing::warn!(
                        ?error,
                        attempt = attempt + 1,
                        "network error sending interaction reply, retrying"
                    );
                }
                Err(error) => {
                    tracing::warn!(?error, "could not send the interaction reply");
                    return false;
                }
            }
            self.discord.clock().sleep(delays[attempt]).await;
            attempt += 1;
        }
    }
}

fn decode<T: DeserializeOwned>(response: DiscordResponse) -> Result<T, FollowUpError> {
    accepted(response.status, response.error_code, response.error)?;
    Ok(serde_json::from_slice(&response.body)?)
}

fn accepted(
    status: StatusCode,
    error_code: Option<i64>,
    error: Option<String>,
) -> Result<(), FollowUpError> {
    if status.is_success() {
        Ok(())
    } else {
        Err(FollowUpError::Rejected {
            status,
            error_code,
            error,
        })
    }
}

pub(super) fn remove_webhook(
    tasks: &TaskTracker,
    task_permits: Arc<Semaphore>,
    discord: DiscordBotClient,
    webhook_id: String,
    webhook_token: String,
) {
    let Ok(permit) = task_permits.try_acquire_owned() else {
        tracing::warn!("skipping old webhook deletion while interaction tasks are busy");
        return;
    };
    tasks.spawn(async move {
        let _permit = permit;
        delete_webhook(&discord, &webhook_id, &webhook_token).await;
    });
}

async fn delete_webhook(discord: &DiscordBotClient, webhook_id: &str, webhook_token: &str) {
    let deadline = discord.clock().now() + REPLY_TIMEOUT;
    let deleted = discord
        .webhooks()
        .delete_webhook(webhook_id, webhook_token, deadline)
        .await;
    match deleted {
        Ok(response)
            if response.status.is_success() || response.status == StatusCode::NOT_FOUND => {}
        Ok(response) => tracing::warn!(
            status = %response.status,
            error = ?response.error,
            "Discord refused to delete the old webhook"
        ),
        Err(error) => tracing::warn!(?error, "could not delete the old webhook"),
    }
}

fn bits(permissions: &str) -> u64 {
    permissions.parse().unwrap_or(0)
}

fn deferred() -> InteractionResponse {
    InteractionResponse {
        kind: 5,
        data: Some(ResponseData::Message(Message {
            content: None,
            allowed_mentions: AllowedMentions::default(),
            embeds: Vec::new(),
            flags: Some(EPHEMERAL),
        })),
    }
}

fn destination_set(language: &str, channel_id: &str) -> Embed {
    Embed {
        title: "✅".to_owned(),
        description: format!(
            "{}\n\n**{}**",
            t(language, TextKey::ChannelThreadSetSuccessDesc)
                .replace("<channel>", &format!("<#{channel_id}>")),
            t(language, TextKey::UpdatedSettings),
        ),
        color: GREEN,
        image: None,
    }
}

fn missing_permissions(
    language: &str,
    channel_id: &str,
    needed: &[(u64, &str)],
    has: u64,
) -> Embed {
    let lines = needed
        .iter()
        .map(|(permission, name)| {
            if has & permission == *permission {
                format!("{name} ✔️")
            } else {
                format!("{name} ❌ {}", t(language, TextKey::Missing))
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    Embed {
        title: "❌".to_owned(),
        description: format!(
            "{}\n```{lines}```\n{}",
            t(language, TextKey::BotMissingPerms).replace("<channel>", &format!("<#{channel_id}>")),
            t(language, TextKey::SupportClickHere).replace("<serverInvite>", SUPPORT_SERVER),
        ),
        color: RED,
        image: None,
    }
}

fn too_many_webhooks(language: &str) -> Embed {
    Embed {
        title: t(language, TextKey::TooManyWebhooks).to_owned(),
        description: format!(
            "{}\n\n{}{}",
            t(language, TextKey::TenWebhooksOnly),
            t(language, TextKey::SupportClickHere).replace("<serverInvite>", SUPPORT_SERVER),
            footer(language),
        ),
        color: RED,
        image: None,
    }
}

fn thread_unavailable(language: &str, thread_id: &str) -> Embed {
    Embed {
        title: "❌".to_owned(),
        description: format!(
            "Cannot post to <#{thread_id}> because it is archived or locked. Please unarchive and unlock the thread, then try again.{}",
            footer(language),
        ),
        color: RED,
        image: None,
    }
}

fn webhook_missing(language: &str) -> Embed {
    Embed {
        title: "❌".to_owned(),
        description: format!(
            "The notification webhook is missing or invalid. Please run `/set channel` or `/set thread` again.{}",
            footer(language),
        ),
        color: RED,
        image: None,
    }
}
