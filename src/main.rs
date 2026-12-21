mod app;
mod auth;
mod broadcast;
mod broadcasts;
mod cli;
mod clock;
mod config;
mod dash;
mod dashboard;
mod data;
mod delivery;
pub mod discord;
mod game_review;
mod games;
mod health;
mod http;
mod imports;
mod ingest;
mod interactions;
mod legacy_sender;
mod metrics;
mod money;
mod push;
mod push_routes;
mod site;
mod support;
mod telemetry;
mod webhook_sender;

#[cfg(test)]
#[path = "../tests/storage_contracts/mod.rs"]
mod storage_contract_tests;

#[cfg(test)]
#[path = "../tests/delivery_workers/mod.rs"]
mod delivery_worker_tests;

#[cfg(test)]
#[path = "../tests/discord_guard/mod.rs"]
mod discord_guard_tests;

#[cfg(test)]
#[path = "../tests/app/mod.rs"]
mod test_app;

#[cfg(test)]
#[path = "../tests/interactions/mod.rs"]
mod interaction_tests;

use std::sync::Arc;

use clap::Parser as _;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use topcoat::cookie::Key;

use crate::{
    cli::{Cli, Command, Role, resolve_roles},
    clock::Clock,
    config::{CommandRegistrationConfig, DiscordHandlerConfig, WebConfig},
    data::Data,
    telemetry::{Telemetry, TelemetryError},
};

type Result<T> = std::result::Result<T, MainError>;

