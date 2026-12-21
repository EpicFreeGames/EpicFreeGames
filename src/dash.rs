use std::sync::Arc;

use topcoat::{
    Result,
    asset::{AssetBundle, RouterBuilderAssetExt},
    context::{Cx, app_context},
    cookie::Key,
    router::{Router, RouterBuilder, route},
};

use crate::{
    auth::{self, DashboardSessionStore},
    broadcast::BroadcastStore,
    broadcasts,
    config::Environment,
    dashboard::DashboardReadStore,
    game_review::GameReviewStore,
    games,
    health::HealthCheckStore,
    http,
    push::{AdminNotificationStore, Push, PushSubscriptionStore},
    push_routes,
    site::Site,
    support,
};

pub fn router<S>(
    store: S,
    auth: Arc<auth::Auth>,
    push: Arc<Push>,
    cookie_key: Key,
    site: Site,
    env: Environment,
    exports_otlp: bool,
) -> std::io::Result<Router>
where
    S: DashboardReadStore
        + DashboardSessionStore
        + GameReviewStore
        + BroadcastStore
        + PushSubscriptionStore
        + AdminNotificationStore
        + HealthCheckStore
        + 'static,
{
    let dash_origin = site.dash_origin().to_owned();
    let (site_host, site_default_port) = site.site_host();
    let site_host = (site_host.to_owned(), site_default_port);
    let store = Arc::new(store);
    let builder = Router::builder()
        .app_context(Arc::clone(&store) as Arc<dyn DashboardReadStore>)
        .app_context(Arc::clone(&store) as Arc<dyn DashboardSessionStore>)
        .app_context(Arc::clone(&store) as Arc<dyn GameReviewStore>)
        .app_context(Arc::clone(&store) as Arc<dyn BroadcastStore>)
        .app_context(Arc::clone(&store) as Arc<dyn PushSubscriptionStore>)
        .app_context(Arc::clone(&store) as Arc<dyn AdminNotificationStore>)
        .app_context(store as Arc<dyn HealthCheckStore>)
        .app_context(auth)
        .app_context(push)
        .app_context(cookie_key)
        .assets(AssetBundle::load()?);
    Ok(register(builder, site, dash_origin, site_host, env, exports_otlp).build())
}

fn register(
    builder: RouterBuilder,
    site: Site,
    dash_origin: String,
    site_host: (String, u16),
    env: Environment,
    exports_otlp: bool,
) -> RouterBuilder {
    let builder = auth::routes::register(builder);
    let builder = push_routes::register(builder);
    let builder = games::register(builder);
    let builder = support::register(builder);
    let builder = broadcasts::register(builder).route(health);
    http::register_dashboard(
        builder,
        Some(site),
        dash_origin,
        site_host,
        env,
        exports_otlp,
    )
}

#[route(GET "/health")]
async fn health(cx: &Cx) -> Result<&'static str> {
    let store: &Arc<dyn HealthCheckStore> = app_context(cx);
    store.health_check().await?;
    Ok("ok")
}
