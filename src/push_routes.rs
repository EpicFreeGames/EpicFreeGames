use std::sync::Arc;

use crate::{
    auth,
    push::{
        self, AdminNotificationStore, PushSubscription, PushSubscriptionError,
        PushSubscriptionStore,
    },
};
use serde::{Deserialize, Serialize};
use topcoat::{
    Result,
    context::{Cx, app_context},
    router::{Body, RouterBuilder, content::Json, error::bad_request, route},
};

const MAX_PUSH_BODY_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
struct SubscribeInput {
    endpoint: String,
    p256dh: String,
    auth: String,
}

#[derive(Deserialize)]
struct UnsubscribeInput {
    endpoint: String,
}

#[derive(Serialize)]
struct OkResponse {
    ok: bool,
}

#[derive(Serialize)]
struct QueuedResponse {
    id: String,
}

pub fn register(builder: RouterBuilder) -> RouterBuilder {
    builder
        .route(subscribe)
        .route(unsubscribe)
        .route(test_notification)
        .route(service_worker)
        .route(manifest)
        .route(icon_192)
        .route(icon_512)
}

#[route(POST "/push/subscribe")]
#[tracing::instrument(name = "push_routes::subscribe", level = "info", skip_all)]
async fn subscribe(cx: &Cx, body: Body) -> Result<Json<OkResponse>> {
    let user = auth::require_admin_api(cx).await?;
    let bytes = crate::http::read_body(body, MAX_PUSH_BODY_BYTES).await?;
    let Json(input) = Json::<SubscribeInput>::from_bytes(&bytes)?;
    let subscription = PushSubscription {
        discord_user_id: user.discord_user_id().to_owned(),
        endpoint: input.endpoint,
        p256dh: input.p256dh,
        auth: input.auth,
    };
    match push::subscribe(subscription_store(cx), subscription).await {
        Ok(()) => {}
        Err(PushSubscriptionError::Invalid(error)) => {
            return Err(bad_request(error.to_string()).into());
        }
        Err(error) => return Err(error.into()),
    }

    Ok(Json(OkResponse { ok: true }))
}

#[route(POST "/push/unsubscribe")]
#[tracing::instrument(name = "push_routes::unsubscribe", level = "info", skip_all)]
async fn unsubscribe(cx: &Cx, body: Body) -> Result<Json<OkResponse>> {
    auth::require_admin_api(cx).await?;
    let bytes = crate::http::read_body(body, MAX_PUSH_BODY_BYTES).await?;
    let Json(input) = Json::<UnsubscribeInput>::from_bytes(&bytes)?;
    match push::unsubscribe(subscription_store(cx), &input.endpoint).await {
        Ok(()) => {}
        Err(PushSubscriptionError::Invalid(error)) => {
            return Err(bad_request(error.to_string()).into());
        }
        Err(error) => return Err(error.into()),
    }

    Ok(Json(OkResponse { ok: true }))
}

#[route(POST "/push/test")]
#[tracing::instrument(name = "push_routes::test_notification", level = "info", skip_all)]
async fn test_notification(cx: &Cx) -> Result<(topcoat::router::StatusCode, Json<QueuedResponse>)> {
    auth::require_admin_api(cx).await?;
    let id = push::queue_test_notification(notification_store(cx)).await?;

    Ok((
        topcoat::router::StatusCode::ACCEPTED,
        Json(QueuedResponse { id }),
    ))
}

#[route(GET "/sw.js")]
async fn service_worker() -> Result<(
    [(topcoat::router::HeaderName, topcoat::router::HeaderValue); 2],
    &'static [u8],
)> {
    Ok((
        [
            (
                topcoat::router::header::CONTENT_TYPE,
                topcoat::router::HeaderValue::from_static("text/javascript; charset=utf-8"),
            ),
            (
                topcoat::router::header::CACHE_CONTROL,
                topcoat::router::HeaderValue::from_static("no-cache"),
            ),
        ],
        include_bytes!("../assets/sw.js"),
    ))
}

#[route(GET "/manifest.webmanifest")]
async fn manifest() -> Result<(
    [(topcoat::router::HeaderName, topcoat::router::HeaderValue); 2],
    &'static [u8],
)> {
    Ok((
        [
            (
                topcoat::router::header::CONTENT_TYPE,
                topcoat::router::HeaderValue::from_static(
                    "application/manifest+json; charset=utf-8",
                ),
            ),
            (
                topcoat::router::header::CACHE_CONTROL,
                topcoat::router::HeaderValue::from_static("no-cache"),
            ),
        ],
        include_bytes!("../assets/manifest.webmanifest"),
    ))
}

#[route(GET "/icon-192.png")]
async fn icon_192() -> Result<(
    [(topcoat::router::HeaderName, topcoat::router::HeaderValue); 2],
    &'static [u8],
)> {
    Ok(image(include_bytes!("../assets/icon-192.png")))
}

#[route(GET "/icon-512.png")]
async fn icon_512() -> Result<(
    [(topcoat::router::HeaderName, topcoat::router::HeaderValue); 2],
    &'static [u8],
)> {
    Ok(image(include_bytes!("../assets/icon-512.png")))
}

fn image(
    bytes: &'static [u8],
) -> (
    [(topcoat::router::HeaderName, topcoat::router::HeaderValue); 2],
    &'static [u8],
) {
    (
        [
            (
                topcoat::router::header::CONTENT_TYPE,
                topcoat::router::HeaderValue::from_static("image/png"),
            ),
            (
                topcoat::router::header::CACHE_CONTROL,
                topcoat::router::HeaderValue::from_static("public, max-age=86400"),
            ),
        ],
        bytes,
    )
}

fn subscription_store(cx: &Cx) -> &dyn PushSubscriptionStore {
    app_context::<Arc<dyn PushSubscriptionStore>>(cx).as_ref()
}

fn notification_store(cx: &Cx) -> &dyn AdminNotificationStore {
    app_context::<Arc<dyn AdminNotificationStore>>(cx).as_ref()
}
