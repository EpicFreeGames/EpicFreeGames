use chrono::{DateTime, Utc};
use std::sync::Arc;
use topcoat::{
    Result,
    asset::{Asset, asset},
    context::{Cx, app_context},
    router::{
        Body, RouterBuilder,
        error::{SeeOther, bad_request, see_other},
        page, path_param_segment, query_params, route,
    },
    view::{class, component, view},
};

use crate::{
    app, auth,
    dashboard::{
        DashboardGame, DashboardGameImport, DashboardGamePage, DashboardReadStore, GAMES_PER_PAGE,
    },
    game_review::{GameReview, GameReviewStore, review_game},
    money,
    push::Push,
};

const EPIC_GAMES_LOGO: Asset = asset!("assets/epic-games-logo.webp");
const MAX_DISPLAY_NAME_CHARACTERS: usize = 256;
const MAX_FORM_BODY_BYTES: usize = 64 * 1024;

#[topcoat::router::query_params(error = bad_request)]
struct GamesQuery {
    #[serde(rename = "import")]
    import_id: Option<String>,
    page: Option<u32>,
    error: Option<String>,
}

#[topcoat::router::query_params(error = bad_request)]
struct ReviewQuery {
    #[serde(rename = "import")]
    import_id: Option<String>,
    page: Option<u32>,
}

pub fn register(builder: RouterBuilder) -> RouterBuilder {
    builder
        .page(games_page)
        .route(approve_game)
        .route(reject_game)
        .route(undo_review)
        .route(rename_game)
        .route(approve_import)
}

