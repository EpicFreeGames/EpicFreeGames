use opentelemetry::{
    propagation::{Extractor, TextMapPropagator as _},
    trace::Status,
};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use topcoat::{
    Result,
    context::Cx,
    router::{
        Body, HeaderMap, HeaderValue, Layer, LayerFuture, Method, Next, OriginPolicy, Path,
        RouterBuilder, StatusCode,
        error::forbidden,
        header,
        request::{headers, method, uri},
        response::IntoResponse as _,
        to_bytes, try_endpoint,
    },
};
use tracing::Instrument as _;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;
use url::Url;
use uuid::Uuid;

use crate::config::Environment;

const PROD_DASHBOARD_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' https:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";
const NOTPROD_DASHBOARD_CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self'; img-src 'self' https:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

pub fn register_dashboard(
    builder: RouterBuilder,
    site: Option<crate::site::Site>,
    dash_origin: String,
    site_host: (String, u16),
    env: Environment,
    exports_otlp: bool,
) -> RouterBuilder {
    let builder = builder
        .origin_policy(OriginPolicy::dangerous_disable())
        .layer(SameOriginRequests { dash_origin });
    let builder = match site {
        Some(site) => builder.layer(site),
        None => builder,
    };
    builder.layer(RequestTracing {
        exports_otlp,
        trust_traceparent: false,
        security: SecurityPolicy::Dashboard { site_host, env },
    })
}

pub async fn read_body(body: Body, max_bytes: usize) -> Result<Vec<u8>> {
    Ok(to_bytes(body, max_bytes).await?.to_vec())
}

pub fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let high = hex_nibble(bytes[index + 1])?;
            let low = hex_nibble(bytes[index + 2])?;
            output.push((high << 4) | low);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

pub(crate) fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn register_api(
    builder: RouterBuilder,
    trust_traceparent: bool,
    exports_otlp: bool,
) -> RouterBuilder {
    builder
        .origin_policy(OriginPolicy::dangerous_disable())
        .layer(RequestTracing {
            exports_otlp,
            trust_traceparent,
            security: SecurityPolicy::Api,
        })
}

pub fn request_host(cx: &Cx) -> Option<&str> {
    headers(cx)
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| uri(cx).authority().map(|authority| authority.as_str()))
}

pub fn normalize_host(host: &str, default_port: u16) -> String {
    let lower = host.trim().to_ascii_lowercase();
    let suffix = format!(":{default_port}");
    lower.strip_suffix(&suffix).unwrap_or(&lower).to_owned()
}

pub fn url_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    }
}

pub fn default_port(url: &Url) -> u16 {
    if url.scheme() == "https" { 443 } else { 80 }
}

enum SecurityPolicy {
    Dashboard {
        site_host: (String, u16),
        env: Environment,
    },
    Api,
}

struct RequestTracing {
    exports_otlp: bool,
    trust_traceparent: bool,
    security: SecurityPolicy,
}

struct RequestSpan(tracing::Span);

struct SameOriginRequests {
    dash_origin: String,
}

struct HeaderExtractor<'a>(&'a HeaderMap);

impl Extractor for HeaderExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|value| value.to_str().ok())
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(|name| name.as_str()).collect()
    }
}

pub fn record_user(cx: &Cx, discord_user_id: &str) {
    if let Some(span) = topcoat::context::try_request_context::<RequestSpan>(cx) {
        span.0.record("enduser.id", discord_user_id);
    }
}

impl Layer for SameOriginRequests {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        if origin_allowed(cx, &self.dash_origin) {
            next.run(cx, body)
        } else {
            let req_headers = headers(cx);
            tracing::warn!(
                sec_fetch_site = ?req_headers.get("sec-fetch-site"),
                origin = ?req_headers.get(header::ORIGIN),
                has_referer = req_headers.contains_key(header::REFERER),
                expected_origin = %self.dash_origin,
                "blocked cross-origin dashboard request"
            );
            Box::pin(async { Err(forbidden().into()) })
        }
    }
}

fn origin_allowed(cx: &Cx, dash_origin: &str) -> bool {
    if matches!(*method(cx), Method::GET | Method::HEAD | Method::OPTIONS) {
        return true;
    }

    let headers = headers(cx);
    if let Some(site) = headers.get("sec-fetch-site") {
        let Ok(site) = site.to_str() else {
            return false;
        };
        if site != "same-origin" {
            return false;
        }
        if let Some(origin) = headers.get(header::ORIGIN) {
            let Ok(origin) = origin.to_str() else {
                return false;
            };
            return origin.eq_ignore_ascii_case(dash_origin) || origin.eq_ignore_ascii_case("null");
        }
        return true;
    }

    if let Some(origin) = headers.get(header::ORIGIN) {
        let Ok(origin) = origin.to_str() else {
            return false;
        };
        return origin.eq_ignore_ascii_case(dash_origin);
    }

    if let Some(referer) = headers.get(header::REFERER) {
        let Ok(referer) = referer.to_str() else {
            return false;
        };
        return Url::parse(referer).ok().is_some_and(|url| {
            url.origin()
                .ascii_serialization()
                .eq_ignore_ascii_case(dash_origin)
        });
    }

    false
}

