use std::{ffi::OsStr, io, path::PathBuf, sync::Arc};

use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{
        Body, HeaderValue, Layer, LayerFuture, Method, Next, Path, StatusCode, header,
        request::{method, uri},
        response::{IntoResponse as _, Response},
    },
};
use url::Url;

use crate::{
    dashboard::DashboardReadStore,
    http::{default_port, normalize_host, percent_decode, request_host, url_host},
};

const INVITE_URL: &str = "https://discord.com/api/oauth2/authorize?client_id=719806770133991434&permissions=275414927360&scope=bot%20applications.commands";
const DISCORD_URL: &str = "https://discord.gg/49UQcJe";

pub struct Site {
    site_host: String,
    site_default_port: u16,
    dash_host: String,
    dash_default_port: u16,
    dash_origin: String,
    dir: PathBuf,
}

impl Site {
    pub fn new(site_url: &Url, dash_url: &Url, dir: PathBuf) -> io::Result<Self> {
        let dir = std::fs::canonicalize(&dir)?;
        Ok(Self {
            site_host: url_host(site_url),
            site_default_port: default_port(site_url),
            dash_host: url_host(dash_url),
            dash_default_port: default_port(dash_url),
            dash_origin: dash_url.origin().ascii_serialization(),
            dir,
        })
    }

    pub fn dash_origin(&self) -> &str {
        &self.dash_origin
    }

    pub fn site_host(&self) -> (&str, u16) {
        (&self.site_host, self.site_default_port)
    }

    async fn respond(&self, cx: &Cx) -> Result<Response> {
        let is_head = *method(cx) == Method::HEAD;
        if !matches!(*method(cx), Method::GET | Method::HEAD) {
            return (
                StatusCode::METHOD_NOT_ALLOWED,
                [(header::ALLOW, HeaderValue::from_static("GET, HEAD"))],
                (),
            )
                .into_response(cx);
        }
        let path = uri(cx).path();
        let segments = path
            .trim_end_matches('/')
            .split('/')
            .skip(1)
            .collect::<Vec<_>>();
        match segments.as_slice() {
            ["invite"] => redirect(
                cx,
                StatusCode::MOVED_PERMANENTLY,
                INVITE_URL,
                "public, max-age=3600",
            ),
            ["discord"] => redirect(
                cx,
                StatusCode::MOVED_PERMANENTLY,
                DISCORD_URL,
                "public, max-age=3600",
            ),
            ["r", destination, game_id] => game(cx, destination, game_id, is_head).await,
            _ => self.file(cx, path, is_head).await,
        }
    }