#[page("/")]
async fn games_page(cx: &Cx) -> Result {
    app::dashboard_page(cx, "Games", async {
        let query = query_params::<GamesQuery>(cx)?;
        let store: &Arc<dyn DashboardReadStore> = app_context(cx);
        let import_id = query.import_id.as_deref();
        let mut page = query.page.unwrap_or(1).max(1);
        let mut game_page = store.dashboard_games(import_id, page).await?;
        let page_count = u32::try_from(game_page.total)
            .unwrap_or(u32::MAX)
            .div_ceil(GAMES_PER_PAGE);
        if page_count > 0 && page > page_count {
            page = page_count;
            game_page = store.dashboard_games(import_id, page).await?;
        }
        let DashboardGamePage {
            games,
            total,
            pending,
            approved,
            rejected,
        } = game_page;
        let imports = if query.import_id.is_none() {
            store.pending_game_imports().await?
        } else {
            Vec::new()
        };
        let return_url = games_url(import_id, page);
        let push: &Arc<Push> = app_context(cx);

        view! { cx =>
            <div class="flex flex-col gap-8">
                <section>
                    <div class="flex flex-col gap-4 sm:flex-row sm:items-end sm:justify-between">
                        <div>
                            if query.import_id.is_some() {
                                <a href="/" hx-boost="true" class="text-sm text-gray-500 underline decoration-gray-300 underline-offset-4 hover:text-gray-950 dark:text-gray-400 dark:decoration-gray-700 dark:hover:text-white">
                                    "← All games"
                                </a>
                                <h1 class="mt-3 text-3xl font-semibold tracking-tight">"Review import"</h1>
                            } else {
                                <h1 class="text-3xl font-semibold tracking-tight">"Games"</h1>
                            }
                        </div>
                        if let Some(import_id) = query.import_id.as_deref()
                            && pending > 0
                        {
                            <form method="post" action=(format!("/imports/{import_id}/approve")) hx-boost="true">
                                <button type="submit" class="inline-flex w-full items-center justify-center rounded-lg bg-emerald-600 px-4 py-2.5 text-sm font-semibold text-white shadow-sm hover:bg-emerald-500 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-emerald-600 sm:w-auto">
                                    (if pending == 1 { "Approve remaining game" } else { "Approve remaining games" })
                                </button>
                            </form>
                        }
                    </div>

                    <div class="mt-5 flex flex-wrap gap-2 text-sm">
                        status_count(label: "Pending", count: pending, classes: "bg-amber-50 text-amber-800 ring-amber-600/20 dark:bg-amber-950 dark:text-amber-200")
                        status_count(label: "Approved", count: approved, classes: "bg-emerald-50 text-emerald-800 ring-emerald-600/20 dark:bg-emerald-950 dark:text-emerald-200")
                        status_count(label: "Rejected", count: rejected, classes: "bg-rose-50 text-rose-800 ring-rose-600/20 dark:bg-rose-950 dark:text-rose-200")
                    </div>
                    if query.error.as_deref() == Some("name_too_long") {
                        <p role="alert" class="mt-4 rounded-lg bg-rose-50 px-4 py-2.5 text-sm text-rose-800 dark:bg-rose-950 dark:text-rose-200">
                            (format!("Name must be at most {MAX_DISPLAY_NAME_CHARACTERS} characters."))
                        </p>
                    }
                </section>

                if query.import_id.is_none() && !imports.is_empty() {
                    import_list(imports: &imports)
                }

                <section aria-labelledby="game-list-title">
                    <div class="flex items-center justify-between gap-4">
                        <h2 id="game-list-title" class="text-lg font-semibold">
                            (if query.import_id.is_some() { "Games in this import" } else { "All games" })
                        </h2>
                        <span class="text-sm text-gray-500 dark:text-gray-400">
                            (format!("{total} total"))
                        </span>
                    </div>
                    if total == 0 {
                        <div class="mt-4 rounded-xl border border-dashed border-gray-300 px-6 py-12 text-center dark:border-gray-700">
                            <p class="font-medium">(if query.import_id.is_some() { "Import not found" } else { "No games yet" })</p>
                        </div>
                    } else {
                        <div class="mt-4 grid gap-4">
                            for game in &games {
                                game_card(game: game, return_url: &return_url)
                            }
                        </div>
                    }
                    if page_count > 1 {
                        <nav aria-label="Pages" class="mt-6 flex items-center justify-between gap-4 text-sm">
                            if page > 1 {
                                <a href=(games_url(import_id, page - 1)) hx-boost="true" class="text-gray-500 underline decoration-gray-300 underline-offset-4 hover:text-gray-950 dark:text-gray-400 dark:decoration-gray-700 dark:hover:text-white">
                                    "← Previous"
                                </a>
                            } else {
                                <span></span>
                            }
                            <span class="text-gray-500 dark:text-gray-400">(format!("Page {page} of {page_count}"))</span>
                            if page < page_count {
                                <a href=(games_url(import_id, page + 1)) hx-boost="true" class="text-gray-500 underline decoration-gray-300 underline-offset-4 hover:text-gray-950 dark:text-gray-400 dark:decoration-gray-700 dark:hover:text-white">
                                    "Next →"
                                </a>
                            } else {
                                <span></span>
                            }
                        </nav>
                    }
                </section>

                notification_controls(public_key: push.public_key())
            </div>
        }
    })
    .await
}

