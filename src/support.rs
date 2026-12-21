use std::sync::Arc;

use chrono::{DateTime, Utc};
use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{RouterBuilder, page, query_params},
    view::{component, view},
};

use crate::{
    app,
    dashboard::{
        DashboardReadStore, SUPPORT_COMMANDS_PER_PAGE, SupportCommandFilter, SupportCommandPage,
        SupportGuild, SupportUser,
    },
    discord::EVERYONE,
};

#[topcoat::router::query_params(error = bad_request)]
struct SupportQuery {
    q: Option<String>,
    commands: Option<String>,
    page: Option<u32>,
}

pub fn register(builder: RouterBuilder) -> RouterBuilder {
    builder.page(support_page)
}

#[page("/support")]
async fn support_page(cx: &Cx) -> Result {
    app::dashboard_page(cx, "Support", async {
        let query = query_params::<SupportQuery>(cx)?;
        let search = query.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
        let command_filter = match query.commands.as_deref() {
            Some("config") => SupportCommandFilter::ConfigOnly,
            _ => SupportCommandFilter::All,
        };
        let page = query.page.unwrap_or(1).max(1);
        let store: &Arc<dyn DashboardReadStore> = app_context(cx);
        let guild = match search {
            Some(discord_id) => store.support_guild(discord_id, command_filter, page).await?,
            None => None,
        };
        let user = match (search, &guild) {
            (Some(user_id), None) => store.support_user(user_id, command_filter, page).await?,
            _ => None,
        };

        view! { cx =>
            <div class="flex flex-col gap-8">
                <section>
                    <h1 class="text-3xl font-semibold tracking-tight">"Support"</h1>
                </section>

                <form method="get" action="/support" hx-boost="true" class="flex gap-2">
                    <input
                        type="search"
                        name="q"
                        value=(search.unwrap_or(""))
                        placeholder="Server or user ID"
                        aria-label="Server or user ID"
                        class="min-w-0 flex-1 rounded-lg border border-gray-300 bg-white px-3 py-2 text-sm dark:border-gray-700 dark:bg-gray-900"
                    >
                    <button type="submit" class="rounded-lg bg-gray-900 px-4 py-2 text-sm font-semibold text-white hover:bg-gray-700 dark:bg-gray-100 dark:text-gray-950 dark:hover:bg-white">
                        "Search"
                    </button>
                </form>

                if let Some(guild) = guild.as_ref() {
                    guild_details(guild: guild, filter: command_filter)
                } else if let (Some(user_id), Some(user)) = (search, user.as_ref()) {
                    user_details(user_id: user_id, user: user, filter: command_filter)
                } else if search.is_some() {
                    <p class="text-sm text-gray-500 dark:text-gray-400">"Nothing found"</p>
                }
            </div>
        }
    })
    .await
}

