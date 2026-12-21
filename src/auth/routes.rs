use super::{
    auth,
    cookies::{
        FlowCookie, remove_session_cookie, session_cookie, set_flow_cookie, set_session_cookie,
        take_flow_cookie,
    },
    create_session, delete_session, return_query, session_store,
};
use crate::http::{default_port, normalize_host, request_host, url_host};
use sha2::{Digest as _, Sha256};
use topcoat::{
    Result,
    asset::{Asset, asset},
    context::Cx,
    cookie::RouterBuilderCookieExt,
    router::{
        HeaderValue, RouterBuilder, StatusCode,
        error::{bad_request, forbidden, see_other, unauthorized},
        header, page, query_params,
        response::{IntoResponse, Response},
        route,
    },
    view::view,
};

pub(crate) const DISCORD_LOGO: Asset = asset!("assets/discord-symbol-white.svg");

pub fn register(builder: RouterBuilder) -> RouterBuilder {
    builder
        .cookies()
        .page(sign_in)
        .route(start_sign_in)
        .route(callback)
        .route(logout)
}

#[topcoat::router::query_params(error = bad_request)]
struct ReturnQuery {
    return_to: Option<String>,
}

#[topcoat::router::query_params(error = bad_request)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

#[page("/sign-in")]
async fn sign_in(cx: &Cx) -> Result {
    let return_to = safe_return_path(
        auth(cx).oauth.dash_url(),
        query_params::<ReturnQuery>(cx)?.return_to.as_deref(),
    );
    let href = format!("/auth/sign-in?{}", return_query(&return_to));

    let content = view! {
        <main class="mx-auto flex min-h-screen max-w-xl items-center px-4 py-10">
            <div>
                <h1 class="text-2xl font-semibold tracking-tight">"EpicFreeGames Dashboard"</h1>
                <p class="mt-6">
                    <a
                        href=(href)
                        class="inline-flex items-center gap-4 rounded-lg bg-[#5865f2] px-4 py-2.5 text-sm font-medium text-white outline-2 outline-transparent outline-offset-2 hover:bg-[#4752c4] focus-visible:outline-[#5865f2]"
                    >
                        <img src=(DISCORD_LOGO) alt="" class="h-5 w-5">
                        "Sign in with Discord"
                    </a>
                </p>
            </div>
        </main>
    }?;
    crate::app::document(cx, "Sign in", content).await
}

#[route(GET "/auth/sign-in")]
#[tracing::instrument(name = "auth::start_sign_in", level = "debug", skip_all)]
async fn start_sign_in(cx: &Cx) -> Result<Response> {
    let auth = auth(cx);
    let return_to = safe_return_path(
        auth.oauth.dash_url(),
        query_params::<ReturnQuery>(cx)?.return_to.as_deref(),
    );
    let dash_url = auth.oauth.dash_url();
    let expected_host = url_host(dash_url);
    let actual_host = request_host(cx).map(|host| normalize_host(host, default_port(dash_url)));
    if actual_host.as_deref() != Some(expected_host.as_str()) {
        let mut url = dash_url.join("auth/sign-in")?;
        url.query_pairs_mut().append_pair("return_to", &return_to);
        return redirect(StatusCode::FOUND, url.as_str(), cx);
    }

    let authorization = auth.oauth.authorize()?;
    let now = auth.clock.utc();
    set_flow_cookie(
        cx,
        FlowCookie::State,
        &authorization.state,
        auth.secure_cookies,
        now,
    );
    set_flow_cookie(
        cx,
        FlowCookie::Verifier,
        &authorization.verifier,
        auth.secure_cookies,
        now,
    );
    set_flow_cookie(cx, FlowCookie::Return, &return_to, auth.secure_cookies, now);

    redirect(StatusCode::FOUND, authorization.url.as_str(), cx)
}