#[component]
async fn import_list(imports: &[DashboardGameImport]) -> Result {
    view! {
        <section aria-labelledby="pending-imports-title">
            <div class="flex items-end justify-between gap-4">
                <div>
                    <h2 id="pending-imports-title" class="text-lg font-semibold">"Imports needing review"</h2>
                </div>
                <span class="text-sm text-gray-500 dark:text-gray-400">(format!("{} open", imports.len()))</span>
            </div>
            <div class="mt-4 grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                for import in imports {
                    <a
                        href=(games_url(Some(&import.id), 1))
                        hx-boost="true"
                        class="group rounded-xl border border-amber-200 bg-amber-50/70 p-4 text-inherit no-underline shadow-sm transition hover:-translate-y-0.5 hover:border-amber-300 hover:shadow-md dark:border-amber-900 dark:bg-amber-950/40 dark:hover:border-amber-800"
                    >
                        <div class="flex items-start justify-between gap-3">
                            <div>
                                <p class="font-semibold">(plural(import.pending_count, "game", "games")) " pending"</p>
                                <p class="mt-1 text-xs text-amber-800/70 dark:text-amber-200/70">(format_time(import.created_at))</p>
                            </div>
                            <span aria-hidden="true" class="text-amber-700 transition group-hover:translate-x-0.5 dark:text-amber-300">"→"</span>
                        </div>
                        if import.approved_count > 0 || import.rejected_count > 0 {
                            <p class="mt-3 text-xs text-gray-500 dark:text-gray-400">
                                (format!("{} approved · {} rejected", import.approved_count, import.rejected_count))
                            </p>
                        }
                    </a>
                }
            </div>
        </section>
    }
}