#[component]
async fn guild_details(guild: &SupportGuild, filter: SupportCommandFilter) -> Result {
    view! {
        <section aria-labelledby="guild-title" class="flex flex-col gap-8">
            <div>
                <h2 id="guild-title" class="font-mono text-lg font-semibold">(guild.discord_id.as_str())</h2>
                if let Some(settings) = guild.settings.as_ref() {
                    let role = match settings.role_id.as_deref() {
                        Some(EVERYONE) => Some("@everyone"),
                        role => role,
                    };
                    let channel_updated_at = settings.channel_updated_at.map(format_time);
                    let created_at = format_time(settings.created_at);
                    <dl class="mt-3 grid grid-cols-2 gap-3 text-sm sm:grid-cols-4">
                        setting(label: "Channel", value: settings.channel_id.as_deref())
                        setting(label: "Thread", value: settings.thread_id.as_deref())
                        setting(label: "Role", value: role)
                        setting(label: "Webhook", value: settings.webhook_id.as_deref())
                        setting(label: "Language", value: Some(settings.language_code.as_str()))
                        setting(label: "Currency", value: Some(settings.currency_code.as_str()))
                        setting(label: "Channel set", value: channel_updated_at.as_deref())
                        setting(label: "Added", value: Some(created_at.as_str()))
                    </dl>
                } else {
                    <p class="mt-2 text-sm text-gray-500 dark:text-gray-400">"Not configured"</p>
                }
            </div>

            if guild.settings.is_some() || !guild.deliveries.is_empty() {
                <div>
                    <h3 class="font-semibold">"Broadcasts"</h3>
                    if guild.deliveries.is_empty() {
                        <p class="mt-2 text-sm text-gray-500 dark:text-gray-400">"None"</p>
                    } else {
                        <div class="mt-2 overflow-x-auto">
                            <table class="w-full text-left text-sm">
                                <thead class="text-xs uppercase tracking-wide text-gray-500 dark:text-gray-400">
                                    <tr>
                                        <th class="py-2 pr-4 font-medium">"Date"</th>
                                        <th class="py-2 pr-4 font-medium">"Games"</th>
                                        <th class="py-2 pr-4 font-medium">"Type"</th>
                                        <th class="py-2 font-medium">"Result"</th>
                                    </tr>
                                </thead>
                                <tbody>
                                    for delivery in &guild.deliveries {
                                        <tr class="border-t border-gray-200 align-top dark:border-gray-800">
                                            <td class="py-2 pr-4 whitespace-nowrap">(format_time(delivery.created_at))</td>
                                            <td class="py-2 pr-4">(delivery.games.as_deref().unwrap_or(""))</td>
                                            <td class="py-2 pr-4">(delivery.delivery_type.as_str())</td>
                                            <td class="py-2">
                                                if delivery.is_success {
                                                    "Sent"
                                                } else {
                                                    (format!("Failed {} {}", delivery.status_code, delivery.result))
                                                }
                                            </td>
                                        </tr>
                                    }
                                </tbody>
                            </table>
                        </div>
                    }
                </div>
            }

            command_log_section(
                query: &guild.discord_id,
                commands: &guild.commands,
                filter: filter,
                show_server: false,
            )
        </section>
    }
}

#[component]
async fn user_details(user_id: &str, user: &SupportUser, filter: SupportCommandFilter) -> Result {
    view! {
        <section aria-labelledby="user-title" class="flex flex-col gap-8">
            <div>
                <h2 id="user-title" class="font-mono text-lg font-semibold">(user_id)</h2>
            </div>

            if !user.guild_ids.is_empty() {
                <section aria-labelledby="servers-title">
                    <h3 id="servers-title" class="font-semibold">"Servers"</h3>
                    <ul class="mt-3 grid gap-2">
                        for discord_id in &user.guild_ids {
                            <li>
                                <a href=(support_href(discord_id, filter, 1)) hx-boost="true" class="font-mono text-sm underline">
                                    (discord_id.as_str())
                                </a>
                            </li>
                        }
                    </ul>
                </section>
            }

            command_log_section(
                query: user_id,
                commands: &user.commands,
                filter: filter,
                show_server: true,
            )
        </section>
    }
}

