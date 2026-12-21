use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::PublicKey;
use thiserror::Error;
use url::Url;

mod client;
mod delivery;
mod store;
mod worker;

pub use client::{Push, PushConfigError};
pub(crate) use store::{
    AdminNotification, AdminNotificationStore, AdminNotificationStoreError, PushSubscriptionStore,
    PushSubscriptionStoreError,
};
pub use worker::run_admin_notification_worker;

#[derive(Clone)]
pub struct PushSubscription {
    pub discord_user_id: String,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

#[derive(Debug, Error)]
pub enum PushSubscriptionError {
    #[error(transparent)]
    Invalid(#[from] PushSubscriptionValidationError),
    #[error(transparent)]
    Store(#[from] PushSubscriptionStoreError),
}

#[derive(Debug, Error)]
pub enum PushSubscriptionValidationError {
    #[error("push subscription field is too long")]
    FieldTooLong,
    #[error("push endpoint is too long")]
    EndpointTooLong,
    #[error("push endpoint must be a URL")]
    InvalidEndpoint,
    #[error("push endpoint must be an HTTPS URL without credentials or a fragment")]
    UnsafeEndpoint,
    #[error("invalid push p256dh key encoding")]
    InvalidPublicKeyEncoding,
    #[error("invalid push p256dh public key")]
    InvalidPublicKey,
    #[error("invalid push auth secret encoding")]
    InvalidAuthEncoding,
    #[error("push auth secret must contain 16 bytes")]
    InvalidAuthLength,
}

pub async fn subscribe(
    data: &(impl PushSubscriptionStore + ?Sized),
    subscription: PushSubscription,
) -> std::result::Result<(), PushSubscriptionError> {
    validate_subscription(&subscription)?;
    data.save_push_subscription(&subscription).await?;
    Ok(())
}

pub async fn unsubscribe(
    data: &(impl PushSubscriptionStore + ?Sized),
    endpoint: &str,
) -> std::result::Result<(), PushSubscriptionError> {
    if endpoint.is_empty() || endpoint.len() > 2048 {
        return Err(PushSubscriptionValidationError::EndpointTooLong.into());
    }
    data.delete_push_subscription(endpoint).await?;
    Ok(())
}

pub async fn queue_test_notification(
    data: &(impl AdminNotificationStore + ?Sized),
) -> Result<String, AdminNotificationStoreError> {
    let id = uuid::Uuid::now_v7().to_string();
    data.queue_test_notification(&id, "EpicFreeGames", "Notifications are working", "/")
        .await?;
    Ok(id)
}

pub(super) fn decode_subscription_keys(
    p256dh: &str,
    auth: &str,
) -> std::result::Result<(PublicKey, [u8; 16]), PushSubscriptionValidationError> {
    let public_key = URL_SAFE_NO_PAD
        .decode(p256dh)
        .map_err(|_| PushSubscriptionValidationError::InvalidPublicKeyEncoding)?;
    let public_key = PublicKey::from_sec1_bytes(&public_key)
        .map_err(|_| PushSubscriptionValidationError::InvalidPublicKey)?;
    let auth = URL_SAFE_NO_PAD
        .decode(auth)
        .map_err(|_| PushSubscriptionValidationError::InvalidAuthEncoding)?;
    let auth: [u8; 16] = auth
        .try_into()
        .map_err(|_| PushSubscriptionValidationError::InvalidAuthLength)?;
    Ok((public_key, auth))
}

fn validate_subscription(
    subscription: &PushSubscription,
) -> std::result::Result<(), PushSubscriptionValidationError> {
    if subscription.endpoint.len() > 2048
        || subscription.p256dh.len() > 256
        || subscription.auth.len() > 256
    {
        return Err(PushSubscriptionValidationError::FieldTooLong);
    }
    validate_endpoint(&subscription.endpoint)?;
    decode_subscription_keys(&subscription.p256dh, &subscription.auth)?;
    Ok(())
}

fn validate_endpoint(endpoint: &str) -> std::result::Result<(), PushSubscriptionValidationError> {
    if endpoint.len() > 2048 {
        return Err(PushSubscriptionValidationError::EndpointTooLong);
    }
    let endpoint =
        Url::parse(endpoint).map_err(|_| PushSubscriptionValidationError::InvalidEndpoint)?;
    let is_public_domain =
        matches!(endpoint.host(), Some(url::Host::Domain(host)) if !is_local_domain(host));
    if endpoint.scheme() != "https"
        || !is_public_domain
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.fragment().is_some()
    {
        return Err(PushSubscriptionValidationError::UnsafeEndpoint);
    }
    Ok(())
}

fn is_local_domain(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use aes_gcm::{
        Aes128Gcm, Nonce,
        aead::{Aead as _, KeyInit as _},
    };
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use hkdf::Hkdf;
    use p256::{
        EncodedPoint, PublicKey, SecretKey,
        ecdh::diffie_hellman,
        ecdsa::{Signature, VerifyingKey, signature::Verifier as _},
    };
    use sha2::Sha256;
    use topcoat::{
        Result,
        context::{Cx, app_context},
        router::{
            Body, HeaderMap, HeaderValue, Router, StatusCode, header,
            request::headers,
            response::{IntoResponse as _, Response},
            route, to_bytes,
        },
    };
    use url::Url;

    use super::{
        AdminNotificationStore, Push, PushSubscription, PushSubscriptionStore, validate_endpoint,
        worker::send_next_admin_notification,
    };
    use crate::{config::WebConfig, data::Data};

    struct Received(Mutex<Option<(HeaderMap, Vec<u8>)>>);
    struct AcceptedCount(AtomicUsize);
    struct RetryCount(AtomicUsize);

    #[route(POST "/accepted")]
    async fn accepted(cx: &Cx, body: Body) -> Result<StatusCode> {
        app_context::<Arc<AcceptedCount>>(cx)
            .0
            .fetch_add(1, Ordering::SeqCst);
        let body = to_bytes(body, 1024 * 1024).await?.to_vec();
        *app_context::<Arc<Received>>(cx).0.lock().unwrap() = Some((headers(cx).clone(), body));
        Ok(StatusCode::CREATED)
    }

    #[route(POST "/expired")]
    async fn expired() -> Result<StatusCode> {
        Ok(StatusCode::GONE)
    }

    #[route(POST "/retry")]
    async fn retry(cx: &Cx) -> Result<Response> {
        let attempts: &Arc<RetryCount> = app_context(cx);
        if attempts.0.fetch_add(1, Ordering::SeqCst) == 0 {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, HeaderValue::from_static("0"))],
                (),
            )
                .into_response(cx);
        }
        StatusCode::CREATED.into_response(cx)
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn queued_admin_notification_retries_then_completes(pool: sqlx::PgPool) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(Received(Mutex::new(None)));
        let accepted_count = Arc::new(AcceptedCount(AtomicUsize::new(0)));
        let router = Router::builder()
            .app_context(Arc::clone(&received))
            .app_context(Arc::clone(&accepted_count))
            .app_context(Arc::new(RetryCount(AtomicUsize::new(0))))
            .route(accepted)
            .route(expired)
            .route(retry)
            .build();
        let server = tokio::spawn(async move {
            topcoat::serve(listener, router).await.unwrap();
        });