#[component]
async fn game_card(game: &DashboardGame, return_url: &str) -> Result {
    let title_id = format!("game-{}-title", game.id);
    let pending = is_pending(game);
    let review_status = if game.approved_at.is_some() {
        Some(("Approved", "text-emerald-700 dark:text-emerald-400", "✓"))
    } else if game.rejected_at.is_some() {
        Some(("Rejected", "text-rose-700 dark:text-rose-400", "×"))
    } else {
        None
    };
    let (availability, availability_classes) = match game.availability.as_str() {
        "free" => ("Free now", "bg-emerald-500"),
        "upcoming" => ("Upcoming", "bg-amber-500"),
        "gone" => ("Gone", "bg-gray-400 dark:bg-gray-500"),
        _ => ("Unknown", "bg-gray-400 dark:bg-gray-500"),
    };
    let primary_price = game
        .prices
        .iter()
        .find(|price| price.currency_code == "USD")
        .or_else(|| game.prices.first())
        .map(|price| money::format(&price.currency_code, price.amount_minor));
    let review_query = return_url
        .strip_prefix("/?")
        .map(|query| format!("?{query}"))
        .unwrap_or_default();

    view! {
        <article aria-labelledby=(title_id.clone()) class="overflow-hidden rounded-3xl border border-gray-200 bg-white shadow-sm dark:border-gray-800 dark:bg-gray-900">
            <div class="grid grid-cols-[6.5rem_minmax(0,1fr)] gap-4 p-3 sm:grid-cols-[8rem_minmax(0,1fr)] sm:gap-5">
                <img
                    src=(game.image_url.as_str())
                    alt=""
                    loading="lazy"
                    class="aspect-[3/4] w-full rounded-xl bg-gray-100 object-cover ring-1 ring-black/5 dark:bg-gray-800 dark:ring-white/10"
                >
                <div class="min-w-0 py-1 pr-1">
                    <div class="min-w-0">
                        <div class="flex min-w-0 items-center gap-2">
                            <img src=(EPIC_GAMES_LOGO) alt="Epic Games" class="h-6 w-auto shrink-0">
                            <h3 id=(title_id) class="truncate text-lg font-semibold leading-tight" title=(game.display_name.as_str())>(game.display_name.as_str())</h3>
                        </div>
                        if game.display_name != game.name {
                            <p class="mt-2 truncate text-sm text-gray-500 dark:text-gray-400" title=(game.name.as_str())>(game.name.as_str())</p>
                        }
                        <div class="mt-2 flex items-center gap-2 text-sm font-medium">
                            <span class=(class!("size-2 rounded-full", availability_classes))></span>
                            <span>(availability)</span>
                        </div>
                    </div>

                    <dl class="mt-5 grid gap-x-6 gap-y-3 text-sm sm:grid-cols-2">
                        date_detail(label: "Starts", value: game.starts_at)
                        date_detail(label: "Ends", value: game.ends_at)
                    </dl>

                    <div class="mt-4 flex flex-wrap items-center gap-x-4 gap-y-2 text-sm">
                        if let Some(price) = primary_price.as_deref() {
                            <span class="font-medium tabular-nums">(price)</span>
                        }
                        <a href=(store_url(&game.store_id, &game.path)) target="_blank" rel="noreferrer" class="font-medium underline decoration-gray-300 underline-offset-4 hover:decoration-gray-600 dark:decoration-gray-700 dark:hover:decoration-gray-300">
                            "Open store page ↗"
                        </a>
                        if game.prices.len() > 1 {
                            <details class="group">
                                <summary class="cursor-pointer list-none text-gray-500 underline decoration-gray-300 underline-offset-4 hover:text-gray-950 dark:text-gray-400 dark:decoration-gray-700 dark:hover:text-white">
                                    (format!("{} prices", game.prices.len()))
                                </summary>
                                <div class="mt-2 grid min-w-48 grid-cols-2 gap-x-5 gap-y-1 rounded-lg border border-gray-200 bg-gray-50 p-3 text-xs shadow-sm dark:border-gray-700 dark:bg-gray-950">
                                    for price in &game.prices {
                                        <span class="text-gray-500 dark:text-gray-400">(price.currency_code.as_str())</span>
                                        <span class="text-right font-medium tabular-nums">(money::format(&price.currency_code, price.amount_minor))</span>
                                    }
                                </div>
                            </details>
                        }
                        if let Some((label, classes, symbol)) = review_status {
                            <span class=(class!("ml-auto inline-flex items-center gap-1 font-medium", classes))>
                                <span aria-hidden="true">(symbol)</span>
                                <span>(label)</span>
                            </span>
                        }
                    </div>
                </div>
            </div>

            <div class="flex flex-wrap items-center justify-end gap-2 border-t border-gray-200 bg-gray-50/80 px-4 py-3 dark:border-gray-800 dark:bg-gray-950/50 sm:px-5">
                <details class="mr-auto">
                    <summary class="cursor-pointer list-none rounded-lg px-1 py-2 text-sm font-medium text-gray-500 underline decoration-gray-300 underline-offset-4 hover:text-gray-950 dark:text-gray-400 dark:decoration-gray-700 dark:hover:text-white">
                        "Edit name"
                    </summary>
                    <form method="post" action=(format!("/games/{}/name{review_query}", game.id)) hx-boost="true" class="mt-2 flex gap-2">
                        <input
                            type="text"
                            name="display_name"
                            value=(game.display_name.as_str())
                            maxlength=(MAX_DISPLAY_NAME_CHARACTERS)
                            aria-label="Name"
                            class="min-w-0 flex-1 rounded-lg border border-gray-300 bg-white px-3 py-2 text-sm dark:border-gray-700 dark:bg-gray-900"
                        >
                        <button type="submit" class="rounded-lg border border-gray-300 px-3.5 py-2 text-sm font-semibold hover:bg-white dark:border-gray-700 dark:hover:bg-gray-900">
                            "Save"
                        </button>
                    </form>
                </details>
                if pending {
                    <form method="post" action=(format!("/games/{}/reject{review_query}", game.id)) hx-boost="true">
                        <button type="submit" class="rounded-lg px-3.5 py-2 text-sm font-semibold text-rose-700 hover:bg-rose-50 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-rose-600 dark:text-rose-300 dark:hover:bg-rose-950">
                            "Reject"
                        </button>
                    </form>
                    <form method="post" action=(format!("/games/{}/approve{review_query}", game.id)) hx-boost="true">
                        <button type="submit" class="rounded-lg bg-gray-900 px-3.5 py-2 text-sm font-semibold text-white shadow-sm hover:bg-gray-700 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-gray-900 dark:bg-gray-100 dark:text-gray-950 dark:hover:bg-white">
                            "Approve"
                        </button>
                    </form>
                } else if !game.is_broadcast {
                    <form method="post" action=(format!("/games/{}/undo{review_query}", game.id)) hx-boost="true">
                        <button type="submit" class="rounded-lg px-3.5 py-2 text-sm font-semibold text-gray-700 hover:bg-gray-100 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-gray-600 dark:text-gray-300 dark:hover:bg-gray-800">
                            "Undo"
                        </button>
                    </form>
                }
            </div>
        </article>
    }
}

