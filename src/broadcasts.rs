use std::sync::Arc;

use chrono::{DateTime, Utc};
use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{
        Body, RouterBuilder,
        error::{SeeOther, bad_request, see_other},
        page, query_params, route,
    },
    view::{component, view},
};

use crate::{
    app, auth,
    broadcast::{BroadcastCandidate, BroadcastStore, StartBroadcast, StartBroadcastResult},
    dashboard::{CompletedBroadcast, DashboardBroadcast, DashboardGame, DashboardReadStore},
    money,
    support::format_time,
};

#[topcoat::router::query_params(error = bad_request)]
struct BroadcastQuery {
    changed: Option<bool>,
    empty: Option<bool>,
    destinations: Option<bool>,
}

struct StartForm {
    candidates: Vec<BroadcastCandidate>,
    game_ids: Vec<String>,
}

pub fn register(builder: RouterBuilder) -> RouterBuilder {
    builder.page(broadcasts_page).route(start_broadcast)
}

#[page("/broadcasts")]
async fn broadcasts_page(cx: &Cx) -> Result {
    app::dashboard_page(cx, "Broadcasts", async {
        let store: &Arc<dyn DashboardReadStore> = app_context(cx);
        let broadcast = store.current_broadcast().await?;
        let query = query_params::<BroadcastQuery>(cx)?;
        let games = match &broadcast {
            Some(broadcast) => store.broadcast_games(&broadcast.id).await?,
            None => store.eligible_broadcast_games().await?,
        };
        let history = store.completed_broadcasts().await?;

        view! { cx =>
            <div class="flex flex-col gap-8">
                <section>
                    <h1 class="text-3xl font-semibold tracking-tight">"Broadcasts"</h1>
                </section>

                if query.changed == Some(true) {
                    <div role="alert" class="rounded-xl border border-amber-200 bg-amber-50 px-4 py-3 text-sm text-amber-900 dark:border-amber-900 dark:bg-amber-950 dark:text-amber-100">
                        "The game list changed. Review it and try again."
                    </div>
                } else if query.empty == Some(true) {
                    <div role="alert" class="rounded-xl border border-amber-200 bg-amber-50 px-4 py-3 text-sm text-amber-900 dark:border-amber-900 dark:bg-amber-950 dark:text-amber-100">
                        "Select at least one game."
                    </div>
                } else if query.destinations == Some(false) {
                    <div role="alert" class="rounded-xl border border-amber-200 bg-amber-50 px-4 py-3 text-sm text-amber-900 dark:border-amber-900 dark:bg-amber-950 dark:text-amber-100">
                        "No Discord destinations are configured."
                    </div>
                }

                if let Some(broadcast) = broadcast.as_ref() {
                    active_broadcast(broadcast: broadcast, games: &games)
                } else if !games.is_empty() {
                    draft(games: &games)
                } else {
                    <section class="rounded-2xl border border-dashed border-gray-300 px-6 py-12 text-center dark:border-gray-700">
                        <h2 class="font-semibold">"No broadcast ready"</h2>
                    </section>
                }

                if !history.is_empty() {
                    broadcast_history(broadcasts: &history)
                }
            </div>
        }
    })
    .await
}

#[component]
async fn draft(games: &[DashboardGame]) -> Result {
    view! {
        <section aria-labelledby="draft-title">
            <div>
                <h2 id="draft-title" class="text-lg font-semibold">"Ready to send"</h2>
                <p class="mt-1 text-sm text-gray-500 dark:text-gray-400">(format!("{} available", games.len()))</p>
            </div>

            <form method="post" action="/broadcasts/start" hx-boost="true" class="mt-4">
                <fieldset class="grid gap-3">
                    <legend class="sr-only">"Games to send"</legend>
                    for game in games {
                        selectable_game(game: game)
                    }
                </fieldset>
                <div class="sticky bottom-16 mt-4 flex justify-end rounded-2xl border border-gray-200 bg-white/90 p-3 shadow-lg backdrop-blur-md dark:border-gray-800 dark:bg-gray-900/90 sm:bottom-4">
                    <button type="submit" class="rounded-lg bg-gray-900 px-4 py-2.5 text-sm font-semibold text-white shadow-sm hover:bg-gray-700 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-gray-900 dark:bg-gray-100 dark:text-gray-950 dark:hover:bg-white">
                        "Start broadcast"
                    </button>
                </div>
            </form>
        </section>
    }
}

