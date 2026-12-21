use chrono::{DateTime, Utc};
use topcoat::{
    context::Cx,
    cookie::{Cookie, Cookies, SameSite, private_cookies, time::Duration},
};

const FLOW_COOKIE_LIFETIME_SECONDS: i64 = 10 * 60;

#[derive(Clone, Copy)]
pub enum FlowCookie {
    State,
    Verifier,
    Return,
}

fn session_cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-efg_session"
    } else {
        "efg_session"
    }
}

fn flow_cookie_name(cookie: FlowCookie, secure: bool) -> &'static str {
    match (cookie, secure) {
        (FlowCookie::State, true) => "__Host-efg_oauth_state",
        (FlowCookie::State, false) => "efg_oauth_state",
        (FlowCookie::Verifier, true) => "__Host-efg_oauth_verifier",
        (FlowCookie::Verifier, false) => "efg_oauth_verifier",
        (FlowCookie::Return, true) => "__Host-efg_oauth_return",
        (FlowCookie::Return, false) => "efg_oauth_return",
    }
}

fn jar(cx: &Cx, secure: bool) -> impl Cookies {
    private_cookies(cx)
        .default_path("/")
        .default_http_only(true)
        .override_secure(secure)
        .default_same_site(SameSite::Lax)
}

pub fn set_flow_cookie(cx: &Cx, cookie: FlowCookie, value: &str, secure: bool, now: DateTime<Utc>) {
    let expires_at = now.timestamp() + FLOW_COOKIE_LIFETIME_SECONDS;
    let payload = encode_flow_value(expires_at, value);
    jar(cx, secure).add(
        Cookie::build((flow_cookie_name(cookie, secure), payload))
            .max_age(Duration::seconds(FLOW_COOKIE_LIFETIME_SECONDS))
            .build(),
    );
}

pub fn take_flow_cookie(
    cx: &Cx,
    cookie: FlowCookie,
    secure: bool,
    now: DateTime<Utc>,
) -> Option<String> {
    let name = flow_cookie_name(cookie, secure);
    let jar = jar(cx, secure);
    let raw = jar.get(name).map(|cookie| cookie.value().to_owned());
    jar.remove((name, ""));
    let raw = raw?;
    decode_flow_value(&raw, now.timestamp()).map(str::to_owned)
}

pub fn set_session_cookie(
    cx: &Cx,
    token: &str,
    expires_at: DateTime<Utc>,
    secure: bool,
    now: DateTime<Utc>,
) {
    let seconds = (expires_at - now).num_seconds().max(0);
    jar(cx, secure).add(
        Cookie::build((session_cookie_name(secure), token.to_owned()))
            .max_age(Duration::seconds(seconds))
            .build(),
    );
}

pub fn session_cookie(cx: &Cx, secure: bool) -> Option<String> {
    jar(cx, secure)
        .get(session_cookie_name(secure))
        .map(|cookie| cookie.value().to_owned())
}

pub fn remove_session_cookie(cx: &Cx, secure: bool) {
    jar(cx, secure).remove((session_cookie_name(secure), ""));
}

fn encode_flow_value(expires_at: i64, value: &str) -> String {
    format!("{expires_at}:{value}")
}

fn decode_flow_value(raw: &str, now_timestamp: i64) -> Option<&str> {
    let (expires_at, value) = raw.split_once(':')?;
    let expires_at = expires_at.parse::<i64>().ok()?;
    (now_timestamp <= expires_at).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::{
        FlowCookie, decode_flow_value, encode_flow_value, flow_cookie_name, session_cookie_name,
    };

    #[test]
    fn flow_cookie_values_expire_server_side() {
        let encoded = encode_flow_value(1_000, "/broadcasts?tab=1");
        assert_eq!(decode_flow_value(&encoded, 999), Some("/broadcasts?tab=1"));
        assert_eq!(
            decode_flow_value(&encoded, 1_000),
            Some("/broadcasts?tab=1")
        );
        assert_eq!(decode_flow_value(&encoded, 1_001), None);
        assert_eq!(decode_flow_value("missing-timestamp", 0), None);
    }

    #[test]
    fn secure_cookies_use_host_prefix() {
        assert_eq!(session_cookie_name(true), "__Host-efg_session");
        assert_eq!(session_cookie_name(false), "efg_session");
        assert_eq!(
            flow_cookie_name(FlowCookie::State, true),
            "__Host-efg_oauth_state"
        );
        assert_eq!(
            flow_cookie_name(FlowCookie::State, false),
            "efg_oauth_state"
        );
    }
}