    async fn file(&self, cx: &Cx, raw_path: &str, is_head: bool) -> Result<Response> {
        let Some(decoded) = percent_decode_path(raw_path) else {
            return self.not_found(cx, is_head).await;
        };
        let mut candidate = self.dir.clone();
        for segment in decoded.split('/').skip(1) {
            if segment.is_empty() {
                continue;
            }
            if segment == "." || segment == ".." || segment.contains('\\') {
                return self.not_found(cx, is_head).await;
            }
            candidate.push(segment);
        }
        match tokio::fs::metadata(&candidate).await {
            Ok(metadata) if metadata.is_dir() => candidate.push("index.html"),
            Ok(_) => {}
            Err(error) if is_not_found(&error) => {}
            Err(error) => return Err(error.into()),
        }
        let file = match tokio::fs::canonicalize(&candidate).await {
            Ok(file) => file,
            Err(error) if is_not_found(&error) => return self.not_found(cx, is_head).await,
            Err(error) => return Err(error.into()),
        };
        if !file.starts_with(&self.dir) {
            return self.not_found(cx, is_head).await;
        }
        let content_type = content_type_for(&file);
        let cache_control = if raw_path.starts_with("/_astro/") {
            "public, max-age=31536000, immutable"
        } else {
            "public, max-age=600"
        };
        if is_head {
            let metadata = match tokio::fs::metadata(&file).await {
                Ok(metadata) => metadata,
                Err(error) if is_not_found(&error) => return self.not_found(cx, is_head).await,
                Err(error) => return Err(error.into()),
            };
            if !metadata.is_file() {
                return self.not_found(cx, is_head).await;
            }
            return (
                [
                    (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
                    (
                        header::CACHE_CONTROL,
                        HeaderValue::from_static(cache_control),
                    ),
                    (
                        header::CONTENT_LENGTH,
                        HeaderValue::from_str(&metadata.len().to_string())?,
                    ),
                ],
                (),
            )
                .into_response(cx);
        }
        let contents = match tokio::fs::read(&file).await {
            Ok(contents) => contents,
            Err(error) if is_not_found(&error) => return self.not_found(cx, is_head).await,
            Err(error) => return Err(error.into()),
        };
        (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static(cache_control),
                ),
            ],
            contents,
        )
            .into_response(cx)
    }

    async fn not_found(&self, cx: &Cx, is_head: bool) -> Result<Response> {
        let candidate = self.dir.join("404.html");
        if let Ok(file) = tokio::fs::canonicalize(&candidate).await
            && file.starts_with(&self.dir)
            && let Ok(metadata) = tokio::fs::metadata(&file).await
            && metadata.is_file()
        {
            if is_head {
                return (
                    StatusCode::NOT_FOUND,
                    [
                        (
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("text/html; charset=utf-8"),
                        ),
                        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                        (
                            header::CONTENT_LENGTH,
                            HeaderValue::from_str(&metadata.len().to_string())?,
                        ),
                    ],
                    (),
                )
                    .into_response(cx);
            }
            if let Ok(contents) = tokio::fs::read(&file).await {
                return (
                    StatusCode::NOT_FOUND,
                    [
                        (
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("text/html; charset=utf-8"),
                        ),
                        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                    ],
                    contents,
                )
                    .into_response(cx);
            }
        }
        (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            (),
        )
            .into_response(cx)
    }
}

impl Layer for Site {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        let host = request_host(cx);
        if host.is_some_and(|host| normalize_host(host, self.site_default_port) == self.site_host) {
            Box::pin(self.respond(cx))
        } else if uri(cx).path() == "/health"
            || host
                .is_some_and(|host| normalize_host(host, self.dash_default_port) == self.dash_host)
        {
            next.run(cx, body)
        } else {
            Box::pin(async move { StatusCode::MISDIRECTED_REQUEST.into_response(cx) })
        }
    }
}

fn content_type_for(file: &std::path::Path) -> &'static str {
    let Some(extension) = file.extension().and_then(OsStr::to_str) else {
        return "application/octet-stream";
    };
    match extension.to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "application/octet-stream",
    }
}

fn percent_decode_path(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let high = crate::http::hex_nibble(bytes[index + 1])?;
            let low = crate::http::hex_nibble(bytes[index + 2])?;
            let decoded_byte = (high << 4) | low;
            if decoded_byte == 0 || decoded_byte == b'/' || decoded_byte == b'\\' {
                return None;
            }
            out.push(decoded_byte);
            index += 3;
        } else if byte == 0 {
            return None;
        } else {
            out.push(byte);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn redirect(
    cx: &Cx,
    status: StatusCode,
    location: &str,
    cache_control: &'static str,
) -> Result<Response> {
    (
        status,
        [
            (header::LOCATION, HeaderValue::from_str(location)?),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static(cache_control),
            ),
        ],
        (),
    )
        .into_response(cx)
}

fn is_not_found(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::InvalidFilename
            | io::ErrorKind::InvalidInput
    )
}