#[component]
async fn status_count(label: &str, count: i64, classes: &str) -> Result {
    view! {
        <span class=(class!("inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 font-medium ring-1 ring-inset", classes))>
            <span>(count)</span>
            <span>(label)</span>
        </span>
    }
}

#[component]
async fn date_detail(label: &str, value: DateTime<Utc>) -> Result {
    view! {
        <div>
            <dt class="text-xs font-medium uppercase tracking-wide text-gray-400 dark:text-gray-500">(label)</dt>
            <dd class="mt-1 font-medium">
                <span class="block">(value.format("%b %-d, %Y").to_string())</span>
                <span class="block text-xs text-gray-500 dark:text-gray-400">(value.format("%H:%M UTC").to_string())</span>
            </dd>
        </div>
    }
}

#[component]
async fn notification_controls(public_key: &str) -> Result {
    view! {
        <section class="rounded-2xl border border-gray-200 bg-gray-50 p-5 dark:border-gray-800 dark:bg-gray-900/60" aria-labelledby="notifications-title">
            <div class="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
                <div>
                    <h2 id="notifications-title" class="font-semibold">"Admin notifications"</h2>
                </div>
                <div class="flex flex-wrap gap-2">
                    <button
                        id="push-toggle"
                        type="button"
                        data-vapid-public-key=(public_key)
                        class="rounded-lg bg-gray-900 px-4 py-2 text-sm font-medium text-white hover:bg-gray-700 disabled:opacity-50 dark:bg-gray-100 dark:text-gray-950 dark:hover:bg-white"
                    >
                        "Enable notifications"
                    </button>
                    <button
                        id="push-test"
                        type="button"
                        disabled=""
                        class="rounded-lg border border-gray-300 px-4 py-2 text-sm font-medium disabled:opacity-50 dark:border-gray-700"
                    >
                        "Send test"
                    </button>
                </div>
            </div>
            <p id="push-status" class="mt-3 text-sm text-gray-500 dark:text-gray-400" aria-live="polite"></p>
        </section>
    }
}

#[route(POST "/games/{game_id}/approve")]
async fn approve_game(cx: &Cx) -> Result<SeeOther> {
    if auth::admin_for_form(cx).await?.is_none() {
        return Ok(see_other("/sign-in"));
    }
    let game_id = path_param_segment(cx, "game_id");
    let query = query_params::<ReviewQuery>(cx)?;
    let store: &Arc<dyn GameReviewStore> = app_context(cx);
    review_game(
        store.as_ref(),
        GameReview::ApproveGame {
            game_id: game_id.to_owned(),
        },
    )
    .await?;
    Ok(see_other(games_url(
        query.import_id.as_deref(),
        query.page.unwrap_or(1),
    )))
}

#[route(POST "/games/{game_id}/reject")]
async fn reject_game(cx: &Cx) -> Result<SeeOther> {
    if auth::admin_for_form(cx).await?.is_none() {
        return Ok(see_other("/sign-in"));
    }
    let game_id = path_param_segment(cx, "game_id");
    let query = query_params::<ReviewQuery>(cx)?;
    let store: &Arc<dyn GameReviewStore> = app_context(cx);
    review_game(
        store.as_ref(),
        GameReview::RejectGame {
            game_id: game_id.to_owned(),
        },
    )
    .await?;
    Ok(see_other(games_url(
        query.import_id.as_deref(),
        query.page.unwrap_or(1),
    )))
}

