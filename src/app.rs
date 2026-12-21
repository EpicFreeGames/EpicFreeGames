use std::future::Future;

use topcoat::{
    Result,
    asset::{Asset, asset},
    context::Cx,
    htmx::hx_request,
    router::request::{headers, uri},
    tailwind,
    view::{View, class, view},
};

use crate::auth;

const HTMX: Asset = asset!("assets/htmx-4.0.0.min.js");
const PUSH_SCRIPT: Asset = asset!("assets/push.js");
const STYLESHEET: Asset = tailwind::stylesheet!();

pub async fn dashboard_page(
    cx: &Cx,
    title: &str,
    content: impl Future<Output = Result> + Send,
) -> Result {
    auth::require_admin(cx).await?;
    let content = content.await?;
    let path = uri(cx).path();
    let body = view! { cx =>
        <header class="fixed inset-x-0 bottom-0 z-10 h-14 bg-gray-125/80 backdrop-blur-md sm:sticky sm:top-0 sm:h-9">
            <div class="mx-auto flex h-full w-full max-w-(--page-width) items-center px-3 sm:px-6">
                <nav class="flex h-full items-center">
                    <a
                        href="/"
                        hx-boost="true"
                        class=(class!(
                            "inline-flex h-full items-center px-3 text-sm text-inherit no-underline outline-2 outline-transparent outline-offset-[-2px] hover:bg-gray-200/80 focus-visible:outline-gray-400",
                            "underline" if path == "/",
                        ))
                    >
                        "Games"
                    </a>
                    <a
                        href="/broadcasts"
                        hx-boost="true"
                        class=(class!(
                            "inline-flex h-full items-center px-3 text-sm text-inherit no-underline outline-2 outline-transparent outline-offset-[-2px] hover:bg-gray-200/80 focus-visible:outline-gray-400",
                            "underline" if path.starts_with("/broadcasts"),
                        ))
                    >
                        "Broadcasts"
                    </a>
                    <a
                        href="/support"
                        hx-boost="true"
                        class=(class!(
                            "inline-flex h-full items-center px-3 text-sm text-inherit no-underline outline-2 outline-transparent outline-offset-[-2px] hover:bg-gray-200/80 focus-visible:outline-gray-400",
                            "underline" if path.starts_with("/support"),
                        ))
                    >
                        "Support"
                    </a>
                </nav>
                <form method="post" action="/logout" hx-boost="true" class="ml-auto h-full">
                    <button
                        type="submit"
                        class="inline-flex h-full items-center px-3 text-sm text-inherit outline-2 outline-transparent outline-offset-[-2px] hover:bg-gray-200/80 focus-visible:outline-gray-400"
                    >
                        "Log out"
                    </button>
                </form>
            </div>
        </header>
        <main class="mx-auto w-full max-w-(--page-width) px-6 py-6 pb-20 sm:px-9 sm:pb-6">
            (content)
        </main>
    }?;

    document(cx, title, body).await
}

pub async fn document(cx: &Cx, page_title: &str, content: View) -> Result {
    let title = format!("{page_title} — EpicFreeGames Dashboard");
    let is_history_restore = headers(cx).contains_key("hx-history-restore-request");
    if hx_request(cx) && !is_history_restore {
        return view! { cx =>
            <title>(title)</title>
            (content)
        };
    }

    view! { cx =>
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <meta name="theme-color" content="#0a0a0a">
                <title>(title)</title>
                <link rel="manifest" href="/manifest.webmanifest">
                <link rel="apple-touch-icon" href="/icon-192.png">
                <link rel="stylesheet" href=(STYLESHEET)>
                <script defer="true" src=(HTMX)></script>
                <script defer="true" src=(PUSH_SCRIPT)></script>
                topcoat::dev::script()
            </head>
            <body class="min-h-screen bg-gray-50 text-gray-950 antialiased dark:bg-gray-950 dark:text-gray-100">
                (content)
            </body>
        </html>
    }
}
