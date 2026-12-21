use crate::{
    auth::{self, DashboardSessionStore},
    data::Data,
};

#[sqlx::test(migrations = "./migrations")]
async fn session_tokens_can_be_used_and_revoked_through_the_workflow(pool: sqlx::PgPool) {
    let store = Data::from_pool(pool);
    let first = auth::create_session(&store, "123").await.unwrap();
    let second = auth::create_session(&store, "123").await.unwrap();

    assert_ne!(first.token, second.token);
    assert_eq!(
        auth::session_user(&store, &first.token).await.unwrap(),
        Some("123".to_owned()),
    );
    assert!(
        store
            .dashboard_session_user(first.token.as_bytes())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth::session_user(&store, "unknown-token")
            .await
            .unwrap()
            .is_none()
    );

    auth::delete_session(&store, &first.token).await.unwrap();
    auth::delete_session(&store, &first.token).await.unwrap();

    assert!(
        auth::session_user(&store, &first.token)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        auth::session_user(&store, &second.token).await.unwrap(),
        Some("123".to_owned()),
    );
}
