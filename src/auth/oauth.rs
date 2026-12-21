use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use url::Url;

use crate::config::WebConfig;

pub struct OAuth {
    dash_url: Url,
    authorize_url: Url,
    token_url: Url,
    user_url: Url,
    client_id: String,
    client_secret: String,
    http: Client,
}

#[derive(Debug, Error)]
pub enum OAuthError {
    #[error("could not build the OAuth HTTP client")]
    Client(#[source] reqwest::Error),
    #[error("could not build the OAuth callback URL")]
    CallbackUrl(#[source] url::ParseError),
    #[error("OAuth request failed")]
    Request(#[source] reqwest::Error),
    #[error("OAuth token endpoint returned HTTP {status}: {body}")]
    TokenStatus {
        status: reqwest::StatusCode,
        body: String,
    },
    #[error("OAuth token endpoint returned invalid JSON")]
    TokenResponse(#[source] reqwest::Error),
    #[error("OAuth token endpoint returned an invalid token")]
    InvalidToken,
    #[error("OAuth user endpoint returned HTTP {status}: {body}")]
    UserStatus {
        status: reqwest::StatusCode,
        body: String,
    },
    #[error("OAuth user endpoint returned invalid JSON")]
    UserResponse(#[source] reqwest::Error),
    #[error("OAuth user endpoint returned an invalid Discord ID")]
    InvalidDiscordId,
}

pub struct Authorization {
    pub url: Url,
    pub state: String,
    pub verifier: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    token_type: String,
}

#[derive(Deserialize)]
pub struct DiscordUser {
    pub id: String,
}

impl OAuth {
    pub fn new(config: &WebConfig) -> Result<Self, OAuthError> {
        Ok(Self {
            dash_url: config.dash_url.clone(),
            authorize_url: config.oauth_authorize_url.clone(),
            token_url: config.oauth_token_url.clone(),
            user_url: config.oauth_user_url.clone(),
            client_id: config.oauth_client_id.clone(),
            client_secret: config.oauth_client_secret.clone(),
            http: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .map_err(OAuthError::Client)?,
        })
    }

    pub fn dash_url(&self) -> &Url {
        &self.dash_url
    }

    pub fn callback_url(&self) -> Result<Url, OAuthError> {
        self.dash_url
            .join("auth/callback")
            .map_err(OAuthError::CallbackUrl)
    }

    pub fn authorize(&self) -> Result<Authorization, OAuthError> {
        let state = random_token();
        let verifier = random_token();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = self.authorize_url.clone();
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", self.callback_url()?.as_str())
            .append_pair("response_type", "code")
            .append_pair("scope", "identify")
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");

        Ok(Authorization {
            url,
            state,
            verifier,
        })
    }

    #[tracing::instrument(name = "oauth::exchange", level = "info", skip_all)]
    pub async fn exchange(&self, code: &str, verifier: &str) -> Result<DiscordUser, OAuthError> {
        let callback_url = self.callback_url()?;
        let response = self
            .http
            .post(self.token_url.clone())
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", callback_url.as_str()),
                ("client_id", &self.client_id),
                ("client_secret", &self.client_secret),
                ("code_verifier", verifier),
            ])
            .send()
            .await
            .map_err(OAuthError::Request)?;
        if !response.status().is_success() {
            let status = response.status();
            let body = read_error_body(response).await;
            return Err(OAuthError::TokenStatus { status, body });
        }
        let token: TokenResponse = response.json().await.map_err(OAuthError::TokenResponse)?;
        if !token.token_type.eq_ignore_ascii_case("Bearer") || token.access_token.is_empty() {
            return Err(OAuthError::InvalidToken);
        }

        let response = self
            .http
            .get(self.user_url.clone())
            .bearer_auth(token.access_token)
            .send()
            .await
            .map_err(OAuthError::Request)?;
        if !response.status().is_success() {
            let status = response.status();
            let body = read_error_body(response).await;
            return Err(OAuthError::UserStatus { status, body });
        }
        let user: DiscordUser = response.json().await.map_err(OAuthError::UserResponse)?;
        if user.id.is_empty() || !user.id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(OAuthError::InvalidDiscordId);
        }
        Ok(user)
    }
}

async fn read_error_body(mut response: reqwest::Response) -> String {
    let mut bytes = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let remaining = 1024_usize.saturating_sub(bytes.len());
        if remaining == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

pub fn random_token() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn hash_token(value: &str) -> Vec<u8> {
    Sha256::digest(value.as_bytes()).to_vec()
}