async fn game(cx: &Cx, destination: &str, game_id: &str, is_head: bool) -> Result<Response> {
    let (target, destination) = match destination {
        "web" => ("web", "https://epicgames.com"),
        "app" => ("app", "com.epicgames.launcher://store"),
        _ => return StatusCode::NOT_FOUND.into_response(cx),
    };
    let Some(game_id) = percent_decode(game_id).filter(|id| !id.contains('\0')) else {
        return StatusCode::NOT_FOUND.into_response(cx);
    };
    let store: &Arc<dyn DashboardReadStore> = app_context(cx);
    let Some(path) = store.game_path(&game_id).await? else {
        return StatusCode::NOT_FOUND.into_response(cx);
    };
    if !crate::imports::is_valid_epic_path(&path) {
        return StatusCode::NOT_FOUND.into_response(cx);
    }
    let location = format!("{destination}{path}");
    if HeaderValue::from_str(&location).is_err() {
        return StatusCode::NOT_FOUND.into_response(cx);
    }
    if !is_head {
        crate::metrics::record_game_redirect(target);
    }
    redirect(cx, StatusCode::FOUND, &location, "no-store")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use reqwest::{
        StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE, HOST, LOCATION},
        redirect::Policy,
    };
    use topcoat::router::{Router, route};
    use url::Url;

    use super::Site;
    use crate::{dashboard::DashboardReadStore, test_app::TestApp};

    #[route(GET "/")]
    async fn dash_home() -> topcoat::Result<&'static str> {
        Ok("dash")
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn the_site_domain_serves_the_homepage_and_game_links(pool: sqlx::PgPool) {
        let app = TestApp::start(pool).await;
        app.publish_game(app.free_game("A Game", &[("USD", 2999)]))
            .await;
        let game_id: String = sqlx::query_scalar("SELECT id FROM games")
            .fetch_one(&app.pool)
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let site = Site::new(
            &Url::parse("https://epicfreegames.net").unwrap(),
            &Url::parse(&origin).unwrap(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/site").into(),
        )
        .unwrap();
        let router = Router::builder()
            .app_context(Arc::new(app.data.clone()) as Arc<dyn DashboardReadStore>)
            .layer(site)
            .route(dash_home)
            .build();
        let server = tokio::spawn(async move { topcoat::serve(listener, router).await.unwrap() });
        let http = reqwest::Client::builder()
            .redirect(Policy::none())
            .build()
            .unwrap();
        let get = |path: &str| {
            http.get(format!("{origin}{path}"))
                .header(HOST, "epicfreegames.net")
                .send()
        };

        let dash = http.get(&origin).send().await.unwrap();
        assert_eq!(dash.text().await.unwrap(), "dash");

        let unknown = http
            .get(&origin)
            .header(HOST, "unknown.example")
            .send()
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::MISDIRECTED_REQUEST);

        let mixed_case = http
            .get(&origin)
            .header(HOST, "EpicFreeGames.NET:443")
            .send()
            .await
            .unwrap();
        assert_eq!(mixed_case.status(), StatusCode::OK);
        assert_eq!(mixed_case.text().await.unwrap(), "home\n");

        let home = get("/").await.unwrap();
        assert_eq!(home.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(home.text().await.unwrap(), "home\n");
        let faq = get("/faq").await.unwrap();
        assert_eq!(faq.text().await.unwrap(), "faq\n");
        let style = get("/_astro/style.css").await.unwrap();
        assert_eq!(style.headers()[CONTENT_TYPE], "text/css; charset=utf-8");
        assert_eq!(
            style.headers()[CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );

        let web = get(&format!("/r/web/{game_id}")).await.unwrap();
        assert_eq!(web.status(), StatusCode::FOUND);
        assert_eq!(web.headers()[LOCATION], "https://epicgames.com/p/a-game");
        let launcher = get(&format!("/r/app/{game_id}")).await.unwrap();
        assert_eq!(
            launcher.headers()[LOCATION],
            "com.epicgames.launcher://store/p/a-game"
        );
        let discord = get("/discord/").await.unwrap();
        assert_eq!(discord.status(), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(discord.headers()[LOCATION], "https://discord.gg/49UQcJe");

        let overlong = format!("/{}", "a".repeat(300));
        for path in [
            "/missing",
            "/r/web/unknown",
            "/r/web/foo%00bar",
            &overlong,
            &format!("/r/other/{game_id}"),
        ] {
            assert_eq!(get(path).await.unwrap().status(), StatusCode::NOT_FOUND);
        }

        assert_eq!(super::percent_decode_path("/%C3%A9").as_deref(), Some("/é"));
        assert_eq!(super::percent_decode_path("/%é"), None);

        sqlx::query("UPDATE games SET path = '@evil.example/phish' WHERE id = $1")
            .bind(&game_id)
            .execute(&app.pool)
            .await
            .unwrap();
        assert_eq!(
            get(&format!("/r/web/{game_id}")).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );

        server.abort();
    }
}
