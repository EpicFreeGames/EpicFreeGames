use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use thiserror::Error;
use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{
        Router, StatusCode,
        content::{Form, Json},
        error::bad_request,
        header, query_params,
        request::headers,
        response::{IntoResponse, Response},
        route,
    },
    view::view,
};
use url::Url;

const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Error)]
enum DevIdpError {
    #[error("{0} must be set")]
    MissingSetting(&'static str),
    #[error("{name} must be a whole number")]
    InvalidNumber {
        name: &'static str,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("DEV_IDP_URL is invalid")]
    InvalidBaseUrl(#[source] url::ParseError),
    #[error("dev identity provider failed")]
    Io(#[from] std::io::Error),
}

struct Provider {
    base_url: String,
    dash_url: String,
    client_id: String,
    client_secret: String,
    access_lifetime: Duration,
    identities: Vec<Identity>,
    codes: Mutex<HashMap<String, PendingCode>>,
    access_tokens: Mutex<HashMap<String, AccessToken>>,
}

struct PendingCode {
    identity: Identity,
    redirect_uri: String,
    code_challenge: String,
    created_at: Instant,
}

struct AccessToken {
    identity: Identity,
    expires_at: Instant,
}

#[derive(Clone)]
struct Identity {
    id: String,
    username: String,
    global_name: String,
}

#[topcoat::router::query_params(error = bad_request)]
struct AuthorizeQuery {
    client_id: String,
    redirect_uri: String,
    response_type: String,
    scope: String,
    state: String,
    code_challenge: String,
    code_challenge_method: String,
    user: Option<String>,
}

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    code: String,
    redirect_uri: String,
    client_id: String,
    client_secret: String,
    code_verifier: String,
}

#[derive(Serialize)]
struct UserResponse<'a> {
    id: &'a str,
    username: &'a str,
    discriminator: &'static str,
    global_name: &'a str,
    avatar: Option<&'static str>,
}

#[tokio::main]
async fn main() -> Result<(), DevIdpError> {
    let admin_id = required("DEV_ADMIN_DISCORD_USER_ID")?;
    let provider = Provider {
        base_url: required("DEV_IDP_URL")?.trim_end_matches('/').to_owned(),
        dash_url: required("DASH_URL")?.trim_end_matches('/').to_owned(),
        client_id: required("OAUTH_CLIENT_ID")?,
        client_secret: required("OAUTH_CLIENT_SECRET")?,
        access_lifetime: Duration::from_secs(optional_number("DEV_IDP_ACCESS_LIFETIME", 3600)?),
        identities: vec![
            Identity {
                id: admin_id,
                username: "admin".to_owned(),
                global_name: "Admin".to_owned(),
            },
            Identity {
                id: "100000000000000002".to_owned(),
                username: "not-admin".to_owned(),
                global_name: "Not Admin".to_owned(),
            },
        ],
        codes: Mutex::new(HashMap::new()),
        access_tokens: Mutex::new(HashMap::new()),
    };

    topcoat::start(
        Router::builder()
            .route(authorize)
            .route(exchange_token)
            .route(current_user)
            .route(health)
            .app_context(provider)
            .build(),
    )
    .await?;
    Ok(())
}

#[route(GET "/oauth2/authorize")]
async fn authorize(cx: &Cx) -> Result<Response> {
    let query = query_params::<AuthorizeQuery>(cx)?;
    let provider = provider(cx);
    if query.client_id != provider.client_id
        || query.redirect_uri != format!("{}/auth/callback", provider.dash_url)
        || query.response_type != "code"
        || !query.scope.split(' ').any(|scope| scope == "identify")
        || query.state.is_empty()
        || query.code_challenge.is_empty()
        || query.code_challenge_method != "S256"
    {
        return Err(bad_request("invalid OAuth authorization request").into());
    }

    if let Some(user_id) = query.user.as_deref() {
        let Some(identity) = provider
            .identities
            .iter()
            .find(|identity| identity.id == user_id)
            .cloned()
        else {
            return Err(bad_request("unknown dev user").into());
        };
        let code = random_token();
        provider
            .codes
            .lock()
            .expect("dev OAuth code lock poisoned")
            .insert(
                code.clone(),
                PendingCode {
                    identity,
                    redirect_uri: query.redirect_uri.clone(),
                    code_challenge: query.code_challenge.clone(),
                    created_at: Instant::now(),
                },
            );
        let mut callback = Url::parse(&query.redirect_uri)?;
        callback
            .query_pairs_mut()
            .append_pair("code", &code)
            .append_pair("state", &query.state);
        return redirect(callback.as_str(), cx);
    }

    let users = provider
        .identities
        .iter()
        .map(|identity| {
            Ok((
                authorize_url(provider, query, &identity.id)?,
                identity.to_owned(),
            ))
        })
        .collect::<std::result::Result<Vec<_>, DevIdpError>>()?;
    view! {
        <!DOCTYPE html>
        <html lang="en" style="color-scheme: light dark">
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>"EpicFreeGames dev login"</title>
            </head>
            <body>
                <main>
                    <h1>"Pick a dev Discord user"</h1>
                    for (url, identity) in users {
                        <p>
                            <a href=(url)>
                                (identity.global_name) " — " (identity.id)
                            </a>
                        </p>
                    }
                </main>
            </body>
        </html>
    }?
    .into_response(cx)
}

#[route(POST "/api/oauth2/token")]
async fn exchange_token(cx: &Cx, Form(form): Form<TokenForm>) -> Result<Response> {
    let provider = provider(cx);
    if form.client_id != provider.client_id || form.client_secret != provider.client_secret {
        return oauth_error("invalid_client", cx);
    }
    if form.grant_type != "authorization_code" {
        return oauth_error("unsupported_grant_type", cx);
    }

    let Some(pending) = provider
        .codes
        .lock()
        .expect("dev OAuth code lock poisoned")
        .remove(&form.code)
    else {
        return oauth_error("invalid_grant", cx);
    };
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(form.code_verifier.as_bytes()));
    if pending.created_at.elapsed() >= CODE_LIFETIME
        || form.redirect_uri != pending.redirect_uri
        || challenge != pending.code_challenge
    {
        return oauth_error("invalid_grant", cx);
    }

    let access_token = random_token();
    provider
        .access_tokens
        .lock()
        .expect("dev OAuth access token lock poisoned")
        .insert(
            access_token.clone(),
            AccessToken {
                identity: pending.identity,
                expires_at: Instant::now() + provider.access_lifetime,
            },
        );

    Json(json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": provider.access_lifetime.as_secs(),
        "scope": "identify"
    }))
    .into_response(cx)
}