        let subscriber_key = SecretKey::from_slice(&[2; 32]).unwrap();
        let subscriber_public = EncodedPoint::from(subscriber_key.public_key());
        let auth_secret = [3; 16];
        let clock = crate::clock::Clock::fake();
        let data = Data::new(pool, clock.clone());
        for path in ["accepted", "expired", "retry"] {
            data.save_push_subscription(&PushSubscription {
                discord_user_id: "123".to_owned(),
                endpoint: format!("http://{address}/{path}"),
                p256dh: URL_SAFE_NO_PAD.encode(subscriber_public.as_bytes()),
                auth: URL_SAFE_NO_PAD.encode(auth_secret),
            })
            .await
            .unwrap();
        }
        data.save_push_subscription(&PushSubscription {
            discord_user_id: "999".to_owned(),
            endpoint: format!("http://{address}/revoked"),
            p256dh: URL_SAFE_NO_PAD.encode(subscriber_public.as_bytes()),
            auth: URL_SAFE_NO_PAD.encode(auth_secret),
        })
        .await
        .unwrap();
        let (push, vapid_public_key) = test_push(clock.clone());
        data.queue_test_notification(
            "notification-123",
            "A free game is ready",
            "Open the dashboard to send it.",
            "/games/123",
        )
        .await
        .unwrap();

        assert!(
            send_next_admin_notification(&data, &push, "worker-123")
                .await
                .unwrap()
        );

        let notification = data
            .admin_notification("notification-123")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notification.attempt_count, 1);
        assert!(notification.sent_at.is_none());
        assert!(notification.last_error.is_some());

