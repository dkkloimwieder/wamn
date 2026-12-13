//! Renewal storage, revocation races and the targeted issuer on real PostgreSQL.

use crate::authentication_event::{ClientAddress, Event, EventType, Outcome};
use crate::identity::create_or_reuse_user;
use crate::identity::password_login as login;
use crate::password_login::Renewal;
use sqlx::PgConnection as Client;
use sqlx::{Connection as _, Row as _};
use wamn_identity_protocol::PrincipalId;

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
    create_or_reuse_user(client, "alice@example.invalid", "Alice")
        .await
        .unwrap()
        .principal_id
}
async fn create(client: &mut Client, user: &PrincipalId) -> Renewal {
    let actor = wamn_test_infrastructure::identity::platform_principal_id(
        client,
        &wamn_principal::PlatformComponent::Provisioning.principal_name(),
    )
    .await
    .unwrap();
    let mut tx = common::transaction(client, &actor, "wamn:provisioning")
        .await
        .unwrap();
    let issued = login::create_login(&mut tx, user, ISSUER, AUDIENCE)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    issued
}
fn renewal_event() -> Event {
    Event::new(
        EventType::SessionRenew,
        ClientAddress::Socket("192.0.2.12".parse().unwrap()),
    )
}

async fn rotate_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user: &PrincipalId,
    secret: &str,
) -> Option<Renewal> {
    let (_, login) =
        login::authenticate_renewal(tx, user, ISSUER, AUDIENCE, secret, &mut renewal_event())
            .await
            .unwrap()?;
    Some(login::rotate_login(tx, login).await.unwrap())
}

