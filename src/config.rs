use std::{env, net::SocketAddr, path::PathBuf};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use thiserror::Error;
use url::Url;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{name} must be set")]
    Missing { name: &'static str },
    #[error("{name} must be valid Unicode")]
    NotUnicode { name: &'static str },
    #[error("{name} must not be empty")]
    Empty { name: &'static str },
    #[error("{name} {requirement}")]
    Invalid {
        name: &'static str,
        requirement: &'static str,
    },
}

pub struct WebConfig {
    pub env: Environment,
    pub public_bind: SocketAddr,
    pub internal_bind: SocketAddr,
    pub scraper_ingest_token: String,
    pub dash_url: Url,
    pub site_url: Url,
    pub site_dir: PathBuf,
    pub oauth_authorize_url: Url,
    pub oauth_token_url: Url,
    pub oauth_user_url: Url,
    pub oauth_client_id: String,
    pub oauth_client_secret: String,
    pub admin_discord_user_ids: Vec<String>,
    pub session_encryption_key: [u8; 32],
    pub vapid_subject: String,
    pub vapid_public_key: String,
    pub vapid_private_key: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Environment {
    Prod,
    NotProd,
}

pub struct DiscordHandlerConfig {
    pub env: Environment,
    pub bot_token: String,
    pub public_key: [u8; 32],
    pub bind: SocketAddr,
}

pub struct CommandRegistrationConfig {
    pub application_id: String,
    pub bot_token: String,
}

impl WebConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        let env = environment()?;
        let allow_insecure = env::var("ALLOW_INSECURE_OAUTH").as_deref() == Ok("1");
        if allow_insecure && env == Environment::Prod {
            return Err(invalid(
                "ALLOW_INSECURE_OAUTH",
                "cannot be enabled when ENV is prod",
            ));
        }
        let dash_url = origin_url("DASH_URL", allow_insecure)?;
        let site_url = origin_url("SITE_URL", allow_insecure)?;
        if site_url.origin() == dash_url.origin() {
            return Err(invalid(
                "SITE_URL",
                "must have a different origin from DASH_URL",
            ));
        }
        let site_dir = PathBuf::from(required("SITE_DIR")?);
        if !std::fs::metadata(&site_dir).is_ok_and(|metadata| metadata.is_dir()) {
            return Err(invalid("SITE_DIR", "must point to an existing directory"));
        }
        let admin_discord_user_ids = required("ADMIN_DISCORD_USER_IDS")?
            .split(',')
            .map(|id| id.trim().to_owned())
            .collect::<Vec<_>>();
        if admin_discord_user_ids.is_empty()
            || admin_discord_user_ids
                .iter()
                .any(|id| id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return Err(invalid(
                "ADMIN_DISCORD_USER_IDS",
                "must contain Discord IDs",
            ));
        }
        let scraper_ingest_token = required("SCRAPER_INGEST_TOKEN")?.trim().to_owned();
        if scraper_ingest_token.len() < 32 {
            return Err(invalid(
                "SCRAPER_INGEST_TOKEN",
                "must contain at least 32 characters",
            ));
        }
        let session_encryption_key = STANDARD
            .decode(required("SESSION_ENCRYPTION_KEY")?.trim())
            .map_err(|_| invalid("SESSION_ENCRYPTION_KEY", "must be valid base64"))?
            .try_into()
            .map_err(|_| invalid("SESSION_ENCRYPTION_KEY", "must contain 32 bytes"))?;

        Ok(Self {
            env,
            public_bind: socket_addr("PUBLIC_BIND", "127.0.0.1:8000")?,
            internal_bind: socket_addr("INTERNAL_BIND", "127.0.0.1:8001")?,
            scraper_ingest_token,
            dash_url,
            site_url,
            site_dir,
            oauth_authorize_url: endpoint_url("OAUTH_AUTHORIZE_URL", allow_insecure)?,
            oauth_token_url: endpoint_url("OAUTH_TOKEN_URL", allow_insecure)?,
            oauth_user_url: endpoint_url("OAUTH_USER_URL", allow_insecure)?,
            oauth_client_id: required("OAUTH_CLIENT_ID")?,
            oauth_client_secret: required("OAUTH_CLIENT_SECRET")?,
            admin_discord_user_ids,
            session_encryption_key,
            vapid_subject: required("VAPID_SUBJECT")?,
            vapid_public_key: required("VAPID_PUBLIC_KEY")?,
            vapid_private_key: required("VAPID_PRIVATE_KEY")?,
        })
    }
}

impl DiscordHandlerConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        let env = environment()?;
        let bot_token = required("DISCORD_BOT_TOKEN")?;
        validate_bot_token(&bot_token)?;
        let public_key = crate::interactions::decode_public_key(&required("DISCORD_PUBLIC_KEY")?)
            .ok_or_else(|| {
            invalid("DISCORD_PUBLIC_KEY", "must be a valid 64-hex Ed25519 key")
        })?;
        Ok(Self {
            env,
            bot_token,
            public_key,
            bind: socket_addr("DISCORD_BIND", "127.0.0.1:8003")?,
        })
    }
}

