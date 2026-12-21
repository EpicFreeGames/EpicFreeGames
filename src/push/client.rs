use std::{collections::HashSet, time::Duration};

use aes_gcm::{
    Aes128Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use hkdf::Hkdf;
use p256::{
    EncodedPoint, PublicKey,
    ecdh::EphemeralSecret,
    ecdsa::{Signature, SigningKey, signature::Signer},
};
use rand::{RngCore as _, rngs::OsRng};
use sha2::Sha256;
use thiserror::Error;
use url::Url;

use super::{PushSubscription, PushSubscriptionValidationError, decode_subscription_keys};
use crate::{clock::Clock, config::WebConfig};

#[derive(Debug, Error)]
pub enum PushConfigError {
    #[error("VAPID_PRIVATE_KEY must be URL-safe base64 without padding")]
    InvalidPrivateKeyEncoding,
    #[error("VAPID_PRIVATE_KEY must be a P-256 private key")]
    InvalidPrivateKey,
    #[error("VAPID_PUBLIC_KEY must be URL-safe base64 without padding")]
    InvalidPublicKeyEncoding,
    #[error("VAPID_PUBLIC_KEY must be an uncompressed P-256 public key")]
    InvalidPublicKey,
    #[error("VAPID_PUBLIC_KEY does not match VAPID_PRIVATE_KEY")]
    KeyMismatch,
    #[error("VAPID_SUBJECT must use mailto: or https:")]
    InvalidSubject,
    #[error("could not build the push HTTP client")]
    Client(#[source] reqwest::Error),
}

#[derive(Debug, Error)]
enum PushRequestError {
    #[error(transparent)]
    Subscription(#[from] PushSubscriptionValidationError),
    #[error(transparent)]
    Payload(#[from] PushPayloadError),
    #[error("push endpoint must be a URL")]
    InvalidEndpoint,
    #[error("push endpoint must have an HTTP origin")]
    MissingOrigin,
    #[error("could not encode the VAPID token")]
    VapidToken(#[source] serde_json::Error),
    #[error("push request failed")]
    Request(#[source] reqwest::Error),
}

#[derive(Debug, Error)]
enum PushPayloadError {
    #[error("push payload exceeds the 3993-byte RFC 8291 limit")]
    TooLarge,
    #[error("could not derive push input key material")]
    InputKey,
    #[error("could not derive push content key")]
    ContentKey,
    #[error("could not derive push nonce")]
    Nonce,
    #[error("could not encrypt push payload")]
    Encryption,
}

#[derive(Clone)]
pub struct Push {
    client: reqwest::Client,
    subject: String,
    public_key: String,
    private_key: SigningKey,
    admin_user_ids: HashSet<String>,
    clock: Clock,
}

pub(super) enum SendOutcome {
    Accepted,
    Expired,
    Retryable(Option<u64>),
    Rejected,
    LocalError,
}

impl SendOutcome {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Expired => "expired",
            Self::Retryable(_) => "retryable",
            Self::Rejected => "rejected",
            Self::LocalError => "local_error",
        }
    }
}

impl Push {
    pub fn new(config: &WebConfig, clock: Clock) -> Result<Self, PushConfigError> {
        let private_key_bytes = URL_SAFE_NO_PAD
            .decode(&config.vapid_private_key)
            .map_err(|_| PushConfigError::InvalidPrivateKeyEncoding)?;
        let private_key = SigningKey::from_slice(&private_key_bytes)
            .map_err(|_| PushConfigError::InvalidPrivateKey)?;
        let public_key_bytes = URL_SAFE_NO_PAD
            .decode(&config.vapid_public_key)
            .map_err(|_| PushConfigError::InvalidPublicKeyEncoding)?;
        if public_key_bytes.len() != 65 || public_key_bytes[0] != 0x04 {
            return Err(PushConfigError::InvalidPublicKey);
        }
        let public_key = PublicKey::from_sec1_bytes(&public_key_bytes)
            .map_err(|_| PushConfigError::InvalidPublicKey)?;
        if public_key != PublicKey::from(private_key.verifying_key()) {
            return Err(PushConfigError::KeyMismatch);
        }
        let is_valid_subject =
            Url::parse(&config.vapid_subject).is_ok_and(|url| match url.scheme() {
                "mailto" => !url.path().is_empty(),
                "https" => url.host_str().is_some(),
                _ => false,
            });
        if !is_valid_subject {
            return Err(PushConfigError::InvalidSubject);
        }

        Ok(Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(PushConfigError::Client)?,
            subject: config.vapid_subject.clone(),
            public_key: config.vapid_public_key.clone(),
            private_key,
            admin_user_ids: config.admin_discord_user_ids.iter().cloned().collect(),
            clock,
        })
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    pub(super) fn is_admin(&self, discord_user_id: &str) -> bool {
        self.admin_user_ids.contains(discord_user_id)
    }

    #[tracing::instrument(
        name = "push::send_one",
        level = "info",
        skip_all,
        fields(server.address = tracing::field::Empty, http.response.status_code = tracing::field::Empty, push.outcome = tracing::field::Empty)
    )]
    pub(super) async fn send_one(
        &self,
        subscription: &PushSubscription,
        payload: &[u8],
    ) -> SendOutcome {
        if let Ok(url) = Url::parse(&subscription.endpoint)
            && let Some(host) = url.host_str()
        {
            tracing::Span::current().record("server.address", host);
        }
        let outcome = match self.send_request(subscription, payload).await {
            Ok((status, retry_after)) => {
                tracing::Span::current()
                    .record("http.response.status_code", i64::from(status.as_u16()));
                classify_status(status, retry_after)
            }
            Err(PushRequestError::Request(error)) => {
                tracing::warn!(error = %error.without_url(), "push send failed");
                SendOutcome::Retryable(None)
            }
            Err(
                error @ (PushRequestError::Subscription(_)
                | PushRequestError::InvalidEndpoint
                | PushRequestError::MissingOrigin),
            ) => {
                tracing::warn!(%error, "push subscription is invalid");
                SendOutcome::Rejected
            }
            Err(error) => {
                tracing::error!(%error, "local error preparing push request");
                SendOutcome::LocalError
            }
        };
        tracing::Span::current().record("push.outcome", outcome.name());
        outcome
    }

    async fn send_request(
        &self,
        subscription: &PushSubscription,
        plaintext: &[u8],
    ) -> Result<(reqwest::StatusCode, Option<u64>), PushRequestError> {
        let (user_public, auth_secret) =
            decode_subscription_keys(&subscription.p256dh, &subscription.auth)?;

        let body = encrypt_payload(plaintext, &user_public, &auth_secret)?;
        let audience = endpoint_origin(&subscription.endpoint)?;
        let jwt = self.vapid_jwt(&audience)?;
        let response = self
            .client
            .post(&subscription.endpoint)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Encoding", "aes128gcm")
            .header(
                "Authorization",
                format!("vapid t={jwt}, k={}", self.public_key),
            )
            .header("TTL", "43200")
            .header("Urgency", "high")
            .body(body)
            .send()
            .await
            .map_err(PushRequestError::Request)?;

        let now = self.clock.utc();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| parse_retry_after(value, now));
        Ok((response.status(), retry_after))
    }

    fn vapid_jwt(&self, audience: &str) -> Result<String, PushRequestError> {
        let header = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&serde_json::json!({
                "alg": "ES256",
                "typ": "JWT",
            }))
            .map_err(PushRequestError::VapidToken)?,
        );
        let claims = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&serde_json::json!({
                "aud": audience,
                "exp": self.clock.utc().timestamp() + 60 * 60,
                "sub": self.subject,
            }))
            .map_err(PushRequestError::VapidToken)?,
        );
        let signing_input = format!("{header}.{claims}");
        let signature: Signature = self.private_key.sign(signing_input.as_bytes());

        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        ))
    }
}