#[route(POST "/games/{game_id}/undo")]
async fn undo_review(cx: &Cx) -> Result<SeeOther> {
    if auth::admin_for_form(cx).await?.is_none() {
        return Ok(see_other("/sign-in"));
    }
    let game_id = path_param_segment(cx, "game_id");
    let query = query_params::<ReviewQuery>(cx)?;
    let store: &Arc<dyn GameReviewStore> = app_context(cx);
    review_game(
        store.as_ref(),
        GameReview::UndoReview {
            game_id: game_id.to_owned(),
        },
    )
    .await?;
    Ok(see_other(games_url(
        query.import_id.as_deref(),
        query.page.unwrap_or(1),
    )))
}

#[route(POST "/games/{game_id}/name")]
async fn rename_game(cx: &Cx, body: Body) -> Result<SeeOther> {
    if auth::admin_for_form(cx).await?.is_none() {
        return Ok(see_other("/sign-in"));
    }
    let bytes = crate::http::read_body(body, MAX_FORM_BODY_BYTES).await?;
    let raw_display_name = url::form_urlencoded::parse(&bytes)
        .find_map(|(key, value)| (key == "display_name").then(|| value.into_owned()))
        .ok_or_else(|| bad_request("missing display_name"))?;
    let game_id = path_param_segment(cx, "game_id");
    let query = query_params::<ReviewQuery>(cx)?;
    let display_name = raw_display_name.trim();
    if display_name.chars().any(char::is_control) {
        return Err(bad_request("display_name contains control characters").into());
    }
    if display_name.chars().count() > MAX_DISPLAY_NAME_CHARACTERS {
        return Ok(see_other(games_url_with_error(
            query.import_id.as_deref(),
            query.page.unwrap_or(1),
            "name_too_long",
        )));
    }
    let display_name = (!display_name.is_empty()).then_some(display_name);
    let store: &Arc<dyn GameReviewStore> = app_context(cx);
    store.rename_game(game_id, display_name).await?;
    Ok(see_other(games_url(
        query.import_id.as_deref(),
        query.page.unwrap_or(1),
    )))
}

#[route(POST "/imports/{import_id}/approve")]
async fn approve_import(cx: &Cx) -> Result<SeeOther> {
    if auth::admin_for_form(cx).await?.is_none() {
        return Ok(see_other("/sign-in"));
    }
    let import_id = path_param_segment(cx, "import_id");
    let store: &Arc<dyn GameReviewStore> = app_context(cx);
    review_game(
        store.as_ref(),
        GameReview::ApproveImport {
            import_id: import_id.to_owned(),
        },
    )
    .await?;
    Ok(see_other(games_url(Some(import_id), 1)))
}

fn games_url(import_id: Option<&str>, page: u32) -> String {
    games_url_inner(import_id, page, None)
}

fn games_url_with_error(import_id: Option<&str>, page: u32, error: &str) -> String {
    games_url_inner(import_id, page, Some(error))
}

fn games_url_inner(import_id: Option<&str>, page: u32, error: Option<&str>) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if let Some(import_id) = import_id {
        query.append_pair("import", import_id);
    }
    if page > 1 {
        query.append_pair("page", &page.to_string());
    }
    if let Some(error) = error {
        query.append_pair("error", error);
    }
    let query = query.finish();
    if query.is_empty() {
        "/".to_owned()
    } else {
        format!("/?{query}")
    }
}

fn is_pending(game: &DashboardGame) -> bool {
    game.approved_at.is_none() && game.rejected_at.is_none()
}

fn store_url(store_id: &str, path: &str) -> String {
    match store_id {
        "epic_games" if crate::imports::is_valid_epic_path(path) => {
            format!("https://store.epicgames.com{path}")
        }
        _ if store_id != "epic_games" && path.starts_with("https://") => path.to_owned(),
        _ => "#".to_owned(),
    }
}

fn format_time(time: DateTime<Utc>) -> String {
    time.format("%b %-d, %Y · %H:%M UTC").to_string()
}

fn plural(count: i64, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}
