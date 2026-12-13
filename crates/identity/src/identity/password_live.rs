//! Password enrollment uses the real system base grants under its non-superuser owner.

use crate::identity::password::{
    authenticate_password_with_event, establish_password, issue_invitation,
};
use crate::identity::{create_or_reuse_user, org};
use crate::password::{
    INVITATION_PURPOSE, Password, PasswordErrorType, RESET_PURPOSE, RefusalCause, password_work,
};
use sqlx::PgConnection as Client;
use sqlx::{Connection as _, Row as _};
use wamn_identity_protocol::PrincipalId;
use wamn_principal::PlatformComponent;

use wamn_test_infrastructure::identity as common;

const PASSWORD: &str = "my uncommon warehouse passphrase";
fn password() -> Password {
    Password::new(PASSWORD.to_owned()).unwrap()
}
async fn provisioning_actor(client: &mut Client) -> PrincipalId {
    wamn_test_infrastructure::identity::platform_principal_id(
        client,
        &PlatformComponent::Provisioning.principal_name(),
    )
    .await
    .unwrap()
}
async fn connect(url: &str) -> Client {
    let mut client = wamn_postgres::connect(url).await.unwrap();

    sqlx::raw_sql("SET ROLE wamn_system")
        .execute(&mut client)
        .await
        .map(drop)
        .unwrap();
    client
}
async fn new_user(client: &mut Client, name: &str) -> PrincipalId {
    create_or_reuse_user(client, &format!("{name}@example.invalid"), name)
        .await
        .unwrap()
        .principal_id
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn email_delivery_records_acceptance_and_consumes_failed_credentials() {
    use crate::authentication_event::{ClientAddress, Event, EventType, Outcome};
    use crate::{identity::issuer::Issuer, password_requests};

    let system = wamn_test_infrastructure::database::system().await.unwrap();
    let database =
        wamn_test_infrastructure::database::database_admin_url(&system.postgres, &system.database)
            .unwrap();
    let mut owner = connect(database.as_str()).await;
    let mut issuer = system.admin().await.unwrap();
    sqlx::raw_sql("SET ROLE wamn_identity_issuer")
        .execute(&mut issuer)
        .await
        .unwrap();
    let address = ClientAddress::Socket("192.0.2.14".parse().unwrap());

    for (name, accepted, expected) in [
        ("delivery-accepted", true, Some(Outcome::DeliveryAccepted)),
        ("delivery-failed", false, Some(Outcome::DeliveryFailed)),
        ("append-refused", true, None),
    ] {
        let principal = new_user(&mut owner, name).await;
        let token = issue_invitation(&mut issuer, PlatformComponent::IdentityService, &principal)
            .await
            .unwrap();
        let hash = wamn_digest::bytes_sha256(token.secret().as_bytes()).to_string();
        let token_consumed = |hash: &str| {
            sqlx::query_scalar::<_, bool>(
                "SELECT consumed_at IS NOT NULL FROM identity.password_token WHERE token_hash = $1",
            )
            .bind(hash.to_owned())
        };
        // The connection that observes the token is independent of the sender.
        assert!(!token_consumed(&hash).fetch_one(&mut owner).await.unwrap());

        if expected.is_none() {
            sqlx::raw_sql(
                "ALTER POLICY issuer_append ON identity.authentication_event WITH CHECK (false)",
            )
            .execute(&mut owner)
            .await
            .unwrap();
        }
        let mut event = Event::new(EventType::InvitationRequest, address);
        event.principal_id = Some(principal);
        let result =
            password_requests::deliver(&mut Issuer(&mut issuer), &token, accepted, &mut event)
                .await;
        if let Some(expected) = expected {
            assert_eq!(result.unwrap(), expected);
        } else {
            assert!(!result.unwrap_err().cleanup_failed);
        }
        let outcomes: Vec<String> = sqlx::query_scalar(
            "SELECT outcome FROM identity.authentication_event
             WHERE event_type = 'invitation_request' AND principal_id = $1",
        )
        .bind(sqlx::types::Uuid::from(principal))
        .fetch_all(&mut owner)
        .await
        .unwrap();
        assert_eq!(outcomes, expected.map(Outcome::code).as_slice());
        let consumed = token_consumed(&hash).fetch_one(&mut owner).await.unwrap();
        assert_eq!(consumed, expected != Some(Outcome::DeliveryAccepted));
        if !consumed {
            establish_password(
                &mut issuer,
                &password_work(),
                &principal,
                token.secret(),
                password(),
                INVITATION_PURPOSE,
                None,
            )
            .await
            .unwrap();
        }
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn enrollment_preserves_identity_and_pat_and_consumes_all_invitations() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = common::system(&postgres).await;
    let mut client = connect(database.as_str()).await;
    let actor = provisioning_actor(&mut client).await;
    let user = new_user(&mut client, "alice").await;
    let other = new_user(&mut client, "bob").await;
    let work = password_work();
    sqlx::raw_sql("INSERT INTO registry.org (id) VALUES ('password-test');
        INSERT INTO registry.project (org, id) VALUES ('password-test', 'widgets');
        SELECT registry.provision_env('password-test','dev');
        INSERT INTO registry.project_env (org,project,env,instance_suffix) VALUES ('password-test','widgets','dev','a1b2c3d4')").execute(&mut client).await.map(drop).unwrap();
    let org = "password-test".parse().unwrap();
    org::activate_org_membership(&mut client, &user, &org)
        .await
        .unwrap();
    crate::identity::grant_project_env_membership(
        &mut client,
        &user,
        &org,
        &"widgets".parse().unwrap(),
        &"dev".parse().unwrap(),
    )
    .await
    .unwrap();
    let membership: String = sqlx::query("SELECT row_to_json(m)::text FROM identity.project_env_membership m WHERE principal_id = $1::text::uuid").bind(user.to_string().as_str()).fetch_one(&mut client).await.unwrap().get(0);
    // Capture principal and authority rows as they exist before enrollment.
    let before: String = sqlx::query(
        "SELECT row_to_json(p)::text FROM identity.principal p WHERE id = $1::text::uuid",
    )
    .bind(user.to_string().as_str())
    .fetch_one(&mut client)
    .await
    .unwrap()
    .get(0);
    let first = issue_invitation(&mut client, PlatformComponent::Provisioning, &user)
        .await
        .unwrap();
    let second = issue_invitation(&mut client, PlatformComponent::Provisioning, &user)
        .await
        .unwrap();
    assert_ne!(first.secret(), second.secret());
    assert!(!format!("{first:?}").contains(first.secret()));
    let expires: String = sqlx::query("SELECT to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI') FROM identity.password_token WHERE token_hash = $1").bind(wamn_digest::bytes_sha256(first.secret().as_bytes()).to_string()).fetch_one(&mut client).await.unwrap().get(0);
    assert_eq!(first.expires_at(), expires);
    assert_eq!(
        establish_password(
            &mut client,
            &work,
            &other,
            first.secret(),
            password(),
            INVITATION_PURPOSE,
            None
        )
        .await
        .unwrap_err()
        .cause(),
        Some(RefusalCause::UnknownSecret)
    );
    let short = Password::new("short".into()).unwrap();
    assert_eq!(
        establish_password(
            &mut client,
            &work,
            &user,
            first.secret(),
            short,
            INVITATION_PURPOSE,
            None
        )
        .await
        .unwrap_err()
        .cause(),
        Some(RefusalCause::PasswordRule)
    );
    establish_password(
        &mut client,
        &work,
        &user,
        first.secret(),
        password(),
        INVITATION_PURPOSE,
        None,
    )
    .await
    .unwrap();
    for secret in [first.secret(), second.secret()] {
        assert_eq!(
            establish_password(
                &mut client,
                &work,
                &user,
                secret,
                password(),
                INVITATION_PURPOSE,
                None
            )
            .await
            .unwrap_err()
            .cause(),
            Some(RefusalCause::Consumed)
        );
    }
    assert_eq!(
        issue_invitation(&mut client, PlatformComponent::Provisioning, &user)
            .await
            .unwrap_err()
            .cause(),
        Some(RefusalCause::AlreadyEnrolled)
    );
    let after: String = sqlx::query(
        "SELECT row_to_json(p)::text FROM identity.principal p WHERE id = $1::text::uuid",
    )
    .bind(user.to_string().as_str())
    .fetch_one(&mut client)
    .await
    .unwrap()
    .get(0);
    assert_eq!(before, after);
    assert_eq!(membership, sqlx::query("SELECT row_to_json(m)::text FROM identity.project_env_membership m WHERE principal_id = $1::text::uuid").bind(user.to_string().as_str()).fetch_one(&mut client).await.unwrap().get::<String, _>(0));
    let authenticated = authenticate_password_with_event(
        &mut client,
        &work,
        "alice@example.invalid",
        password(),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(authenticated.principal().id(), &user);
    assert!(
        authenticate_password_with_event(
            &mut client,
            &work,
            "alice@example.invalid",
            Password::new("incorrect".into()).unwrap(),
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        authenticate_password_with_event(
            &mut client,
            &work,
            "unknown@example.invalid",
            password(),
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        authenticate_password_with_event(
            &mut client,
            &work,
            "bob@example.invalid",
            password(),
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    let row = sqlx::query("SELECT password_hash, created_by::text FROM identity.password_credential WHERE principal_id = $1::text::uuid").bind(user.to_string().as_str()).fetch_one(&mut client).await.unwrap();
    let hash: String = row.get(0);
    assert!(hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
    assert!(!hash.contains(PASSWORD));
    assert_eq!(row.get::<&str, _>(1), user.to_string().as_str());
    let rows = sqlx::query("SELECT token_hash, consumed_at IS NOT NULL, created_by::text FROM identity.password_token WHERE principal_id = $1::text::uuid").bind(user.to_string().as_str()).fetch_all(&mut client).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|r| r.get::<bool, _>(1) && r.get::<&str, _>(2) == actor.to_string().as_str())
    );
    assert!(rows.iter().any(
        |r| r.get::<&str, _>(0).parse::<wamn_digest::Digest>().unwrap()
            == wamn_digest::bytes_sha256(first.secret().as_bytes())
    ));
    let mut tx = client.begin().await.unwrap();
    org::deactivate_org_membership(&mut tx, &user, &org)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = client.begin().await.unwrap();
    org::reconcile_login(&mut tx, &user, &org).await.unwrap();
    tx.commit().await.unwrap();
    assert!(
        authenticate_password_with_event(
            &mut client,
            &work,
            "alice@example.invalid",
            password(),
            None
        )
        .await
        .unwrap()
        .is_none()
    );
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn invitation_expiry_type_purpose_and_transaction_rollback_refuse() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = common::system(&postgres).await;
    let mut client = connect(database.as_str()).await;
    let actor = provisioning_actor(&mut client).await;
    let user = new_user(&mut client, "expired").await;
    let work = password_work();
    let invitation = issue_invitation(&mut client, PlatformComponent::Provisioning, &user)
        .await
        .unwrap();
    sqlx::query("UPDATE identity.password_token SET expires_at = created_at + interval '1 microsecond' WHERE principal_id = $1::text::uuid").bind(user.to_string().as_str()).execute(&mut client).await.map(|result| result.rows_affected()).unwrap();
    assert_eq!(
        establish_password(
            &mut client,
            &work,
            &user,
            invitation.secret(),
            password(),
            INVITATION_PURPOSE,
            None
        )
        .await
        .unwrap_err()
        .cause(),
        Some(RefusalCause::Expired)
    );
    assert_eq!(
        issue_invitation(&mut client, PlatformComponent::Provisioning, &actor)
            .await
            .unwrap_err()
            .cause(),
        Some(RefusalCause::NoSuchAccount)
    );
    let error = sqlx::query(
        "INSERT INTO identity.password_token (token_hash, principal_id, purpose, expires_at) \
         VALUES ($1, $2, 'unknown-purpose', clock_timestamp() + interval '1 hour')",
    )
    .bind(wamn_digest::Digest::from([1u8; 32]).to_string())
    .bind(sqlx::types::Uuid::from(user))
    .execute(&mut client)
    .await
    .map(|result| result.rows_affected())
    .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("23514")
    );
    let invitation = issue_invitation(&mut client, PlatformComponent::Provisioning, &user)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE FUNCTION identity.refuse_consumption() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'test refusal'; END $$; CREATE TRIGGER test_refuse BEFORE UPDATE ON identity.password_token FOR EACH ROW EXECUTE FUNCTION identity.refuse_consumption()").execute(&mut client).await.map(drop).unwrap();
    assert_eq!(
        establish_password(
            &mut client,
            &work,
            &user,
            invitation.secret(),
            password(),
            INVITATION_PURPOSE,
            None
        )
        .await
        .unwrap_err()
        .error_type(),
        PasswordErrorType::Infrastructure
    );
    assert_eq!(
        sqlx::query("SELECT count(*) FROM identity.password_credential")
            .fetch_one(&mut client)
            .await
            .unwrap()
            .get::<i64, _>(0),
        0
    );
    sqlx::raw_sql("DROP TRIGGER test_refuse ON identity.password_token")
        .execute(&mut client)
        .await
        .map(drop)
        .unwrap();
    establish_password(
        &mut client,
        &work,
        &user,
        invitation.secret(),
        password(),
        INVITATION_PURPOSE,
        None,
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn concurrent_enrollment_creates_exactly_one_password() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = common::system(&postgres).await;
    let mut left = connect(database.as_str()).await;
    let mut right = connect(database.as_str()).await;
    let user = new_user(&mut left, "concurrent").await;
    let first = issue_invitation(&mut left, PlatformComponent::Provisioning, &user)
        .await
        .unwrap();
    let second = issue_invitation(&mut right, PlatformComponent::Provisioning, &user)
        .await
        .unwrap();
    let work = password_work();
    let (a, b) = tokio::join!(
        establish_password(
            &mut left,
            &work,
            &user,
            first.secret(),
            password(),
            INVITATION_PURPOSE,
            None
        ),
        establish_password(
            &mut right,
            &work,
            &user,
            second.secret(),
            Password::new("another uncommon passphrase".into()).unwrap(),
            INVITATION_PURPOSE,
            None
        )
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(
        a.err().or(b.err()).unwrap().error_type(),
        PasswordErrorType::Refused
    );
    assert_eq!(
        sqlx::query("SELECT count(*) FROM identity.password_credential")
            .fetch_one(&mut left)
            .await
            .unwrap()
            .get::<i64, _>(0),
        1
    );
    assert_eq!(
        sqlx::query("SELECT count(*) FROM identity.password_token WHERE consumed_at IS NULL")
            .fetch_one(&mut left)
            .await
            .unwrap()
            .get::<i64, _>(0),
        0
    );
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn reset_consumes_email_credentials_and_revokes_renewal_but_preserves_pat() {
    use crate::authentication_event::{ClientAddress, Event, EventType, Outcome};
    use crate::identity::{password::issue_reset, password_login};
    use crate::{identity::issuer::Issuer, password_requests};

    let system = wamn_test_infrastructure::database::system().await.unwrap();
    let database =
        wamn_test_infrastructure::database::database_admin_url(&system.postgres, &system.database)
            .unwrap();
    let mut client = connect(database.as_str()).await;
    let user = new_user(&mut client, "reset-user").await;
    let other = new_user(&mut client, "reset-other").await;
    let mut issuer = system.admin().await.unwrap();
    sqlx::raw_sql("SET ROLE wamn_identity_issuer")
        .execute(&mut issuer)
        .await
        .unwrap();
    let work = password_work();
    let invitation = issue_invitation(&mut client, PlatformComponent::Provisioning, &user)
        .await
        .unwrap();
    establish_password(
        &mut issuer,
        &work,
        &user,
        invitation.secret(),
        password(),
        INVITATION_PURPOSE,
        None,
    )
    .await
    .unwrap();
    let mut tx = client.begin().await.unwrap();
    let renewal = password_login::create_login(&mut tx, &user, "https://reset.invalid", "widgets")
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    let first = issue_reset(
        &mut client,
        PlatformComponent::Provisioning,
        &user,
        "reset-user@example.invalid",
    )
    .await
    .unwrap();
    let second = issue_reset(
        &mut client,
        PlatformComponent::Provisioning,
        &user,
        "reset-user@example.invalid",
    )
    .await
    .unwrap();
    assert!(
        establish_password(
            &mut client,
            &work,
            &other,
            first.secret(),
            password(),
            RESET_PURPOSE,
            None
        )
        .await
        .is_err()
    );
    assert!(
        establish_password(
            &mut client,
            &work,
            &user,
            first.secret(),
            password(),
            INVITATION_PURPOSE,
            None
        )
        .await
        .is_err()
    );
    let replacement = || Password::new("the new long replacement password".into()).unwrap();
    let email = "reset-user@example.invalid";
    let mut event = Event::new(
        EventType::PasswordReset,
        ClientAddress::Socket("192.0.2.11".parse().unwrap()),
    );
    event.attempted_email(email);
    password_requests::reset(
        &mut Issuer(&mut issuer),
        &work,
        email,
        first.secret(),
        "the new long replacement password".into(),
        &mut event,
    )
    .await
    .unwrap();
    let (outcome, principal, attempted_email): (String, sqlx::types::Uuid, String) =
        sqlx::query_as(
            "SELECT outcome, principal_id, attempted_email
         FROM identity.authentication_event WHERE event_type = 'password_reset'",
        )
        .fetch_one(&mut client)
        .await
        .unwrap();
    assert_eq!(outcome, Outcome::Succeeded.code());
    assert_eq!(principal, sqlx::types::Uuid::from(user));
    assert_eq!(attempted_email, email);
    assert!(
        establish_password(
            &mut client,
            &work,
            &user,
            first.secret(),
            replacement(),
            RESET_PURPOSE,
            None
        )
        .await
        .is_err()
    );
    assert!(
        establish_password(
            &mut client,
            &work,
            &user,
            second.secret(),
            replacement(),
            RESET_PURPOSE,
            None
        )
        .await
        .is_err()
    );
    assert!(
        authenticate_password_with_event(
            &mut client,
            &work,
            "reset-user@example.invalid",
            password(),
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        authenticate_password_with_event(
            &mut client,
            &work,
            "reset-user@example.invalid",
            replacement(),
            None
        )
        .await
        .unwrap()
        .is_some()
    );
    let principal_id = sqlx::types::Uuid::from(user);
    let mut observer =
        wamn_test_infrastructure::database::observer(&system.postgres, &system.database)
            .await
            .unwrap();
    let history: Vec<(sqlx::types::Uuid, String, String, bool)> = sqlx::query_as(
        "SELECT changed_by, type, operation,
             NOT (before ? 'password_hash' OR after ? 'password_hash')
         FROM identity.password_credential_history
         WHERE row_key = jsonb_build_object('principal_id', $1::uuid)
         ORDER BY position",
    )
    .bind(principal_id)
    .fetch_all(&mut observer)
    .await
    .unwrap();
    assert!(
        history
            .iter()
            .map(|(actor, event_type, operation, without_hash)| (
                *actor,
                event_type.as_str(),
                operation.as_str(),
                *without_hash
            ))
            .eq([
                (principal_id, "insert", "admin:password-enroll", true),
                (principal_id, "update", "admin:password-reset", true),
            ]),
        "{history:?}"
    );
    let mut tx = client.begin().await.unwrap();
    assert!(
        password_login::authenticate_renewal(
            &mut tx,
            &user,
            "https://reset.invalid",
            "widgets",
            renewal.secret(),
            &mut Event::new(
                EventType::SessionRenew,
                ClientAddress::Socket("192.0.2.11".parse().unwrap()),
            ),
        )
        .await
        .unwrap()
        .is_none()
    );
    tx.commit().await.unwrap();
    sqlx::query(
        "UPDATE identity.principal SET email='replacement@example.invalid' WHERE id=$1::text::uuid",
    )
    .bind(user.to_string().as_str())
    .execute(&mut client)
    .await
    .map(|result| result.rows_affected())
    .unwrap();
    assert!(
        issue_reset(
            &mut client,
            PlatformComponent::Provisioning,
            &user,
            "reset-user@example.invalid"
        )
        .await
        .is_err()
    );
    let expired = issue_reset(
        &mut client,
        PlatformComponent::Provisioning,
        &user,
        "replacement@example.invalid",
    )
    .await
    .unwrap();
    sqlx::raw_sql("UPDATE identity.password_token SET expires_at=created_at+interval '1 microsecond' WHERE purpose='reset'").execute(&mut client).await.map(drop).unwrap();
    assert!(
        establish_password(
            &mut client,
            &work,
            &user,
            expired.secret(),
            replacement(),
            RESET_PURPOSE,
            None
        )
        .await
        .is_err()
    );
}