async fn rotate(client: &mut Client, user: &PrincipalId, secret: &str) -> Option<Renewal> {
    let mut tx = client.begin().await.unwrap();
    let result = rotate_in_transaction(&mut tx, user, secret).await;
    tx.commit().await.unwrap();
    result
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn targeted_rotation_preserves_deadline_and_replay_revokes_successor() {
    use crate::identity::{issuer::Issuer, org, session_keys};
    use crate::session_exchange::{self, Exchange, ExchangeFailure, RenewalAction};
    use crate::session_token;
    use std::io::Write as _;

    let system = wamn_test_infrastructure::database::system().await.unwrap();
    let db =
        wamn_test_infrastructure::database::database_admin_url(&system.postgres, &system.database)
            .unwrap();
    let mut owner = connect(db.as_str(), "wamn_system").await;
    let user = user(&mut owner).await;
    let mut issuer = connect(db.as_str(), "wamn_identity_issuer").await;
    let org = "demo".parse().unwrap();
    let actor = wamn_test_infrastructure::identity::platform_principal_id(
        &mut owner,
        &wamn_principal::PlatformComponent::Provisioning.principal_name(),
    )
    .await
    .unwrap();
    let mut setup = common::transaction(&mut owner, &actor, "wamn:provisioning")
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
        started_at: session_token::unix_seconds().unwrap(),
        envelope: &envelope,
    };
    let org_renewal_event = || {
        let mut event = renewal_event();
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
    for (issuer_url, audience) in [
        ("https://other.invalid", AUDIENCE),
        (ISSUER, "other-instance"),
    ] {
        let mut tx = issuer.begin().await.unwrap();
        assert!(
            login::authenticate_renewal(
                &mut tx,
                &user,
                issuer_url,
                audience,
                first.secret(),
                &mut renewal_event(),
            )
            .await
            .unwrap()
            .is_none()
        );
        tx.commit().await.unwrap();
    }
    let mut tx = issuer.begin().await.unwrap();
    let rolled_back = rotate_in_transaction(&mut tx, &user, first.secret())
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(
        rotate(&mut issuer, &user, rolled_back.secret())
            .await
            .is_none()
    );
    let session = session_exchange::renewal(
        &mut Issuer(&mut issuer),
        exchange(),
        RenewalAction::Renew,
        first.secret(),
        &mut org_renewal_event(),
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

    let mut setup = common::transaction(&mut owner, &actor, "wamn:provisioning")
        .await
        .unwrap();
    sqlx::query(
        "UPDATE identity.renewal_credential SET consumed_at=consumed_at-interval '30 seconds' WHERE token_hash=$1",
    )
    .bind(&hash)
    .execute(&mut *setup)
    .await
    .unwrap();
    setup.commit().await.unwrap();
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
    assert!(rotate(&mut issuer, &user, second.secret()).await.is_none());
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
    assert!(rotate(&mut issuer, &user, active.secret()).await.is_none());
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
    let actor = wamn_test_infrastructure::identity::platform_principal_id(
        &mut issuer,
        &wamn_principal::PlatformComponent::Provisioning.principal_name(),
    )
    .await
    .unwrap();
    let mut tx = common::transaction(&mut issuer, &actor, "wamn:provisioning")
        .await
        .unwrap();
    assert_eq!(login::prune_expired(&mut tx, ISSUER).await.unwrap(), 0);
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn inactivity_absolute_expiry_and_bounded_cleanup() {
    let system = wamn_test_infrastructure::database::system().await.unwrap();
    let db =
        wamn_test_infrastructure::database::database_admin_url(&system.postgres, &system.database)
            .unwrap();
    let mut owner = connect(db.as_str(), "wamn_system").await;
    let user = user(&mut owner).await;
    let idle = create(&mut owner, &user).await;
    sqlx::query("UPDATE identity.password_login SET authenticated_at=authenticated_at-interval '1 hour',expires_at=expires_at-interval '1 hour',renewal_expires_at=clock_timestamp()-interval '1 second' WHERE id=$1::text::uuid").bind(&idle.login.id).execute(&mut owner).await.map(|result| result.rows_affected()).unwrap();
    assert!(rotate(&mut owner, &user, idle.secret()).await.is_none());
    let final_credential = create(&mut owner, &user).await;
    sqlx::query("UPDATE identity.password_login SET authenticated_at=authenticated_at-interval '7 hours 55 minutes',expires_at=expires_at-interval '7 hours 55 minutes',renewal_expires_at=expires_at-interval '7 hours 55 minutes' WHERE id=$1::text::uuid").bind(&final_credential.login.id).execute(&mut owner).await.map(|result| result.rows_affected()).unwrap();
    let last = rotate(&mut owner, &user, final_credential.secret())
        .await
        .unwrap();
    assert!(sqlx::query("SELECT renewal_expires_at=expires_at FROM identity.password_login WHERE id=$1::text::uuid").bind(&last.login.id).fetch_one(&mut owner).await.unwrap().get::<bool, _>(0));
    for _ in 0..99 {
        create(&mut owner, &user).await;
    }
    sqlx::raw_sql("UPDATE identity.password_login SET authenticated_at=authenticated_at-interval '9 hours',expires_at=expires_at-interval '9 hours',renewal_expires_at=renewal_expires_at-interval '9 hours'").execute(&mut owner).await.map(drop).unwrap();
    assert!(rotate(&mut owner, &user, last.secret()).await.is_none());
    let mut issuer = connect(db.as_str(), "wamn_identity_issuer").await;
    let actor = wamn_test_infrastructure::identity::platform_principal_id(
        &mut issuer,
        &wamn_principal::PlatformComponent::Provisioning.principal_name(),
    )
    .await
    .unwrap();
    let mut tx = common::transaction(&mut issuer, &actor, "wamn:provisioning")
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
#[ignore = "requires: docker, bin:helm"]
async fn concurrent_renewals_share_first_use_and_logout_revokes_the_login() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let db = common::system(&postgres).await;
    let mut first = connect(db.as_str(), "wamn_system").await;
    let mut second = connect(db.as_str(), "wamn_system").await;
    let mut observer = wamn_test_infrastructure::database::observer(
        &postgres,
        wamn_registry::name::SYSTEM_DATABASE,
    )
    .await
    .unwrap();
    let user = user(&mut first).await;
    let issued = create(&mut first, &user).await;
    let mut tx = first.begin().await.unwrap();
    let replacement = rotate_in_transaction(&mut tx, &user, issued.secret())
        .await
        .unwrap();
    let pid: i32 = sqlx::query("SELECT pg_backend_pid()")
        .fetch_one(&mut second)
        .await
        .unwrap()
        .get(0);
    let hash = wamn_digest::bytes_sha256(issued.secret().as_bytes()).to_string();
    let consumed_at: sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc> = sqlx::query_scalar(
        "SELECT consumed_at FROM identity.renewal_credential WHERE token_hash=$1",
    )
    .bind(&hash)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let racing = tokio::spawn(async move { rotate(&mut second, &user, issued.secret()).await });
    wait_blocked(&mut observer, pid).await;
    tx.commit().await.unwrap();
    let concurrent = racing.await.unwrap().unwrap();
    assert_eq!(concurrent.login.id, replacement.login.id);
    let secrets_differ = concurrent.secret() != replacement.secret();
    assert!(secrets_differ);
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT consumed_at=$2 FROM identity.renewal_credential WHERE token_hash=$1",
        )
        .bind(&hash)
        .bind(consumed_at)
        .fetch_one(&mut observer)
        .await
        .unwrap()
    );
    assert!(
        rotate(&mut first, &user, replacement.secret())
            .await
            .is_some()
    );

    let issued = create(&mut first, &user).await;
    let mut second = connect(db.as_str(), "wamn_system").await;
    let pid: i32 = sqlx::query("SELECT pg_backend_pid()")
        .fetch_one(&mut second)
        .await
        .unwrap()
        .get(0);
    let mut tx = first.begin().await.unwrap();
    let replacement = rotate_in_transaction(&mut tx, &user, issued.secret())
        .await
        .unwrap();
    let racing = tokio::spawn(async move {
        let mut tx = second.begin().await.unwrap();
        login::revoke_login(&mut tx, ISSUER, AUDIENCE, issued.secret())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        issued
    });
    wait_blocked(&mut observer, pid).await;
    tx.commit().await.unwrap();
    let revoked = racing.await.unwrap();
    assert!(rotate(&mut first, &user, revoked.secret()).await.is_none());
    assert!(
        rotate(&mut first, &user, replacement.secret())
            .await
            .is_none()
    );
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn login_follows_committed_memberships_even_on_a_late_retry() {
    use crate::identity::{issuer::begin_user_write, org};

    let system = wamn_test_infrastructure::database::system().await.unwrap();
    let db =
        wamn_test_infrastructure::database::database_admin_url(&system.postgres, &system.database)
            .unwrap();
    let mut owner = connect(db.as_str(), "wamn_system").await;
    let mut issuer = connect(db.as_str(), "wamn_identity_issuer").await;
    let mut reader = connect(db.as_str(), "wamn_system_reader").await;
    let principal = user(&mut owner).await;
    let demo = "demo".parse().unwrap();
    let other = "other".parse().unwrap();
    let actor = common::platform_principal_id(
        &mut owner,
        &wamn_principal::PlatformComponent::Provisioning.principal_name(),
    )
    .await
    .unwrap();
    let mut setup = common::transaction(&mut owner, &actor, "wamn:provisioning")
        .await
        .unwrap();
    sqlx::query("INSERT INTO registry.org (id) VALUES ('demo'), ('other')")
        .execute(&mut *setup)
        .await
        .unwrap();
    for org in [&demo, &other] {
        org::activate_org_membership(&mut setup, &principal, org)
            .await
            .unwrap();
    }
    setup.commit().await.unwrap();

    for (target, activate, expected) in [
        (&demo, false, true),
        (&other, false, false),
        (&other, true, true),
    ] {
        let mut tx = common::transaction(&mut owner, &actor, "wamn:provisioning")
            .await
            .unwrap();
        if activate {
            org::reactivate_org_membership(&mut tx, &principal, target)
                .await
                .unwrap();
        } else {
            org::deactivate_org_membership(&mut tx, &principal, target)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        // A retry from the first org must also see changes in the other org.
        let mut tx = begin_user_write(&mut issuer).await.unwrap();
        org::reconcile_login(&mut tx, &principal, &demo)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let active: bool =
            sqlx::query_scalar("SELECT active FROM identity.principal WHERE id = $1")
                .bind(sqlx::types::Uuid::from(principal))
                .fetch_one(&mut reader)
                .await
                .unwrap();
        assert_eq!(active, expected);
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn disable_waits_for_issuance_and_reenable_cannot_restore_a_family() {
    use crate::identity::{issuer::begin_user_write, org};

    let system = wamn_test_infrastructure::database::system().await.unwrap();
    let db =
        wamn_test_infrastructure::database::database_admin_url(&system.postgres, &system.database)
            .unwrap();
    let mut first = connect(db.as_str(), "wamn_system").await;
    let mut second = connect(db.as_str(), "wamn_identity_issuer").await;
    let mut observer = connect(db.as_str(), "wamn_system").await;
    let user = user(&mut first).await;
    let demo = "demo".parse().unwrap();
    let mut setup = first.begin().await.unwrap();
    sqlx::query("INSERT INTO registry.org (id) VALUES ('demo')")
        .execute(&mut *setup)
        .await
        .unwrap();
    org::activate_org_membership(&mut setup, &user, &demo)
        .await
        .unwrap();
    org::deactivate_org_membership(&mut setup, &user, &demo)
        .await
        .unwrap();
    setup.commit().await.unwrap();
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
        let mut tx = begin_user_write(&mut second).await.unwrap();
        org::reconcile_login(&mut tx, &principal, &demo)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (second, demo)
    });
    wait_blocked(&mut observer, pid).await;
    tx.commit().await.unwrap();
    let (mut second, demo) = racing.await.unwrap();
    assert!(rotate(&mut first, &user, issued.secret()).await.is_none());
    let mut tx = first.begin().await.unwrap();
    org::reactivate_org_membership(&mut tx, &user, &demo)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = begin_user_write(&mut second).await.unwrap();
    org::reconcile_login(&mut tx, &user, &demo).await.unwrap();
    tx.commit().await.unwrap();
    assert!(rotate(&mut first, &user, issued.secret()).await.is_none());
    let fresh = create(&mut first, &user).await;
    let mut tx = first.begin().await.unwrap();
    login::revoke_all(&mut tx, &user).await.unwrap();
    tx.commit().await.unwrap();
    assert!(rotate(&mut first, &user, fresh.secret()).await.is_none());
}
