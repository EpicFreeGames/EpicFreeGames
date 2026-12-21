mod cookies;
mod oauth;
pub mod routes;
mod sessions;

use std::{collections::HashSet, sync::Arc};
use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{
        error::{forbidden, redirect, unauthorized},
        request::uri,
    },
};

use crate::{clock::Clock, config::WebConfig};
use cookies::{remove_session_cookie, session_cookie};
use oauth::OAuth;
pub use oauth::OAuthError;
pub(crate) use sessions::{
    DashboardSessionStore, DashboardSessionStoreError, create_session, delete_session,
    run_session_cleanup, session_user,
};

pub struct Auth {
    oauth: OAuth,
    admin_user_ids: HashSet<String>,
    secure_cookies: bool,
    clock: Clock,
}

pub struct User {
    discord_user_id: String,
}

impl User {
    pub fn discord_user_id(&self) -> &str {
        &self.discord_user_id
    }
}

impl Auth {
    pub fn new(config: &WebConfig, clock: Clock) -> std::result::Result<Self, OAuthError> {
        Ok(Self {
            oauth: OAuth::new(config)?,
            admin_user_ids: config.admin_discord_user_ids.iter().cloned().collect(),
            secure_cookies: config.dash_url.scheme() == "https",
            clock,
        })
    }

    fn is_admin(&self, discord_user_id: &str) -> bool {
        self.admin_user_ids.contains(discord_user_id)
    }
}

#[tracing::instrument(name = "auth::fetch_current_user", level = "debug", skip_all)]
pub async fn fetch_current_user(cx: &Cx) -> Result<Option<User>> {
    let auth = auth(cx);
    let Some(token) = session_cookie(cx, auth.secure_cookies) else {
        return Ok(None);
    };
    let Some(discord_user_id) = session_user(session_store(cx), &token).await? else {
        remove_session_cookie(cx, auth.secure_cookies);
        return Ok(None);
    };

    Ok(Some(User { discord_user_id }))
}

#[tracing::instrument(name = "auth::require_auth", level = "debug", skip_all)]
pub async fn require_auth(cx: &Cx) -> Result<User> {
    let return_to = uri(cx).path_and_query().map_or("/", |value| value.as_str());
    let sign_in_url = format!("/sign-in?{}", return_query(return_to));
    let Some(user) = fetch_current_user(cx).await? else {
        return Err(redirect(&sign_in_url).into());
    };

    crate::http::record_user(cx, &user.discord_user_id);
    Ok(user)
}

#[tracing::instrument(name = "auth::require_admin", level = "debug", skip_all)]
pub async fn require_admin(cx: &Cx) -> Result<User> {
    let user = require_auth(cx).await?;
    ensure_admin(cx, user)
}

#[tracing::instrument(name = "auth::require_admin_api", level = "debug", skip_all)]
pub async fn require_admin_api(cx: &Cx) -> Result<User> {
    let user = fetch_current_user(cx).await?.ok_or_else(unauthorized)?;
    crate::http::record_user(cx, &user.discord_user_id);
    ensure_admin(cx, user)
}

#[tracing::instrument(name = "auth::admin_for_form", level = "debug", skip_all)]
pub async fn admin_for_form(cx: &Cx) -> Result<Option<User>> {
    let Some(user) = fetch_current_user(cx).await? else {
        return Ok(None);
    };
    crate::http::record_user(cx, &user.discord_user_id);
    ensure_admin(cx, user).map(Some)
}

fn ensure_admin(cx: &Cx, user: User) -> Result<User> {
    if !auth(cx).is_admin(&user.discord_user_id) {
        return Err(forbidden().into());
    }
    Ok(user)
}

fn auth(cx: &Cx) -> &Arc<Auth> {
    app_context(cx)
}

fn session_store(cx: &Cx) -> &dyn DashboardSessionStore {
    app_context::<Arc<dyn DashboardSessionStore>>(cx).as_ref()
}

fn return_query(value: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("return_to", value)
        .finish()
}
