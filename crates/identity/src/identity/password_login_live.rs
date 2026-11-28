//! Renewal storage, revocation races and the targeted issuer on real PostgreSQL.

use crate::identity::password_login as login;
use crate::identity::{create_user, disable_principal};
use crate::password_login::Renewal;
use sqlx::PgConnection as Client;
use sqlx::{Connection as _, Row as _};
use wamn_identity_protocol::PrincipalId;
use wamn_platform_install::identity_role::grant_identity_issuer_surface_sql;

use wamn_test_infrastructure::identity as common;

const ISSUER: &str = "https://identity.example.invalid";
const AUDIENCE: &str = "urn:wamn:org:demo";

async fn connect(url: &str, role: &str) -> Client {
    let mut client = wamn_postgres::connect(url).await.unwrap();

    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("SET ROLE {role}")))
        .execute(&mut client)
        .await
        .map(drop)
        .unwrap();
    client
}
async fn user(client: &mut Client) -> PrincipalId {
    *create_user(
        client,
        "alice@example.invalid",
        "alice@example.invalid",
        "Alice",
    )
    .await
    .unwrap()
    .id()
}
async fn create(client: &mut Client, user: &PrincipalId) -> Renewal {
    let mut tx = common::transaction(
        client,
        &wamn_principal::PlatformComponent::Provisioning.principal_id(),
        "wamn:provisioning",
    )
    .await
    .unwrap();
    let issued = login::create_login(&mut tx, user, ISSUER, AUDIENCE)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    issued
}
async fn rotate(client: &mut Client, secret: &str) -> Option<Renewal> {
    let mut tx = common::transaction(
        client,
        &wamn_principal::PlatformComponent::Provisioning.principal_id(),
        "wamn:provisioning",
    )
    .await
    .unwrap();
    let result = login::rotate_login_decision(&mut tx, ISSUER, AUDIENCE, secret)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    result.ok()
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn targeted_rotation_preserves_deadline_and_replay_revokes_successor() {
    use crate::authentication_event::{ClientAddress, Event, EventType, Outcome};
    use crate::identity::{issuer::Issuer, org, session_keys};
    use crate::session_exchange::{self, Exchange, ExchangeFailure, RenewalAction};
    use std::io::Write as _;

    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let db = common::system(&postgres).await;
    let mut owner = connect(db.as_str(), "wamn_system").await;
    let user = user(&mut owner).await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(grant_identity_issuer_surface_sql()))
        .execute(&mut wamn_postgres::connect(db.as_str()).await.unwrap())
        .await
        .unwrap();
    let mut issuer = connect(db.as_str(), "wamn_identity_issuer").await;
    let org = "demo".parse().unwrap();
    let mut setup = common::transaction(
        &mut owner,
        &wamn_principal::PlatformComponent::Provisioning.principal_id(),
        "wamn:provisioning",
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO registry.org (id) VALUES ($1)")
        .bind(wamn_registry::OrgId::as_str(&org))
        .execute(&mut *setup)
        .await
        .unwrap();
    org::activate_org_membership(&mut setup, &user, &org)
        .await
        .unwrap();
    setup.commit().await.unwrap();

    let mut key = tempfile::NamedTempFile::new().unwrap();
    key.write_all(&[7; 32]).unwrap();
    let envelope = wamn_key::from_file(key.path()).unwrap();
    session_keys::initialize_session_key(&mut issuer, ISSUER, &envelope)
        .await
        .unwrap();
    let exchange = || Exchange {
        issuer: ISSUER,
        audience: AUDIENCE,
        started_at: session_exchange::unix_seconds().unwrap(),
        envelope: &envelope,
    };
    let renewal_event = || {
        let mut event = Event::new(
            EventType::SessionRenew,
            ClientAddress::Socket("192.0.2.12".parse().unwrap()),
        );
        event.org = Some(org.clone());
        event
    };
    let first = create(&mut issuer, &user).await;
    assert_eq!(first.login.expires_at - first.login.authenticated_at, 28800);
    assert!(!format!("{first:?}").contains(first.secret()));
    let stored: String =
        sqlx::query("SELECT row_to_json(c)::text FROM identity.renewal_credential c")
            .fetch_one(&mut owner)
            .await
            .unwrap()
            .get(0);
    assert!(!stored.contains(first.secret()));
    let hash: String = sqlx::query_scalar("SELECT token_hash FROM identity.renewal_credential")
        .fetch_one(&mut owner)
        .await
        .unwrap();
    assert_eq!(
        hash.parse::<wamn_digest::Digest>().unwrap(),
        wamn_digest::bytes_sha256(first.secret().as_bytes())
    );
    let mut tx = common::transaction(
        &mut issuer,
        &wamn_principal::PlatformComponent::Provisioning.principal_id(),
        "wamn:provisioning",
    )
    .await
    .unwrap();
    assert!(
        login::rotate_login_decision(&mut tx, "https://other.invalid", AUDIENCE, first.secret())
            .await
            .unwrap()
            .is_err()
    );
    assert!(
        login::rotate_login_decision(&mut tx, ISSUER, "other-instance", first.secret())
            .await
            .unwrap()
            .is_err()
    );
    tx.commit().await.unwrap();
    let mut tx = common::transaction(
        &mut issuer,
        &wamn_principal::PlatformComponent::Provisioning.principal_id(),
        "wamn:provisioning",
    )
    .await
    .unwrap();
    let rolled_back = login::rotate_login_decision(&mut tx, ISSUER, AUDIENCE, first.secret())
        .await
        .unwrap()
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(rotate(&mut issuer, rolled_back.secret()).await.is_none());
    let session = session_exchange::renewal(
        &mut Issuer(&mut issuer),
        exchange(),
        RenewalAction::Renew,
        first.secret(),
        &mut renewal_event(),
    )
    .await
    .unwrap()
    .unwrap();
    let second = session.renewal;
    assert_eq!(second.login.id, first.login.id);
    assert_eq!(second.login.authenticated_at, first.login.authenticated_at);
    assert_eq!(second.login.expires_at, first.login.expires_at);
    assert_ne!(second.secret(), first.secret());
    let (outcome, login_id, token_id): (String, String, String) = sqlx::query_as(
        "SELECT outcome, login_id::text, session_jti
         FROM identity.authentication_event WHERE event_type = 'session_renew'",
    )
    .fetch_one(&mut owner)
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Succeeded.code());
    assert_eq!(login_id, second.login.id);
    assert_eq!(token_id, session.token.claims().jti);

    sqlx::raw_sql("ALTER POLICY issuer_append ON identity.authentication_event WITH CHECK (false)")
        .execute(&mut owner)
        .await
        .unwrap();
    let mut replay = renewal_event();
    let result = session_exchange::renewal(
        &mut Issuer(&mut issuer),
        exchange(),
        RenewalAction::Renew,
        first.secret(),
        &mut replay,
    )
    .await;
    assert!(matches!(result, Err(ExchangeFailure::Unauthorized)));
    assert_eq!(replay.outcome, Some(Outcome::RenewalReused));
    assert!(
        replay
            .append(&mut issuer, Outcome::RenewalReused)
            .await
            .is_err()
    );
    assert!(rotate(&mut issuer, second.secret()).await.is_none());
    assert_eq!(
        sqlx::query("SELECT count(*) FROM identity.renewal_credential")
            .fetch_one(&mut owner)
            .await
            .unwrap()
            .get::<i64, _>(0),
        2
    );
    let active = create(&mut issuer, &user).await;
    let mut logout = Event::new(
        EventType::SessionSignOut,
        ClientAddress::Socket("192.0.2.12".parse().unwrap()),
    );
    logout.org = Some(org);
    assert!(
        session_exchange::renewal(
            &mut Issuer(&mut issuer),
            exchange(),
            RenewalAction::Logout,
            active.secret(),
            &mut logout,
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(logout.outcome, Some(Outcome::Succeeded));
    assert!(
        logout
            .append(&mut issuer, Outcome::Succeeded)
            .await
            .is_err()
    );
    assert!(rotate(&mut issuer, active.secret()).await.is_none());
    // The issuer can rotate and revoke, but cannot rewrite account binding or deadlines.
    let error =
        sqlx::raw_sql("UPDATE identity.password_login SET expires_at=expires_at+interval '1 hour'")
            .execute(&mut issuer)
            .await
            .map(drop)
            .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("42501")
    );
    let error = sqlx::raw_sql("DELETE FROM identity.renewal_credential")
        .execute(&mut issuer)
        .await
        .map(drop)
        .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("42501")
    );
    let mut tx = common::transaction(
        &mut issuer,
        &wamn_principal::PlatformComponent::Provisioning.principal_id(),
        "wamn:provisioning",
    )
    .await
    .unwrap();
    assert_eq!(login::prune_expired(&mut tx, ISSUER).await.unwrap(), 0);
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inactivity_absolute_expiry_and_bounded_cleanup() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let db = common::system(&postgres).await;
    let mut owner = connect(db.as_str(), "wamn_system").await;
    let user = user(&mut owner).await;
    let idle = create(&mut owner, &user).await;
    sqlx::query("UPDATE identity.password_login SET authenticated_at=authenticated_at-interval '1 hour',expires_at=expires_at-interval '1 hour',renewal_expires_at=clock_timestamp()-interval '1 second' WHERE id=$1::text::uuid").bind(&idle.login.id).execute(&mut owner).await.map(|result| result.rows_affected()).unwrap();
    assert!(rotate(&mut owner, idle.secret()).await.is_none());
    let final_credential = create(&mut owner, &user).await;
    sqlx::query("UPDATE identity.password_login SET authenticated_at=authenticated_at-interval '7 hours 55 minutes',expires_at=expires_at-interval '7 hours 55 minutes',renewal_expires_at=expires_at-interval '7 hours 55 minutes' WHERE id=$1::text::uuid").bind(&final_credential.login.id).execute(&mut owner).await.map(|result| result.rows_affected()).unwrap();
    let last = rotate(&mut owner, final_credential.secret()).await.unwrap();
    assert!(sqlx::query("SELECT renewal_expires_at=expires_at FROM identity.password_login WHERE id=$1::text::uuid").bind(&last.login.id).fetch_one(&mut owner).await.unwrap().get::<bool, _>(0));
    for _ in 0..99 {
        create(&mut owner, &user).await;
    }
    sqlx::raw_sql("UPDATE identity.password_login SET authenticated_at=authenticated_at-interval '9 hours',expires_at=expires_at-interval '9 hours',renewal_expires_at=renewal_expires_at-interval '9 hours'").execute(&mut owner).await.map(drop).unwrap();
    assert!(rotate(&mut owner, last.secret()).await.is_none());
    sqlx::raw_sql(sqlx::AssertSqlSafe(grant_identity_issuer_surface_sql()))
        .execute(&mut wamn_postgres::connect(db.as_str()).await.unwrap())
        .await
        .unwrap();
    let mut issuer = connect(db.as_str(), "wamn_identity_issuer").await;
    let mut tx = common::transaction(
        &mut issuer,
        &wamn_principal::PlatformComponent::Provisioning.principal_id(),
        "wamn:provisioning",
    )
    .await
    .unwrap();
    assert_eq!(
        login::prune_expired(&mut tx, "https://other.invalid")
            .await
            .unwrap(),
        0
    );
    assert_eq!(login::prune_expired(&mut tx, ISSUER).await.unwrap(), 100);
    assert_eq!(login::prune_expired(&mut tx, ISSUER).await.unwrap(), 1);
    tx.commit().await.unwrap();
    assert_eq!(
        sqlx::query("SELECT count(*) FROM identity.renewal_credential")
            .fetch_one(&mut owner)
            .await
            .unwrap()
            .get::<i64, _>(0),
        0
    );
}