fn parse_retry_after(value: &str, now: DateTime<Utc>) -> Option<u64> {
    let trimmed = value.trim();
    trimmed.parse().ok().or_else(|| {
        let retry_at = chrono::DateTime::parse_from_rfc2822(trimmed).ok()?;
        u64::try_from((retry_at.with_timezone(&Utc) - now).num_seconds().max(0)).ok()
    })
}

fn classify_status(status: reqwest::StatusCode, retry_after: Option<u64>) -> SendOutcome {
    match status {
        status if status.is_success() => SendOutcome::Accepted,
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE => SendOutcome::Expired,
        reqwest::StatusCode::TOO_MANY_REQUESTS => SendOutcome::Retryable(retry_after),
        status if status.is_server_error() => SendOutcome::Retryable(retry_after),
        _ => SendOutcome::Rejected,
    }
}

fn encrypt_payload(
    plaintext: &[u8],
    user_public: &PublicKey,
    auth_secret: &[u8],
) -> Result<Vec<u8>, PushPayloadError> {
    if plaintext.len() > 3993 {
        return Err(PushPayloadError::TooLarge);
    }
    let server_secret = EphemeralSecret::random(&mut OsRng);
    let server_public = EncodedPoint::from(server_secret.public_key());
    let server_public_bytes = server_public.as_bytes();
    let user_public_bytes = EncodedPoint::from(user_public);
    let shared = server_secret.diffie_hellman(user_public);

    let mut info = b"WebPush: info\0".to_vec();
    info.extend_from_slice(user_public_bytes.as_bytes());
    info.extend_from_slice(server_public_bytes);
    let hkdf = Hkdf::<Sha256>::new(Some(auth_secret), shared.raw_secret_bytes().as_slice());
    let mut input_key_material = [0; 32];
    hkdf.expand(&info, &mut input_key_material)
        .map_err(|_| PushPayloadError::InputKey)?;

    let mut salt = [0; 16];
    OsRng.fill_bytes(&mut salt);
    let hkdf = Hkdf::<Sha256>::new(Some(&salt), &input_key_material);
    let mut content_key = [0; 16];
    hkdf.expand(b"Content-Encoding: aes128gcm\0", &mut content_key)
        .map_err(|_| PushPayloadError::ContentKey)?;
    let mut nonce = [0; 12];
    hkdf.expand(b"Content-Encoding: nonce\0", &mut nonce)
        .map_err(|_| PushPayloadError::Nonce)?;

    let mut padded = plaintext.to_vec();
    padded.push(2);
    let cipher = Aes128Gcm::new_from_slice(&content_key)
        .expect("the derived content key has the required length");
    let encrypted = cipher
        .encrypt(Nonce::from_slice(&nonce), padded.as_slice())
        .map_err(|_| PushPayloadError::Encryption)?;

    let mut payload = Vec::with_capacity(16 + 4 + 1 + server_public_bytes.len() + encrypted.len());
    payload.extend_from_slice(&salt);
    payload.extend_from_slice(&4096_u32.to_be_bytes());
    payload.push(server_public_bytes.len() as u8);
    payload.extend_from_slice(server_public_bytes);
    payload.extend_from_slice(&encrypted);
    Ok(payload)
}

fn endpoint_origin(endpoint: &str) -> Result<String, PushRequestError> {
    let url = Url::parse(endpoint).map_err(|_| PushRequestError::InvalidEndpoint)?;
    let origin = url.origin().ascii_serialization();
    if origin == "null" {
        return Err(PushRequestError::MissingOrigin);
    }
    Ok(origin)
}
