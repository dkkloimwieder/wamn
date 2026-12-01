use ring::rand::{SecureRandom as _, SystemRandom};
use wamn_identity::identity::session_keys::{
    initialize_session_key, remove_compromised_session_key, rotate_session_keys, session_jwks,
};
use wamn_identity::session_exchange::DEFAULT_KEY_ROTATION;
use wamn_identity_protocol::PlatformComponent;
use wamn_test_infrastructure::{database, identity};
use zeroize::Zeroizing;

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn rotation_recovers_after_active_key_removal() {
    let system = database::system().await.unwrap();
    let issuer = system.identity_issuer.as_str();
    let login = system
        .declared_login(wamn_role::IDENTITY_ISSUER_ROLE)
        .unwrap();
    let url = system.login_url(login, database::PASSWORD).unwrap();
    let mut client = wamn_postgres::connect(url.as_str()).await.unwrap();
    let mut observer = database::observer(&system.postgres, &system.database)
        .await
        .unwrap();
    let mut key = Zeroizing::new([0; 32]);
    SystemRandom::new().fill(key.as_mut()).unwrap();
    let envelope = wamn_key::from_secret(key.as_ref()).unwrap();

    let active_kid = || {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT active_kid::text FROM identity.session_signing_state WHERE issuer = $1",
        )
        .bind(issuer)
    };

    initialize_session_key(&mut client, issuer, &envelope)
        .await
        .unwrap();
    let removed_kid = active_kid()
        .fetch_one(&mut observer)
        .await
        .unwrap()
        .expect("initialization activates the first key");
    assert!(
        remove_compromised_session_key(&mut client, issuer, &removed_kid)
            .await
            .unwrap(),
        "the active key must be removed"
    );

    rotate_session_keys(&mut client, issuer, DEFAULT_KEY_ROTATION, &envelope)
        .await
        .unwrap();
    assert_eq!(
        active_kid().fetch_one(&mut observer).await.unwrap(),
        None,
        "the replacement must wait after publication"
    );
    let published = session_jwks(&mut observer, issuer).await.unwrap();
    let [replacement] = published.keys.as_slice() else {
        panic!("rotation must publish one replacement key");
    };
    assert_ne!(replacement.kid, removed_kid, "rotation must use a new key");

    let actor = identity::platform_principal_id(
        &mut client,
        &PlatformComponent::IdentityService.principal_name(),
    )
    .await
    .unwrap();
    let mut age = identity::transaction(&mut client, &actor, "fixture:age-session-key")
        .await
        .unwrap();
    sqlx::query(
        "UPDATE identity.session_key SET published_at = clock_timestamp() - interval '331 seconds'
         WHERE issuer = $1 AND kid = $2::text::uuid",
    )
    .bind(issuer)
    .bind(&replacement.kid)
    .execute(&mut *age)
    .await
    .unwrap();
    age.commit().await.unwrap();

    rotate_session_keys(&mut client, issuer, DEFAULT_KEY_ROTATION, &envelope)
        .await
        .unwrap();
    let current = active_kid().fetch_one(&mut observer).await.unwrap();
    assert_eq!(
        current.as_deref(),
        Some(replacement.kid.as_str()),
        "rotation must activate the published replacement"
    );
    let removed_key_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM identity.session_key WHERE issuer = $1 AND kid = $2::text::uuid)",
    )
    .bind(issuer)
    .bind(&removed_kid)
    .fetch_one(&mut observer)
    .await
    .unwrap();
    assert!(!removed_key_exists, "the compromised key must stay removed");
}