#[derive(Debug, Error)]
enum MainError {
    #[error(transparent)]
    Telemetry(#[from] TelemetryError),
    #[error("{0}")]
    Command(String),
    #[error("could not register Discord commands: {0}")]
    CommandRegistration(String),
    #[error("stopped immediately after receiving a second shutdown signal")]
    ForcedShutdown,
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    #[error(transparent)]
    Database(#[from] data::DataConnectError),
    #[error(transparent)]
    Migration(#[from] data::DataMigrationError),
    #[error(transparent)]
    Session(#[from] auth::DashboardSessionStoreError),
    #[error(transparent)]
    OAuth(#[from] auth::OAuthError),
    #[error(transparent)]
    Push(#[from] push::PushConfigError),
    #[error("I/O failed")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    WebhookSender(#[from] webhook_sender::WebhookSenderError),
    #[error("DISCORD_BOT_TOKEN cannot be used as an HTTP header")]
    InvalidBotToken(#[source] reqwest::header::InvalidHeaderValue),
    #[error(transparent)]
    LegacySender(#[from] legacy_sender::LegacySenderError),
    #[error(transparent)]
    DiscordGuard(#[from] discord::guard::GuardStoreError),
}

#[tokio::main]
async fn main() -> Result<()> {
    let telemetry = Telemetry::start()?;
    let result = main_inner(telemetry.exports_otlp()).await;
    if let Err(error) = &result {
        tracing::error!(?error, "EpicFreeGames stopped");
    }
    if !matches!(result, Err(MainError::ForcedShutdown)) {
        telemetry.shutdown().await;
    }
    result
}

async fn main_inner(exports_otlp: bool) -> Result<()> {
    let command = Cli::parse()
        .command
        .unwrap_or(Command::Run { roles: Vec::new() });

    match command {
        Command::Run { roles } => {
            let roles = resolve_roles(&roles).map_err(MainError::Command)?;
            run(&roles, exports_otlp).await
        }
        Command::Migrate => migrate().await,
        Command::RegisterCommands => register_commands().await,
    }
}

async fn run(roles: &[Role], exports_otlp: bool) -> Result<()> {
    let has_web = roles.contains(&Role::Web);
    let has_discord_handler = roles.contains(&Role::DiscordHandler);
    let has_webhook_sender = roles.contains(&Role::WebhookSender);

    let database_url = config::database_url()?;
    let max_connections = config::database_max_connections()?;
    let web_config = if has_web {
        Some(WebConfig::from_env()?)
    } else {
        None
    };
    let discord_config = if has_discord_handler {
        Some(DiscordHandlerConfig::from_env()?)
    } else {
        None
    };
    let data = Data::connect(&database_url, max_connections, Clock::System).await?;

    let has_discord_senders = has_discord_handler || has_webhook_sender;
    let guard = discord::guard::InvalidRequestGuard::new(Clock::System);
    if has_discord_senders {
        guard.load(&data).await?;
    }
    let discord_state =
        has_discord_senders.then(|| discord::DiscordState::new(guard.clone(), Clock::System));
    let shutdown = CancellationToken::new();
    let checkpoint_shutdown = CancellationToken::new();
    let roles_future = async {
        let (web_result, discord_result, webhook_result) = tokio::join!(
            async {
                let result = match web_config {
                    Some(config) => {
                        run_web(config, data.clone(), exports_otlp, shutdown.clone()).await
                    }
                    None => Ok(()),
                };
                if result.is_err() {
                    shutdown.cancel();
                }
                result
            },
            async {
                let result = match discord_config {
                    Some(config) => {
                        run_discord_handler(
                            config,
                            data.clone(),
                            discord_state
                                .as_ref()
                                .expect("Discord state is loaded")
                                .clone(),
                            exports_otlp,
                            shutdown.clone(),
                        )
                        .await
                    }
                    None => Ok(()),
                };
                if result.is_err() {
                    shutdown.cancel();
                }
                result
            },
            async {
                let result = if has_webhook_sender {
                    run_webhook_sender(
                        data.clone(),
                        discord_state
                            .as_ref()
                            .expect("Discord state is loaded")
                            .clone(),
                        shutdown.clone(),
                    )
                    .await
                } else {
                    Ok(())
                };
                if result.is_err() {
                    shutdown.cancel();
                }
                result
            }
        );
        checkpoint_shutdown.cancel();
        let mut first_error = None;
        for result in [web_result, discord_result, webhook_result] {
            if let Err(error) = result {
                if first_error.is_none() {
                    first_error = Some(error);
                } else {
                    tracing::error!(?error, "additional role exited with an error");
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    };
    let roles_future = async {
        let (result, checkpoint_result) = tokio::join!(roles_future, async {
            if has_discord_senders {
                guard
                    .persist_until(&data, checkpoint_shutdown.clone())
                    .await
            } else {
                Ok(())
            }
        });
        match (result, checkpoint_result) {
            (Err(error), Err(checkpoint_error)) => {
                tracing::error!(?checkpoint_error, "Discord guard shutdown flush failed");
                Err(error)
            }
            (Err(error), Ok(())) => Err(error),
            (Ok(()), Err(checkpoint_error)) => Err(checkpoint_error.into()),
            (Ok(()), Ok(())) => Ok(()),
        }
    };
    tokio::pin!(roles_future);
    tokio::select! {
        result = &mut roles_future => result,
        signal = shutdown_signal() => {
            shutdown.cancel();
            signal?;
            tokio::select! {
                result = &mut roles_future => result,
                second = shutdown_signal() => {
                    tracing::warn!("second shutdown signal received, stopping immediately");
                    second?;
                    Err(MainError::ForcedShutdown)
                }
            }
        }
    }
}

async fn run_web(
    config: WebConfig,
    data: Data,
    exports_otlp: bool,
    shutdown: CancellationToken,
) -> Result<()> {
    let auth = Arc::new(auth::Auth::new(&config, data.clock().clone())?);
    let push = Arc::new(push::Push::new(&config, data.clock().clone())?);
    let cookie_key = Key::derive_from(&config.session_encryption_key);
    let public_listener = TcpListener::bind(config.public_bind).await?;
    let internal_listener = TcpListener::bind(config.internal_bind).await?;
    let public_router = dash::router(
        data.clone(),
        auth,
        Arc::clone(&push),
        cookie_key,
        site::Site::new(&config.site_url, &config.dash_url, config.site_dir.clone())?,
        config.env,
        exports_otlp,
    )?;
    let internal_router = ingest::router(
        data.clone(),
        &config.scraper_ingest_token,
        data.clock().clone(),
        exports_otlp,
    );
    let scheduler = broadcast::run_scheduler(data.clone(), shutdown.clone());
    let target_cleanup = broadcast::run_target_cleanup(data.clone(), shutdown.clone());
    let notifications = push::run_admin_notification_worker(data.clone(), push, shutdown.clone());
    let db_metrics_data = data.clone();
    let db_metrics_shutdown = shutdown.clone();
    let db_metrics = async move {
        if exports_otlp {
            metrics::run_db_metrics(db_metrics_data, db_metrics_shutdown).await;
        }
    };
    let session_cleanup = auth::run_session_cleanup(data, shutdown.clone());

    tracing::info!(public_bind = %config.public_bind, internal_bind = %config.internal_bind, "starting EpicFreeGames web role");
    let public = async {
        let result = topcoat::serve_until(
            public_listener,
            public_router,
            shutdown.clone().cancelled_owned(),
        )
        .await;
        shutdown.cancel();
        result
    };
    let internal = async {
        let result = topcoat::router::internal_serve(
            internal_listener,
            internal_router.into(),
            shutdown.clone().cancelled_owned(),
        )
        .await;
        shutdown.cancel();
        result
    };
    let (public_result, internal_result, (), (), (), (), ()) = tokio::join!(
        public,
        internal,
        scheduler,
        target_cleanup,
        notifications,
        db_metrics,
        session_cleanup
    );
    match (public_result, internal_result) {
        (Err(error), Err(internal_error)) => {
            tracing::error!(?internal_error, "internal ingest server also failed");
            Err(error.into())
        }
        (Err(error), Ok(())) => Err(error.into()),
        (Ok(()), Err(error)) => Err(error.into()),
        (Ok(()), Ok(())) => Ok(()),
    }
}

async fn run_webhook_sender(
    data: Data,
    state: discord::DiscordState,
    shutdown: CancellationToken,
) -> Result<()> {
    tracing::info!("starting EpicFreeGames webhook-sender role");
    let client = discord::DiscordClient::new(state);
    webhook_sender::run(data, client, shutdown).await?;
    Ok(())
}

async fn run_discord_handler(
    config: DiscordHandlerConfig,
    data: Data,
    state: discord::DiscordState,
    exports_otlp: bool,
    shutdown: CancellationToken,
) -> Result<()> {
    let client = discord::DiscordBotClient::new(&config.bot_token, state)
        .map_err(MainError::InvalidBotToken)?;
    let listener = TcpListener::bind(config.bind).await?;
    let tasks = TaskTracker::new();
    let router = interactions::router(
        config.env,
        config.public_key,
        Arc::new(data.clone()),
        client.clone(),
        tasks.clone(),
        exports_otlp,
    );
    tracing::info!(bind = %config.bind, "starting EpicFreeGames discord-handler role");
    let serve = async {
        let result = topcoat::router::internal_serve(
            listener,
            router.into(),
            shutdown.clone().cancelled_owned(),
        )
        .await;
        shutdown.cancel();
        tasks.close();
        if tokio::time::timeout(std::time::Duration::from_secs(15), tasks.wait())
            .await
            .is_err()
        {
            tracing::warn!("timed out waiting for in-flight interaction tasks to finish");
        }
        result
    };
    let legacy = async {
        let result = legacy_sender::run(data, client, shutdown.clone()).await;
        if result.is_err() {
            shutdown.cancel();
        }
        result
    };
    let (serve_result, legacy_result) = tokio::join!(serve, legacy);
    match (serve_result, legacy_result) {
        (Err(error), Err(legacy_error)) => {
            tracing::error!(?legacy_error, "legacy sender also failed");
            Err(error.into())
        }
        (Err(error), Ok(())) => Err(error.into()),
        (Ok(()), Err(error)) => Err(error.into()),
        (Ok(()), Ok(())) => Ok(()),
    }
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

async fn register_commands() -> Result<()> {
    let config = CommandRegistrationConfig::from_env()?;
    let clock = Clock::System;
    let state = discord::DiscordState::new(
        discord::guard::InvalidRequestGuard::standalone(clock.clone()),
        clock.clone(),
    );
    let client = discord::DiscordBotClient::new(&config.bot_token, state)
        .map_err(MainError::InvalidBotToken)?;
    let deadline = clock.now() + std::time::Duration::from_secs(30);
    let response = client
        .register_global_commands(&config.application_id, &interactions::commands(), deadline)
        .await
        .map_err(|error| MainError::CommandRegistration(error.to_string()))?;
    if !response.status.is_success() {
        return Err(MainError::CommandRegistration(format!(
            "HTTP {}: {}",
            response.status,
            response.error.as_deref().unwrap_or("unknown error")
        )));
    }
    tracing::info!("Discord commands registered");
    Ok(())
}

async fn migrate() -> Result<()> {
    let database_url = config::database_url()?;
    let data = Data::connect(&database_url, 2, Clock::System).await?;
    data.migrate().await?;
    tracing::info!("database migrations complete");
    Ok(())
}