        assert!(
            !send_next_admin_notification(&data, &push, "worker-123")
                .await
                .unwrap()
        );
        clock.advance(std::time::Duration::from_secs(5));
        assert!(
            send_next_admin_notification(&data, &push, "worker-123")
                .await
                .unwrap()
        );
        let notification = data
            .admin_notification("notification-123")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notification.attempt_count, 2);
        assert!(notification.sent_at.is_some());
        assert!(notification.failed_at.is_none());
        assert!(notification.last_error.is_none());
        assert_eq!(accepted_count.0.load(Ordering::SeqCst), 1);
        let subscriptions = data.push_subscriptions().await.unwrap();
        assert_eq!(subscriptions.len(), 2);
        assert!(subscriptions.iter().all(|subscription| {
            subscription.endpoint == format!("http://{address}/accepted")
                || subscription.endpoint == format!("http://{address}/retry")
        }));

        let (headers, encrypted) = received.0.lock().unwrap().take().unwrap();
        assert_eq!(headers["content-encoding"], "aes128gcm");
        assert_eq!(headers["ttl"], "43200");
        verify_vapid(&headers, &vapid_public_key, &format!("http://{address}"));
        let plaintext = decrypt(&encrypted, &subscriber_key, &auth_secret);
        let notification: serde_json::Value = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(notification["title"], "A free game is ready");
        assert_eq!(notification["body"], "Open the dashboard to send it.");
        assert_eq!(notification["url"], "/games/123");
        assert_eq!(notification["tag"], "notification-123");
        assert!(
            !send_next_admin_notification(&data, &push, "worker-123")
                .await
                .unwrap()
        );

        assert!(validate_endpoint("https://fcm.googleapis.com/fcm/send/abc").is_ok());
        for unsafe_endpoint in [
            "http://fcm.googleapis.com/fcm/send/abc",
            "https://127.0.0.1/push",
            "https://[::1]/push",
            "https://localhost/push",
            "https://printer.local/push",
            "https://service.internal/push",
        ] {
            assert!(validate_endpoint(unsafe_endpoint).is_err());
        }

        server.abort();
    }

    fn test_push(clock: crate::clock::Clock) -> (Push, String) {
        let vapid_key = SecretKey::from_slice(&[1; 32]).unwrap();
        let public_key =
            URL_SAFE_NO_PAD.encode(EncodedPoint::from(vapid_key.public_key()).as_bytes());
        let config = WebConfig {
            env: crate::config::Environment::Prod,
            public_bind: "127.0.0.1:0".parse().unwrap(),
            internal_bind: "127.0.0.1:0".parse().unwrap(),
            scraper_ingest_token: "epicfreegames-test-ingest-token-123".to_owned(),
            dash_url: Url::parse("https://dash.example").unwrap(),
            site_url: Url::parse("https://site.example").unwrap(),
            site_dir: "site".into(),
            oauth_authorize_url: Url::parse("https://idp.example/authorize").unwrap(),
            oauth_token_url: Url::parse("https://idp.example/token").unwrap(),
            oauth_user_url: Url::parse("https://idp.example/user").unwrap(),
            oauth_client_id: "client".to_owned(),
            oauth_client_secret: "secret".to_owned(),
            admin_discord_user_ids: vec!["123".to_owned()],
            session_encryption_key: [4; 32],
            vapid_subject: "mailto:admin@example.com".to_owned(),
            vapid_public_key: public_key.clone(),
            vapid_private_key: URL_SAFE_NO_PAD.encode(vapid_key.to_bytes()),
        };
        (Push::new(&config, clock).unwrap(), public_key)
    }

    fn verify_vapid(headers: &HeaderMap, public_key: &str, audience: &str) {
        let authorization = headers["authorization"].to_str().unwrap();
        let (jwt, sent_public_key) = authorization
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(sent_public_key, public_key);
        let parts = jwt.split('.').collect::<Vec<_>>();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], audience);
        assert_eq!(claims["sub"], "mailto:admin@example.com");
        let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
        let verifying_key =
            VerifyingKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(public_key).unwrap()).unwrap();
        verifying_key
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .unwrap();
    }

    fn decrypt(encrypted: &[u8], subscriber_key: &SecretKey, auth_secret: &[u8]) -> Vec<u8> {
        let salt = &encrypted[..16];
        assert_eq!(&encrypted[16..20], &4096_u32.to_be_bytes());
        let server_public_length = usize::from(encrypted[20]);
        let server_public_bytes = &encrypted[21..21 + server_public_length];
        let server_public = PublicKey::from_sec1_bytes(server_public_bytes).unwrap();
        let subscriber_public = EncodedPoint::from(subscriber_key.public_key());
        let shared = diffie_hellman(
            subscriber_key.to_nonzero_scalar(),
            server_public.as_affine(),
        );

        let mut info = b"WebPush: info\0".to_vec();
        info.extend_from_slice(subscriber_public.as_bytes());
        info.extend_from_slice(server_public_bytes);
        let hkdf = Hkdf::<Sha256>::new(Some(auth_secret), shared.raw_secret_bytes().as_slice());
        let mut input_key_material = [0; 32];
        hkdf.expand(&info, &mut input_key_material).unwrap();
        let hkdf = Hkdf::<Sha256>::new(Some(salt), &input_key_material);
        let mut content_key = [0; 16];
        hkdf.expand(b"Content-Encoding: aes128gcm\0", &mut content_key)
            .unwrap();
        let mut nonce = [0; 12];
        hkdf.expand(b"Content-Encoding: nonce\0", &mut nonce)
            .unwrap();

        let mut plaintext = Aes128Gcm::new_from_slice(&content_key)
            .unwrap()
            .decrypt(
                Nonce::from_slice(&nonce),
                &encrypted[21 + server_public_length..],
            )
            .unwrap();
        assert_eq!(plaintext.pop(), Some(2));
        plaintext
    }
}