#[component]
async fn selectable_game(game: &DashboardGame) -> Result {
    let price = game
        .prices
        .iter()
        .find(|price| price.currency_code == "USD")
        .or_else(|| game.prices.first())
        .map(|price| money::format(&price.currency_code, price.amount_minor));

    view! {
        <label class="grid cursor-pointer grid-cols-[auto_4.5rem_minmax(0,1fr)] items-start gap-3 rounded-2xl border border-gray-200 bg-white p-3 shadow-sm has-checked:border-gray-950 has-focus-visible:outline-2 has-focus-visible:outline-offset-2 has-focus-visible:outline-gray-500 dark:border-gray-800 dark:bg-gray-900 dark:has-checked:border-gray-100">
            <input type="hidden" name="candidate" value=(format!("{}:{}:{}", game.id, game.content_version, game.giveaway_version))>
            <input type="checkbox" name="game_id" value=(game.id.as_str()) checked="" class="mt-1 size-4 accent-gray-950 dark:accent-gray-100">
            <img src=(game.image_url.as_str()) alt="" loading="lazy" class="aspect-[3/4] w-full rounded-lg bg-gray-100 object-cover dark:bg-gray-800">
            <span class="min-w-0">
                <span class="block truncate font-semibold" title=(game.display_name.as_str())>(game.display_name.as_str())</span>
                if game.display_name != game.name {
                    <span class="mt-1 block truncate text-sm text-gray-500 dark:text-gray-400" title=(game.name.as_str())>(game.name.as_str())</span>
                }
                <span class="mt-2 grid gap-3 sm:grid-cols-2">
                    broadcast_date(label: "Starts", value: game.starts_at)
                    broadcast_date(label: "Ends", value: game.ends_at)
                </span>
                if let Some(price) = price {
                    <span class="mt-2 block text-sm font-medium tabular-nums">(price)</span>
                }
            </span>
        </label>
    }
}

#[component]
async fn active_broadcast(broadcast: &DashboardBroadcast, games: &[DashboardGame]) -> Result {
    let title = match broadcast.status.as_str() {
        "queued" => "Broadcast queued",
        "running" => "Broadcast sending",
        _ => "Broadcast",
    };

    view! {
        <section aria-labelledby="active-broadcast-title">
            <div>
                <h2 id="active-broadcast-title" class="text-lg font-semibold">(title)</h2>
                <p class="mt-1 text-sm text-gray-500 dark:text-gray-400">
                    (format!(
                        "{} · {}",
                        count_label(broadcast.game_count, "game", "games"),
                        count_label(broadcast.target_count, "destination", "destinations"),
                    ))
                </p>
                <p class="mt-1 text-xs text-gray-500 dark:text-gray-400">
                    (format!(
                        "{} webhook · {} message",
                        broadcast.webhook_target_count,
                        broadcast.message_target_count,
                    ))
                </p>
            </div>
            <div class="mt-4 grid gap-3">
                for game in games {
                    active_game(game: game)
                }
            </div>
        </section>
    }
}

#[component]
async fn active_game(game: &DashboardGame) -> Result {
    let price = game
        .prices
        .iter()
        .find(|price| price.currency_code == "USD")
        .or_else(|| game.prices.first())
        .map(|price| money::format(&price.currency_code, price.amount_minor));

    view! {
        <article class="flex items-center gap-3 rounded-2xl border border-gray-200 bg-white p-3 dark:border-gray-800 dark:bg-gray-900">
            <img src=(game.image_url.as_str()) alt="" loading="lazy" class="h-16 w-12 rounded-lg bg-gray-100 object-cover dark:bg-gray-800">
            <div class="min-w-0">
                <h3 class="truncate font-semibold" title=(game.display_name.as_str())>(game.display_name.as_str())</h3>
                if game.display_name != game.name {
                    <p class="mt-1 truncate text-sm text-gray-500 dark:text-gray-400" title=(game.name.as_str())>(game.name.as_str())</p>
                }
                <span class="mt-2 flex items-end gap-4">
                    <span>
                        broadcast_date(label: "Ends", value: game.ends_at)
                    </span>
                    if let Some(price) = price {
                        <span class="pb-0.5 text-sm font-medium tabular-nums">(price)</span>
                    }
                </span>
            </div>
        </article>
    }
}