#[component]
async fn command_log_section(
    query: &str,
    commands: &SupportCommandPage,
    filter: SupportCommandFilter,
    show_server: bool,
) -> Result {
    let page = commands.page;
    let page_count = command_page_count(commands.total);

    view! {
        <div>
            <div class="flex flex-wrap items-center justify-between gap-3">
                <div class="flex items-baseline gap-3">
                    <h3 class="font-semibold">"Commands"</h3>
                    <span class="text-sm text-gray-500 dark:text-gray-400">
                        (format!("{} total", commands.total))
                    </span>
                </div>
                <div class="flex items-center gap-2 text-sm">
                    <a
                        href=(support_href(query, SupportCommandFilter::All, 1))
                        hx-boost="true"
                        class=(if filter == SupportCommandFilter::All {
                            "font-semibold text-gray-950 underline dark:text-white"
                        } else {
                            "text-gray-500 hover:text-gray-950 dark:text-gray-400 dark:hover:text-white"
                        })
                    >
                        "All"
                    </a>
                    <span class="text-gray-300 dark:text-gray-700">"·"</span>
                    <a
                        href=(support_href(query, SupportCommandFilter::ConfigOnly, 1))
                        hx-boost="true"
                        class=(if filter == SupportCommandFilter::ConfigOnly {
                            "font-semibold text-gray-950 underline dark:text-white"
                        } else {
                            "text-gray-500 hover:text-gray-950 dark:text-gray-400 dark:hover:text-white"
                        })
                    >
                        "Config only"
                    </a>
                </div>
            </div>
            if commands.commands.is_empty() {
                <p class="mt-2 text-sm text-gray-500 dark:text-gray-400">"None"</p>
            } else {
                <div class="mt-2 overflow-x-auto">
                    <table class="w-full text-left text-sm">
                        <thead class="text-xs uppercase tracking-wide text-gray-500 dark:text-gray-400">
                            <tr>
                                <th class="py-2 pr-4 font-medium">"Date"</th>
                                <th class="py-2 pr-4 font-medium">"Command"</th>
                                <th class="py-2 font-medium">(if show_server { "Server" } else { "User" })</th>
                            </tr>
                        </thead>
                        <tbody>
                            for command in &commands.commands {
                                <tr class="border-t border-gray-200 dark:border-gray-800">
                                    <td class="py-2 pr-4 whitespace-nowrap">(format_time(command.created_at))</td>
                                    <td class="py-2 pr-4">(format!("/{}", command.command))</td>
                                    <td class="py-2">
                                        if show_server {
                                            if let Some(guild_id) = command.guild_discord_id.as_deref() {
                                                <a href=(support_href(guild_id, filter, 1)) hx-boost="true" class="font-mono underline">
                                                    (guild_id)
                                                </a>
                                            } else {
                                                <span class="text-gray-500 dark:text-gray-400">"DM"</span>
                                            }
                                        } else {
                                            <a href=(support_href(&command.sender_id, filter, 1)) hx-boost="true" class="font-mono underline">
                                                (command.sender_id.as_str())
                                            </a>
                                        }
                                    </td>
                                </tr>
                            }
                        </tbody>
                    </table>
                </div>
            }
            if page_count > 1 {
                <nav aria-label="Command pages" class="mt-4 flex items-center justify-between gap-4 text-sm">
                    if page > 1 {
                        <a href=(support_href(query, filter, page - 1)) hx-boost="true" class="text-gray-500 underline decoration-gray-300 underline-offset-4 hover:text-gray-950 dark:text-gray-400 dark:decoration-gray-700 dark:hover:text-white">
                            "← Previous"
                        </a>
                    } else {
                        <span></span>
                    }
                    <span class="text-gray-500 dark:text-gray-400">(format!("Page {page} of {page_count}"))</span>
                    if page < page_count {
                        <a href=(support_href(query, filter, page + 1)) hx-boost="true" class="text-gray-500 underline decoration-gray-300 underline-offset-4 hover:text-gray-950 dark:text-gray-400 dark:decoration-gray-700 dark:hover:text-white">
                            "Next →"
                        </a>
                    } else {
                        <span></span>
                    }
                </nav>
            }
        </div>
    }
}

#[component]
async fn setting(label: &str, value: Option<&str>) -> Result {
    view! {
        <div>
            <dt class="text-xs font-medium uppercase tracking-wide text-gray-400 dark:text-gray-500">(label)</dt>
            <dd class="mt-1 break-all">(value.unwrap_or("Not set"))</dd>
        </div>
    }
}

fn command_page_count(total: i64) -> u32 {
    if total <= 0 {
        return 1;
    }
    let per_page = i64::from(SUPPORT_COMMANDS_PER_PAGE);
    u32::try_from((total + per_page - 1) / per_page).unwrap_or(u32::MAX)
}

fn support_href(query: &str, filter: SupportCommandFilter, page: u32) -> String {
    let mut params = url::form_urlencoded::Serializer::new(String::new());
    params.append_pair("q", query);
    if filter == SupportCommandFilter::ConfigOnly {
        params.append_pair("commands", "config");
    }
    if page > 1 {
        params.append_pair("page", &page.to_string());
    }
    format!("/support?{}", params.finish())
}

pub(crate) fn format_time(value: DateTime<Utc>) -> String {
    value.format("%b %-d, %Y %H:%M UTC").to_string()
}
