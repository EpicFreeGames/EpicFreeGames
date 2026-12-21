use std::sync::Arc;

use crate::{
    clock::Clock,
    http,
    imports::{self, Game, Import as GameImport, ImportError, ImportStore, Price},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{
        Body, Router, StatusCode,
        content::Json,
        error::{bad_request, unauthorized},
        header,
        request::headers,
        route,
    },
};

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

struct Ingest {
    store: Arc<dyn ImportStore>,
    token_hash: [u8; 32],
    clock: Clock,
}

#[derive(Deserialize)]
struct ImportRequest {
    games: Vec<ImportGame>,
}

#[derive(Deserialize)]
struct ImportGame {
    name: String,
    display_name: String,
    image_url: String,
    path: String,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    prices: Vec<ImportPrice>,
}

#[derive(Deserialize)]
struct ImportPrice {
    currency: String,
    amount_minor: i64,
}

#[derive(Serialize)]
struct ImportResponse {
    created: usize,
    changed: usize,
    unchanged: usize,
}

pub fn router(
    store: impl ImportStore + 'static,
    token: &str,
    clock: Clock,
    exports_otlp: bool,
) -> Router {
    let token_hash = Sha256::digest(token.as_bytes()).into();
    let builder = Router::builder().app_context(Ingest {
        store: Arc::new(store),
        token_hash,
        clock,
    });
    http::register_api(builder, true, exports_otlp)
        .route(import)
        .build()
}

#[route(POST "/v1/imports/epic-games")]
#[tracing::instrument(name = "ingest::epic_games", level = "info", skip_all)]
async fn import(cx: &Cx, body: Body) -> Result<(StatusCode, Json<ImportResponse>)> {
    require_token(cx)?;
    require_json(cx)?;
    let bytes = http::read_body(body, MAX_BODY_BYTES).await?;
    let Json(request) = Json::<ImportRequest>::from_bytes(&bytes)?;
    let summary = match imports::import_games(ingest(cx).store.as_ref(), request.into()).await {
        Ok(summary) => summary,
        Err(ImportError::Invalid(error)) => return Err(bad_request(error.to_string()).into()),
        Err(ImportError::Store(error)) => return Err(error.into()),
    };
    crate::metrics::record_scraper_import(
        summary.created as u64,
        summary.changed as u64,
        summary.unchanged as u64,
        ingest(cx).clock.utc().timestamp() as f64,
    );

    Ok((
        StatusCode::OK,
        Json(ImportResponse {
            created: summary.created,
            changed: summary.changed,
            unchanged: summary.unchanged,
        }),
    ))
}

fn require_token(cx: &Cx) -> Result<()> {
    let token = headers(cx)
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| !value.is_empty())
        .ok_or_else(unauthorized)?;
    let token_hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let expected = &ingest(cx).token_hash;
    let diff = token_hash
        .iter()
        .zip(expected.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return Err(unauthorized().into());
    }
    Ok(())
}

fn require_json(cx: &Cx) -> Result<()> {
    let is_json = headers(cx)
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
    if !is_json {
        return Err(bad_request("expected request with `Content-Type: application/json`").into());
    }
    Ok(())
}

impl From<ImportRequest> for GameImport {
    fn from(request: ImportRequest) -> Self {
        Self {
            games: request
                .games
                .into_iter()
                .map(|game| Game {
                    name: game.name,
                    display_name: game.display_name,
                    image_url: game.image_url,
                    path: game.path,
                    starts_at: game.starts_at,
                    ends_at: game.ends_at,
                    prices: game
                        .prices
                        .into_iter()
                        .map(|price| Price {
                            currency_code: price.currency,
                            amount_minor: price.amount_minor,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

fn ingest(cx: &Cx) -> &Ingest {
    app_context(cx)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::router;
    use crate::{data::Data, push::AdminNotificationStore};

    const TOKEN: &str = "epicfreegames-test-ingest-token-123";

    #[sqlx::test(migrations = "./migrations")]
    async fn import_is_atomic_and_reports_created_changed_and_unchanged(pool: sqlx::PgPool) {
        let data = Data::from_pool(pool);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn({
            let data = data.clone();
            async move {
                let clock = data.clock().clone();
                topcoat::serve(listener, router(data, TOKEN, clock, false))
                    .await
                    .unwrap();
            }
        });
        let endpoint = format!("http://{address}/v1/imports/epic-games");
        let client = reqwest::Client::new();
        let games = vec![
            game("game-a", "Game A", json!([price("USD", 2999)])),
            game("game-b", "Game B", json!([price("USD", 999)])),
        ];

        let response = client
            .post(&endpoint)
            .bearer_auth("wrong-token")
            .json(&json!({ "games": games.clone() }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);

        let mut invalid_games = games.clone();
        invalid_games[1]["ends_at"] = json!("2034-01-01T00:00:00Z");
        let response = import(&client, &endpoint, invalid_games).await;
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);

        let duplicate = vec![games[0].clone(), games[0].clone()];
        let response = import(&client, &endpoint, duplicate).await;
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);

        for bad_path in ["@evil.example/foo", "/p/foo\\bar"] {
            let mut unsafe_path = games[0].clone();
            unsafe_path["path"] = json!(bad_path);
            let response = import(&client, &endpoint, vec![unsafe_path]).await;
            assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        }

        let response = import(&client, &endpoint, games.clone()).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap(), counts(2, 0, 0));

        let notification = data
            .claim_admin_notification("test-worker")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notification.title, "New Epic games need review");
        assert_eq!(notification.body, "2 new games imported");
        assert!(notification.path.starts_with("/?import="));
        assert!(
            data.complete_admin_notification(&notification.id, "test-worker", None)
                .await
                .unwrap()
        );

        let response = import(&client, &endpoint, games.clone()).await;
        assert_eq!(response.json::<Value>().await.unwrap(), counts(0, 0, 2));

        let changed = vec![
            game("game-a", "Game A", json!([price("EUR", 2499)])),
            games[1].clone(),
        ];
        let response = import(&client, &endpoint, changed).await;
        assert_eq!(response.json::<Value>().await.unwrap(), counts(0, 1, 1));

        let with_all_prices = vec![
            game(
                "game-a",
                "Game A",
                json!([price("USD", 2999), price("EUR", 2499)]),
            ),
            games[1].clone(),
        ];
        let response = import(&client, &endpoint, with_all_prices).await;
        assert_eq!(response.json::<Value>().await.unwrap(), counts(0, 0, 2));
        assert!(
            data.claim_admin_notification("test-worker")
                .await
                .unwrap()
                .is_none()
        );

        server.abort();
    }

    async fn import(
        client: &reqwest::Client,
        endpoint: &str,
        games: Vec<Value>,
    ) -> reqwest::Response {
        client
            .post(endpoint)
            .bearer_auth(TOKEN)
            .json(&json!({ "games": games }))
            .send()
            .await
            .unwrap()
    }

    fn game(name: &str, display_name: &str, prices: Value) -> Value {
        json!({
            "name": name,
            "display_name": display_name,
            "image_url": format!("https://images.example/{name}.jpg"),
            "path": format!("/p/{name}"),
            "starts_at": "2035-01-01T00:00:00Z",
            "ends_at": "2035-01-08T00:00:00Z",
            "prices": prices,
        })
    }

    fn price(currency: &str, amount_minor: i64) -> Value {
        json!({
            "currency": currency,
            "amount_minor": amount_minor,
        })
    }

    fn counts(created: usize, changed: usize, unchanged: usize) -> Value {
        json!({
            "created": created,
            "changed": changed,
            "unchanged": unchanged,
        })
    }
}