const MAX_FORM_BODY_BYTES: usize = 64 * 1024;

#[route(POST "/broadcasts/start")]
async fn start_broadcast(cx: &Cx, body: Body) -> Result<SeeOther> {
    let Some(user) = auth::admin_for_form(cx).await? else {
        return Ok(see_other("/sign-in"));
    };
    let bytes = crate::http::read_body(body, MAX_FORM_BODY_BYTES).await?;
    let fields = url::form_urlencoded::parse(&bytes)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let form = parse_start_form(fields)?;
    let store: &Arc<dyn BroadcastStore> = app_context(cx);
    let result = crate::broadcast::start_broadcast(
        store.as_ref(),
        StartBroadcast {
            candidates: form.candidates,
            game_ids: form.game_ids,
            approved_by: user.discord_user_id().to_owned(),
        },
    )
    .await?;
    match result {
        StartBroadcastResult::Started | StartBroadcastResult::AlreadyRunning => {
            Ok(see_other("/broadcasts"))
        }
        StartBroadcastResult::NoGamesSelected => Ok(see_other("/broadcasts?empty=true")),
        StartBroadcastResult::NoDestinations => Ok(see_other("/broadcasts?destinations=false")),
        StartBroadcastResult::SelectionChanged => Ok(see_other("/broadcasts?changed=true")),
    }
}

fn parse_start_form(fields: Vec<(String, String)>) -> Result<StartForm> {
    let mut form = StartForm {
        candidates: Vec::new(),
        game_ids: Vec::new(),
    };
    for (name, value) in fields {
        match name.as_str() {
            "game_id" => form.game_ids.push(value),
            "candidate" => {
                let (head, giveaway_version) = value
                    .rsplit_once(':')
                    .ok_or_else(|| bad_request("invalid broadcast candidate"))?;
                let (game_id, content_version) = head
                    .rsplit_once(':')
                    .ok_or_else(|| bad_request("invalid broadcast candidate"))?;
                form.candidates.push(BroadcastCandidate {
                    game_id: game_id.to_owned(),
                    content_version: content_version
                        .parse()
                        .map_err(|_| bad_request("invalid broadcast candidate"))?,
                    giveaway_version: giveaway_version
                        .parse()
                        .map_err(|_| bad_request("invalid broadcast candidate"))?,
                });
            }
            _ => {}
        }
    }
    Ok(form)
}

#[component]
async fn broadcast_date(label: &str, value: DateTime<Utc>) -> Result {
    view! {
        <span>
            <span class="block text-xs font-medium uppercase tracking-wide text-gray-400 dark:text-gray-500">(label)</span>
            <span class="mt-1 block text-sm font-medium">(value.format("%b %-d, %Y").to_string())</span>
            <span class="block text-xs text-gray-500 dark:text-gray-400">(value.format("%H:%M UTC").to_string())</span>
        </span>
    }
}

fn count_label(count: i64, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

#[component]
async fn broadcast_history(broadcasts: &[CompletedBroadcast]) -> Result {
    view! {
        <section aria-labelledby="history-title">
            <h2 id="history-title" class="text-lg font-semibold">"History"</h2>
            <div class="mt-2 overflow-x-auto">
                <table class="w-full text-left text-sm">
                    <thead class="text-xs uppercase tracking-wide text-gray-500 dark:text-gray-400">
                        <tr>
                            <th class="py-2 pr-4 font-medium">"Date"</th>
                            <th class="py-2 pr-4 font-medium">"Games"</th>
                            <th class="py-2 pr-4 text-right font-medium">"Sent"</th>
                            <th class="py-2 text-right font-medium">"Failed"</th>
                        </tr>
                    </thead>
                    <tbody>
                        for broadcast in broadcasts {
                            <tr class="border-t border-gray-200 align-top dark:border-gray-800">
                                <td class="py-2 pr-4 whitespace-nowrap">
                                    (format_time(broadcast.completed_at))
                                </td>
                                <td class="py-2 pr-4">(broadcast.games.as_deref().unwrap_or(""))</td>
                                <td class="py-2 pr-4 text-right tabular-nums">(broadcast.sent_count.to_string())</td>
                                <td class="py-2 text-right tabular-nums">(broadcast.failed_count.to_string())</td>
                            </tr>
                        }
                    </tbody>
                </table>
            </div>
        </section>
    }
}