#[route(GET "/api/users/@me")]
async fn current_user(cx: &Cx) -> Result<Response> {
    let bearer_token = headers(cx)
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let identity = bearer_token.and_then(|bearer_token| {
        provider(cx)
            .access_tokens
            .lock()
            .expect("dev OAuth access token lock poisoned")
            .get(bearer_token)
            .filter(|access| access.expires_at > Instant::now())
            .map(|access| access.identity.clone())
    });
    let Some(identity) = identity else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "401: Unauthorized", "code": 0 })),
        )
            .into_response(cx);
    };

    Json(UserResponse {
        id: &identity.id,
        username: &identity.username,
        discriminator: "0",
        global_name: &identity.global_name,
        avatar: None,
    })
    .into_response(cx)
}

#[route(GET "/health")]
async fn health() -> Result<&'static str> {
    Ok("ok")
}

fn authorize_url(
    provider: &Provider,
    query: &AuthorizeQuery,
    user_id: &str,
) -> std::result::Result<String, DevIdpError> {
    let mut url = Url::parse(&format!("{}/oauth2/authorize", provider.base_url))
        .map_err(DevIdpError::InvalidBaseUrl)?;
    url.query_pairs_mut()
        .append_pair("client_id", &query.client_id)
        .append_pair("redirect_uri", &query.redirect_uri)
        .append_pair("response_type", &query.response_type)
        .append_pair("scope", &query.scope)
        .append_pair("state", &query.state)
        .append_pair("code_challenge", &query.code_challenge)
        .append_pair("code_challenge_method", &query.code_challenge_method)
        .append_pair("user", user_id);
    Ok(url.into())
}

fn random_token() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn provider(cx: &Cx) -> &Provider {
    app_context(cx)
}

fn oauth_error(code: &str, cx: &Cx) -> Result<Response> {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": code }))).into_response(cx)
}

fn redirect(location: &str, cx: &Cx) -> Result<Response> {
    (StatusCode::FOUND, [(header::LOCATION, location)], ()).into_response(cx)
}

fn required(name: &'static str) -> std::result::Result<String, DevIdpError> {
    std::env::var(name).map_err(|_| DevIdpError::MissingSetting(name))
}

fn optional_number(name: &'static str, fallback: u64) -> std::result::Result<u64, DevIdpError> {
    match std::env::var(name) {
        Ok(value) => value
            .parse()
            .map_err(|source| DevIdpError::InvalidNumber { name, source }),
        Err(_) => Ok(fallback),
    }
}