#[route(GET "/auth/callback")]
#[tracing::instrument(name = "auth::callback", level = "info", skip_all)]
async fn callback(cx: &Cx) -> Result<Response> {
    let auth = auth(cx);
    let now = auth.clock.utc();
    let state_cookie = take_flow_cookie(cx, FlowCookie::State, auth.secure_cookies, now);
    let verifier_cookie = take_flow_cookie(cx, FlowCookie::Verifier, auth.secure_cookies, now);
    let return_cookie = take_flow_cookie(cx, FlowCookie::Return, auth.secure_cookies, now);
    let query = query_params::<CallbackQuery>(cx)?;
    if let Some(error) = query.error.as_deref() {
        tracing::warn!(oauth_error = %error, "OAuth provider returned an error");
        return see_other("/sign-in").into_response(cx);
    }
    let code = query
        .code
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| bad_request("missing OAuth code"))?;
    let query_state = query
        .state
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| bad_request("missing OAuth state"))?;
    let state = state_cookie.ok_or_else(|| bad_request("missing OAuth state cookie"))?;
    let verifier = verifier_cookie.ok_or_else(|| bad_request("missing OAuth verifier cookie"))?;
    let return_to = safe_return_path(auth.oauth.dash_url(), return_cookie.as_deref());
    if !tokens_match(query_state, &state) {
        return Err(bad_request("OAuth state mismatch").into());
    }

    let user = auth
        .oauth
        .exchange(code, &verifier)
        .await
        .inspect_err(|error| tracing::warn!(?error, "OAuth callback failed"))
        .map_err(|_| unauthorized())?;
    if !auth.is_admin(&user.id) {
        return Err(forbidden().into());
    }

    let session = create_session(session_store(cx), &user.id).await?;
    set_session_cookie(
        cx,
        &session.token,
        session.expires_at,
        auth.secure_cookies,
        auth.clock.utc(),
    );

    see_other(&return_to).into_response(cx)
}

#[route(POST "/logout")]
#[tracing::instrument(name = "auth::logout", level = "info", skip_all)]
async fn logout(cx: &Cx) -> Result<Response> {
    let auth = auth(cx);
    if let Some(token) = session_cookie(cx, auth.secure_cookies) {
        delete_session(session_store(cx), &token).await?;
    }
    remove_session_cookie(cx, auth.secure_cookies);
    see_other("/sign-in").into_response(cx)
}

fn tokens_match(left: &str, right: &str) -> bool {
    let left_hash = Sha256::digest(left.as_bytes());
    let right_hash = Sha256::digest(right.as_bytes());
    let diff = left_hash
        .iter()
        .zip(right_hash.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    diff == 0
}

fn safe_return_path(dash_url: &url::Url, value: Option<&str>) -> String {
    let Some(value) = value else {
        return "/".to_owned();
    };
    let Ok(url) = dash_url.join(value) else {
        return "/".to_owned();
    };
    if url.origin() != dash_url.origin() {
        return "/".to_owned();
    }
    let path = url.path();
    if !path.starts_with('/') || path.starts_with("//") {
        return "/".to_owned();
    }
    match url.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    }
}

fn redirect(status: StatusCode, location: &str, cx: &Cx) -> Result<Response> {
    (
        status,
        [(header::LOCATION, HeaderValue::from_str(location)?)],
        (),
    )
        .into_response(cx)
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::safe_return_path;

    #[test]
    fn safe_return_path_blocks_open_redirects() {
        let dash = Url::parse("https://dash.example.com").unwrap();
        assert_eq!(safe_return_path(&dash, Some("//evil.com")), "/");
        assert_eq!(safe_return_path(&dash, Some("/\\evil.com")), "/");
        assert_eq!(safe_return_path(&dash, Some("https://evil.com/path")), "/");
        assert_eq!(
            safe_return_path(&dash, Some("/broadcasts?tab=1")),
            "/broadcasts?tab=1"
        );
        assert_eq!(safe_return_path(&dash, Some("/")), "/");
        assert_eq!(safe_return_path(&dash, None), "/");
    }
}