fn external_request_id(cx: &Cx) -> Option<&str> {
    let value = headers(cx).get("x-request-id")?;
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 128
        || !bytes.iter().all(|byte| matches!(byte, 0x21..=0x7e))
    {
        return None;
    }
    value.to_str().ok()
}

fn is_dashboard_non_html_path(path: &str) -> bool {
    path == "/health"
        || path == "/sw.js"
        || path == "/manifest.webmanifest"
        || path == "/icon-192.png"
        || path == "/icon-512.png"
        || path.starts_with("/assets/")
        || path.starts_with("/push/")
}

fn site_route_label(path: &str) -> &'static str {
    let segments = path
        .trim_end_matches('/')
        .split('/')
        .skip(1)
        .collect::<Vec<_>>();
    match segments.as_slice() {
        ["invite"] => "/invite",
        ["discord"] => "/discord",
        ["r", _, _] => "/r/{destination}/{game}",
        _ => "site_static",
    }
}

fn apply_security_headers(cx: &Cx, policy: &SecurityPolicy, response_headers: &mut HeaderMap) {
    response_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if !response_headers.contains_key(header::CACHE_CONTROL) {
        response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    match policy {
        SecurityPolicy::Dashboard {
            site_host: (site_host, default_port),
            env,
        } => {
            let is_site = request_host(cx)
                .is_some_and(|host| normalize_host(host, *default_port) == *site_host);
            if is_site {
                response_headers.insert(
                    header::REFERRER_POLICY,
                    HeaderValue::from_static("strict-origin-when-cross-origin"),
                );
            } else {
                response_headers.insert(
                    header::REFERRER_POLICY,
                    HeaderValue::from_static("same-origin"),
                );
                if !is_dashboard_non_html_path(uri(cx).path()) {
                    let csp = match env {
                        Environment::Prod => PROD_DASHBOARD_CSP,
                        Environment::NotProd => NOTPROD_DASHBOARD_CSP,
                    };
                    response_headers.insert(
                        header::CONTENT_SECURITY_POLICY,
                        HeaderValue::from_static(csp),
                    );
                    response_headers
                        .insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
                    if !response_headers.contains_key(header::VARY) {
                        response_headers.insert(
                            header::VARY,
                            HeaderValue::from_static("hx-request, hx-history-restore-request"),
                        );
                    }
                }
            }
        }
        SecurityPolicy::Api => {
            response_headers.insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
        }
    }
}

impl Layer for RequestTracing {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        let request_id = if self.trust_traceparent {
            external_request_id(cx)
                .map(str::to_owned)
                .unwrap_or_else(|| Uuid::now_v7().to_string())
        } else {
            Uuid::now_v7().to_string()
        };
        let method = method(cx).clone();
        let path = uri(cx).path().to_owned();
        let is_site = match &self.security {
            SecurityPolicy::Dashboard {
                site_host: (site_host, default_port),
                ..
            } => request_host(cx)
                .is_some_and(|host| normalize_host(host, *default_port) == *site_host),
            SecurityPolicy::Api => false,
        };
        let route = if is_site {
            Some(site_route_label(&path).to_owned())
        } else {
            try_endpoint(cx).map(|endpoint| {
                let path = endpoint.path();
                if path.is_empty() {
                    "/".to_owned()
                } else {
                    path.to_string()
                }
            })
        };

        let exports_otlp = self.exports_otlp;
        let otel_name = if exports_otlp {
            route.as_ref().map(|route| format!("{method} {route}"))
        } else {
            None
        };
        let span = tracing::info_span!(
            "http_request",
            request_id = %request_id,
            http.request.method = %method,
            url.path = %path,
            http.route = route,
            enduser.id = tracing::field::Empty,
            otel.name = otel_name,
            otel.kind = exports_otlp.then_some("server"),
            http.response.status_code = tracing::field::Empty,
        );
        if exports_otlp && self.trust_traceparent {
            let parent = TraceContextPropagator::new().extract(&HeaderExtractor(headers(cx)));
            if let Err(error) = span.set_parent(parent) {
                tracing::warn!(?error, "failed to set HTTP trace parent");
            }
        }

        let cx = cx.with(RequestSpan(span.clone()));
        Box::pin(
            async move {
                let result = next.run(&cx, body).await;

                let error = result.as_ref().err().map(|error| format!("{error:#}"));
                let mut response = result.into_response(&cx)?;
                let status = response.status();
                let span = tracing::Span::current();
                span.record("http.response.status_code", i64::from(status.as_u16()));
                if exports_otlp && status.is_server_error() {
                    span.set_status(Status::error(format!("HTTP {status}")));
                }

                if status.is_server_error() {
                    tracing::error!(
                        status = status.as_u16(),
                        error = error
                            .as_deref()
                            .map_or("response returned no error", |error| error),
                        "request failed"
                    );
                } else if matches!(
                    status,
                    StatusCode::NOT_FOUND
                        | StatusCode::METHOD_NOT_ALLOWED
                        | StatusCode::MISDIRECTED_REQUEST
                ) {
                    tracing::debug!(status = status.as_u16(), "request rejected");
                } else if status.is_client_error() {
                    tracing::warn!(status = status.as_u16(), "request rejected");
                }

                apply_security_headers(&cx, &self.security, response.headers_mut());
                if let Ok(value) = request_id.parse() {
                    response.headers_mut().insert("x-request-id", value);
                }
                Ok(response)
            }
            .instrument(span),
        )
    }
}