async fn wait_blocked(observer: &mut Client, pid: i32) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if sqlx::query("SELECT cardinality(pg_blocking_pids($1))>0")
                .bind(pid)
                .fetch_one(&mut *observer)
                .await
                .unwrap()
                .get::<bool, _>(0)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the second writer waits for the principal lock");
}
#[tokio::test]
#[ignore = "requires: docker"]
async fn simultaneous_rotation_and_logout_cannot_leave_a_usable_successor() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let db = common::system(&postgres).await;
    let mut first = connect(db.as_str(), "wamn_system").await;
    let mut second = connect(db.as_str(), "wamn_system").await;
    let mut observer = connect(db.as_str(), "wamn_system").await;
    let user = user(&mut first).await;
    let issued = create(&mut first, &user).await;
    let mut tx = first.begin().await.unwrap();
    let replacement = login::rotate_login_decision(&mut tx, ISSUER, AUDIENCE, issued.secret())
        .await
        .unwrap()
        .unwrap();
    let pid: i32 = sqlx::query("SELECT pg_backend_pid()")
        .fetch_one(&mut second)
        .await
        .unwrap()
        .get(0);
    let racing = tokio::spawn(async move { rotate(&mut second, issued.secret()).await });
    wait_blocked(&mut observer, pid).await;
    tx.commit().await.unwrap();
    assert!(racing.await.unwrap().is_none());
    assert!(rotate(&mut first, replacement.secret()).await.is_none());

    let issued = create(&mut first, &user).await;
    let mut second = connect(db.as_str(), "wamn_system").await;
    let pid: i32 = sqlx::query("SELECT pg_backend_pid()")
        .fetch_one(&mut second)
        .await
        .unwrap()
        .get(0);
    let mut tx = first.begin().await.unwrap();
    let replacement = login::rotate_login_decision(&mut tx, ISSUER, AUDIENCE, issued.secret())
        .await
        .unwrap()
        .unwrap();
    let racing = tokio::spawn(async move {
        let mut tx = second.begin().await.unwrap();
        login::revoke_login(&mut tx, ISSUER, AUDIENCE, issued.secret())
            .await
            .unwrap();
        tx.commit().await.unwrap();
    });
    wait_blocked(&mut observer, pid).await;
    tx.commit().await.unwrap();
    racing.await.unwrap();
    assert!(rotate(&mut first, replacement.secret()).await.is_none());
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn disable_waits_for_issuance_and_reenable_cannot_restore_a_family() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let db = common::system(&postgres).await;
    let mut first = connect(db.as_str(), "wamn_system").await;
    let mut second = connect(db.as_str(), "wamn_system").await;
    let mut observer = connect(db.as_str(), "wamn_system").await;
    let user = user(&mut first).await;
    let pid: i32 = sqlx::query("SELECT pg_backend_pid()")
        .fetch_one(&mut second)
        .await
        .unwrap()
        .get(0);
    let mut tx = first.begin().await.unwrap();
    let issued = login::create_login(&mut tx, &user, ISSUER, AUDIENCE)
        .await
        .unwrap()
        .unwrap();
    let principal = user;
    let racing = tokio::spawn(async move {
        disable_principal(&mut second, &principal).await.unwrap();
    });
    wait_blocked(&mut observer, pid).await;
    tx.commit().await.unwrap();
    racing.await.unwrap();
    assert!(rotate(&mut first, issued.secret()).await.is_none());
    sqlx::query("UPDATE identity.principal SET active=true WHERE id=$1::text::uuid")
        .bind(user.to_string().as_str())
        .execute(&mut first)
        .await
        .map(|result| result.rows_affected())
        .unwrap();
    assert!(rotate(&mut first, issued.secret()).await.is_none());
    let fresh = create(&mut first, &user).await;
    let mut tx = first.begin().await.unwrap();
    login::revoke_all(&mut tx, &user).await.unwrap();
    tx.commit().await.unwrap();
    assert!(rotate(&mut first, fresh.secret()).await.is_none());
}