impl CommandRegistrationConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        let application_id = required("DISCORD_APPLICATION_ID")?;
        if !application_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid("DISCORD_APPLICATION_ID", "must be a Discord ID"));
        }
        let bot_token = required("DISCORD_BOT_TOKEN")?;
        validate_bot_token(&bot_token)?;
        Ok(Self {
            application_id,
            bot_token,
        })
    }
}

pub fn database_url() -> Result<String, ConfigError> {
    required("DATABASE_URL")
}

pub fn database_max_connections() -> Result<u32, ConfigError> {
    match env::var("DATABASE_MAX_CONNECTIONS") {
        Ok(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(20);
            }
            let max = trimmed
                .parse::<u32>()
                .map_err(|_| invalid("DATABASE_MAX_CONNECTIONS", "must be between 1 and 500"))?;
            if !(1..=500).contains(&max) {
                return Err(invalid(
                    "DATABASE_MAX_CONNECTIONS",
                    "must be between 1 and 500",
                ));
            }
            Ok(max)
        }
        Err(env::VarError::NotPresent) => Ok(20),
        Err(env::VarError::NotUnicode(_)) => Err(ConfigError::NotUnicode {
            name: "DATABASE_MAX_CONNECTIONS",
        }),
    }
}

fn environment() -> Result<Environment, ConfigError> {
    match env::var("ENV") {
        Ok(value) => match value.trim() {
            "prod" => Ok(Environment::Prod),
            "notprod" => Ok(Environment::NotProd),
            _ => Err(invalid("ENV", "must be prod or notprod")),
        },
        Err(env::VarError::NotPresent) => Ok(Environment::Prod),
        Err(env::VarError::NotUnicode(_)) => Err(ConfigError::NotUnicode { name: "ENV" }),
    }
}

fn validate_bot_token(token: &str) -> Result<(), ConfigError> {
    reqwest::header::HeaderValue::from_str(&format!("Bot {token}"))
        .map_err(|_| invalid("DISCORD_BOT_TOKEN", "must be a valid HTTP header value"))?;
    Ok(())
}

fn required(name: &'static str) -> Result<String, ConfigError> {
    let value = env::var(name).map_err(|error| match error {
        env::VarError::NotPresent => ConfigError::Missing { name },
        env::VarError::NotUnicode(_) => ConfigError::NotUnicode { name },
    })?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::Empty { name });
    }
    Ok(trimmed.to_owned())
}

fn socket_addr(name: &'static str, default: &'static str) -> Result<SocketAddr, ConfigError> {
    let value = match env::var(name) {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => default.to_owned(),
        Err(env::VarError::NotUnicode(_)) => return Err(ConfigError::NotUnicode { name }),
    };
    value
        .trim()
        .parse()
        .map_err(|_| invalid(name, "must be an IP address and port"))
}

fn origin_url(name: &'static str, allow_insecure: bool) -> Result<Url, ConfigError> {
    let url = endpoint_url(name, allow_insecure)?;
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(invalid(name, "must contain only an origin"));
    }
    Ok(url)
}

fn endpoint_url(name: &'static str, allow_insecure: bool) -> Result<Url, ConfigError> {
    let url = Url::parse(&required(name)?).map_err(|_| invalid(name, "must be a URL"))?;
    if url.scheme() != "https" && !(allow_insecure && url.scheme() == "http") {
        return Err(invalid(name, "must use HTTPS"));
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
        || url.fragment().is_some()
    {
        return Err(invalid(name, "must be an HTTP URL without credentials"));
    }
    Ok(url)
}

fn invalid(name: &'static str, requirement: &'static str) -> ConfigError {
    ConfigError::Invalid { name, requirement }
}