#[cfg(test)]
mod tests {
    use topcoat::{
        Result,
        context::Cx,
        router::{Router, route},
    };

    use super::{PROD_DASHBOARD_CSP, register_dashboard};
    use crate::config::Environment;

    #[route(GET "/ok")]
    async fn ok_route(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }

    #[route(POST "/mutate")]
    async fn mutate_route(_cx: &Cx) -> Result<&'static str> {
        Ok("mutated")
    }

    async fn start_dashboard_test_server() -> (String, tokio::task::JoinHandle<()>) {
        let router = register_dashboard(
            Router::builder(),
            None,
            "https://dash.example.com".to_owned(),
            ("epicfreegames.net".to_owned(), 443),
            Environment::Prod,
            false,
        )
        .route(ok_route)
        .route(mutate_route)
        .build();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            topcoat::serve(listener, router).await.unwrap();
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn dashboard_and_error_responses_include_security_headers_and_csrf_checks() {
        let (base, handle) = start_dashboard_test_server().await;
        let client = reqwest::Client::new();

        let ok = client
            .get(format!("{base}/ok"))
            .header("host", "dash.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), reqwest::StatusCode::OK);
        assert_eq!(ok.headers()["x-content-type-options"], "nosniff");
        assert_eq!(ok.headers()["x-frame-options"], "DENY");
        assert_eq!(ok.headers()["content-security-policy"], PROD_DASHBOARD_CSP);
        assert_eq!(ok.headers()["referrer-policy"], "same-origin");
        assert_eq!(
            ok.headers()["vary"],
            "hx-request, hx-history-restore-request"
        );

        let site_ok = client
            .get(format!("{base}/ok"))
            .header("host", "epicfreegames.net:443")
            .send()
            .await
            .unwrap();
        assert_eq!(site_ok.headers()["x-content-type-options"], "nosniff");
        assert_eq!(
            site_ok.headers()["referrer-policy"],
            "strict-origin-when-cross-origin"
        );
        assert!(site_ok.headers().get("vary").is_none());

        let cross_origin = client
            .post(format!("{base}/mutate"))
            .header("origin", "https://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(cross_origin.status(), reqwest::StatusCode::FORBIDDEN);
        assert_eq!(cross_origin.headers()["x-content-type-options"], "nosniff");
        assert_eq!(cross_origin.headers()["x-frame-options"], "DENY");

        let scheme_mismatch = client
            .post(format!("{base}/mutate"))
            .header("origin", "http://dash.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(scheme_mismatch.status(), reqwest::StatusCode::FORBIDDEN);

        let fetch_site_with_wrong_origin = client
            .post(format!("{base}/mutate"))
            .header("sec-fetch-site", "same-origin")
            .header("origin", "http://dash.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(
            fetch_site_with_wrong_origin.status(),
            reqwest::StatusCode::FORBIDDEN
        );

        let fetch_site_none = client
            .post(format!("{base}/mutate"))
            .header("sec-fetch-site", "none")
            .send()
            .await
            .unwrap();
        assert_eq!(fetch_site_none.status(), reqwest::StatusCode::FORBIDDEN);

        let no_origin_without_cookie = client.post(format!("{base}/mutate")).send().await.unwrap();
        assert_eq!(
            no_origin_without_cookie.status(),
            reqwest::StatusCode::FORBIDDEN
        );

        let cookie_without_origin = client
            .post(format!("{base}/mutate"))
            .header("cookie", "session=abc")
            .send()
            .await
            .unwrap();
        assert_eq!(
            cookie_without_origin.status(),
            reqwest::StatusCode::FORBIDDEN
        );

        let same_origin_allowed = client
            .post(format!("{base}/mutate"))
            .header("sec-fetch-site", "same-origin")
            .header("origin", "https://dash.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(same_origin_allowed.status(), reqwest::StatusCode::OK);

        let same_origin_null_allowed = client
            .post(format!("{base}/mutate"))
            .header("sec-fetch-site", "same-origin")
            .header("origin", "null")
            .send()
            .await
            .unwrap();
        assert_eq!(same_origin_null_allowed.status(), reqwest::StatusCode::OK);

        let referer_allowed = client
            .post(format!("{base}/mutate"))
            .header("cookie", "session=abc")
            .header("referer", "https://dash.example.com/broadcasts")
            .send()
            .await
            .unwrap();
        assert_eq!(referer_allowed.status(), reqwest::StatusCode::OK);

        let missing = client
            .get(format!("{base}/does-not-exist"))
            .header("host", "dash.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
        assert_eq!(missing.headers()["x-content-type-options"], "nosniff");

        handle.abort();
    }
}
