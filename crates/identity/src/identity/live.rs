//! Real-PostgreSQL test for the platform identity core.

use sqlx::{Connection as _, Row as _};

use wamn_authentication::identity_error::IdentityErrorType;
use wamn_identity_protocol::PrincipalId;
use wamn_principal::PlatformComponent;

use super::{
    create_or_reuse_user, grant_project_env_membership, org, resolve_principal,
    revoke_project_env_membership,
};
use wamn_test_infrastructure::identity as common;

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn platform_identity_round_trip_on_postgres() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let url = common::system(&postgres).await;
    let mut client = wamn_postgres::connect(url.as_str())
        .await
        .expect("connect platform identity test database");
    let provisioning = provisioning_principal_is_seeded(&mut client).await;
    unbound_identity_writes_refuse(&mut client).await;
    // The fixture is platform setup, so it writes as wamn:provisioning.
    sqlx::query("INSERT INTO platform.login_principal(login,principal_id) VALUES(current_user,wamn_authority.platform_principal($1))")
        .bind(PlatformComponent::Provisioning.principal_name())
        .execute(&mut client)
        .await
        .expect("map the native fixture login");

    sqlx::raw_sql(sqlx::AssertSqlSafe(
        ("INSERT INTO registry.org (id) \
             VALUES ('demo'); \
             INSERT INTO registry.project (org, id) VALUES ('demo', 'widgets');")
            .to_string(),
    ))
    .execute(&mut client)
    .await
    .map(drop)
    .expect("seed registered project");
    platform_principal_constraint_refuses_other_rows(&mut client).await;

    let user = create_or_reuse_user(&mut client, "author@example.com", "Widget Author")
        .await
        .expect("create user principal")
        .principal_id;
    let org = "demo".parse().unwrap();
    let project = "widgets".parse().unwrap();
    org::activate_org_membership(&mut client, &user, &org)
        .await
        .expect("active org membership fixture");

    one_address_admits_one_user(&mut client).await;

    sqlx::raw_sql(sqlx::AssertSqlSafe(
        ("INSERT INTO registry.org (id) \
             VALUES ('other'); \
             INSERT INTO registry.project (org, id) \
             VALUES ('demo', 'inventory'), ('other', 'widgets'); \
             SELECT registry.provision_env(id, env) \
             FROM registry.org CROSS JOIN (VALUES ('dev'), ('prod')) AS envs(env); \
             INSERT INTO registry.project_env \
               (org, env, project, instance_suffix) \
             SELECT p.org, e.env, p.id, 'a1b2c3d4' \
             FROM registry.project p JOIN registry.env e ON p.org = e.org; \
             UPDATE registry.project_env SET active = false \
             WHERE org = 'demo' AND project = 'inventory' AND env = 'prod';")
            .to_string(),
    ))
    .execute(&mut client)
    .await
    .map(drop)
    .expect("seed distinct registered project-environments");
    let env = "dev".parse().unwrap();
    org::grant_project_admin(&mut client, &user, &org, &project, &env)
        .await
        .expect("grant project administration");
    let stamped: bool = sqlx::query_scalar(
        "SELECT p.created_by = $2 AND p.updated_by = $2
             AND r.created_by = $2 AND r.updated_by = $2
         FROM identity.principal p JOIN identity.project_role r ON r.principal_id = p.id
         WHERE p.id = $1",
    )
    .bind(sqlx::types::Uuid::from(user))
    .bind(sqlx::types::Uuid::from(provisioning))
    .fetch_one(&mut client)
    .await
    .expect("read principal and role stamps");
    assert!(stamped, "the principal and role stamp wamn:provisioning");
    project_delete_refuses_when_referenced(&mut client, project.as_str()).await;
    org::revoke_project_admin(&mut client, &user, &org, &project, &env)
        .await
        .expect("clear the administration grant before testing membership");

    project_env_membership_round_trip(&mut client, &user).await;
    project_delete_refuses_when_referenced(&mut client, "inventory").await;

    let mut tx = client.begin().await.unwrap();
    org::deactivate_org_membership(&mut tx, &user, &org)
        .await
        .unwrap();
    org::deactivate_org_membership(&mut tx, &user, &"other".parse().unwrap())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = client.begin().await.unwrap();
    org::reconcile_login(&mut tx, &user, &org).await.unwrap();
    tx.commit().await.unwrap();
    let active: bool = sqlx::query_scalar("SELECT active FROM identity.principal WHERE id = $1")
        .bind(sqlx::types::Uuid::from(user))
        .fetch_one(&mut client)
        .await
        .expect("read the retained user");
    assert!(!active);
    let resolved = resolve_principal(&mut client, &user)
        .await
        .expect("resolve the disabled user")
        .expect("the disabled user remains resolvable");
    assert_eq!(resolved.id(), &user);

    sqlx::raw_sql(sqlx::AssertSqlSafe(
        ("DROP SCHEMA identity CASCADE; \
             DROP SCHEMA provisioning CASCADE; \
             DROP SCHEMA registry CASCADE;")
            .to_string(),
    ))
    .execute(&mut client)
    .await
    .map(drop)
    .expect("remove platform identity test schemas");
    drop(client);
}

/// PostgreSQL refuses duplicate email addresses even when subjects differ.
async fn one_address_admits_one_user(client: &mut sqlx::PgConnection) {
    let user = create_or_reuse_user(client, "case.fold@example.invalid", "Case Fold First")
        .await
        .expect("create the first user of the address");
    let error = sqlx::query(
        "INSERT INTO identity.principal (type, subject, email, display_name)
         SELECT 'user', 'case-fold-second', email, 'Case Fold Second'
         FROM identity.principal WHERE id = $1",
    )
    .bind(sqlx::types::Uuid::from(user.principal_id))
    .execute(client)
    .await
    .expect_err("one address admits one user");
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("23505")
    );
}

/// A grant protects its environment, and the deployment protects its project.
async fn project_delete_refuses_when_referenced(client: &mut sqlx::PgConnection, project: &str) {
    for statement in [
        "DELETE FROM registry.project_env WHERE org='demo' AND project=$1 AND env='dev'",
        "DELETE FROM registry.project WHERE org='demo' AND id=$1",
    ] {
        let error = sqlx::query(statement)
            .bind(project)
            .execute(&mut *client)
            .await
            .expect_err("a referenced project or environment cannot be deleted");
        assert_eq!(
            error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref(),
            Some("23001"),
            "{error}"
        );
    }
}

async fn has_project_access(
    client: &mut sqlx::PgConnection,
    principal: &PrincipalId,
    org: &str,
    project: &str,
    env: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT identity.has_project_access($1, $2, $3, $4)")
        .bind(sqlx::types::Uuid::from(*principal))
        .bind(org)
        .bind(env)
        .bind(project)
        .fetch_one(client)
        .await
}

async fn project_env_membership_round_trip(client: &mut sqlx::PgConnection, user: &PrincipalId) {
    let other_user = create_or_reuse_user(client, "other@example.com", "Other User")
        .await
        .expect("create another user")
        .principal_id;
    for (principal, org) in [(user, "demo"), (user, "other"), (&other_user, "demo")] {
        org::activate_org_membership(client, principal, &org.parse().unwrap())
            .await
            .expect("active org membership fixture");
    }
    assert!(
        !has_project_access(client, user, "demo", "widgets", "dev")
            .await
            .expect("read membership before grant")
    );

    for _ in 0..2 {
        grant_project_env_membership(
            client,
            user,
            &"demo".parse().unwrap(),
            &"widgets".parse().unwrap(),
            &"dev".parse().unwrap(),
        )
        .await
        .expect("grant user membership idempotently");
    }
    let stored = sqlx::query(
        "SELECT principal_id::text, count(*) OVER () \
             FROM identity.project_env_membership",
    )
    .fetch_one(&mut *client)
    .await
    .expect("read the stored grant");
    assert_eq!(stored.get::<String, _>(0), user.to_string().as_str());
    assert_eq!(stored.get::<i64, _>(1), 1);
    let stamped: bool = sqlx::query(
        "SELECT created_by = updated_by AND created_by = (SELECT wamn_authority.current_principal_id()) \
             FROM identity.project_env_membership",
    )
    .fetch_one(&mut *client)
    .await
    .expect("read the grant stamps")
    .get(0);
    assert!(
        stamped,
        "the grant stamps the bound wamn:provisioning actor"
    );
    assert!(
        has_project_access(client, user, "demo", "widgets", "dev")
            .await
            .expect("new grant confers project access")
    );

    let other_memberships = [
        (&other_user, "demo", "widgets", "dev"),
        (user, "other", "widgets", "dev"),
        (user, "demo", "inventory", "dev"),
        (user, "demo", "widgets", "prod"),
    ];
    for (principal, org, project, env) in other_memberships {
        assert!(
            !has_project_access(client, principal, org, project, env)
                .await
                .expect("read another principal or environment")
        );
    }
    for (project, env) in [("widgets", "missing"), ("inventory", "prod")] {
        assert_eq!(
            grant_project_env_membership(
                client,
                user,
                &"demo".parse().unwrap(),
                &project.parse().unwrap(),
                &env.parse().unwrap()
            )
            .await
            .expect_err("missing or inactive deployments refuse new memberships")
            .error_type(),
            IdentityErrorType::NotFound
        );
    }

    for (principal, org, project, env) in other_memberships {
        grant_project_env_membership(
            client,
            principal,
            &org.parse().unwrap(),
            &project.parse().unwrap(),
            &env.parse().unwrap(),
        )
        .await
        .expect("grant independent memberships before revocation");
    }
    assert!(
        revoke_project_env_membership(
            client,
            user,
            &"demo".parse().unwrap(),
            &"widgets".parse().unwrap(),
            &"dev".parse().unwrap()
        )
        .await
        .expect("revoke membership")
    );
    assert!(
        !has_project_access(client, user, "demo", "widgets", "dev")
            .await
            .unwrap(),
        "revocation removes project access"
    );
    assert!(
        !revoke_project_env_membership(
            client,
            user,
            &"demo".parse().unwrap(),
            &"widgets".parse().unwrap(),
            &"dev".parse().unwrap()
        )
        .await
        .expect("repeat revocation harmlessly")
    );
    for (principal, org, project, env) in other_memberships {
        assert!(
            has_project_access(client, principal, org, project, env)
                .await
                .expect("revocation preserves every other principal and environment")
        );
    }

    // Give this principal only the foreign key reference under test.
    let member = create_or_reuse_user(client, "env-member@example.com", "Env Member")
        .await
        .expect("create a principal with no existing references");
    let member_id = sqlx::types::Uuid::from(member.principal_id);
    sqlx::query(
        "INSERT INTO identity.project_env_membership (principal_id, org, project, env) \
         VALUES ($1, 'demo', 'widgets', 'dev')",
    )
    .bind(member_id)
    .execute(&mut *client)
    .await
    .expect("seed the principal's sole reference");
    let error = sqlx::query("DELETE FROM identity.principal WHERE id = $1")
        .bind(member_id)
        .execute(&mut *client)
        .await
        .expect_err("a principal with an env membership cannot be deleted");
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("23001"),
        "{error}"
    );
}

/// The seeded wamn:provisioning principal stamps itself.
async fn provisioning_principal_is_seeded(client: &mut sqlx::PgConnection) -> PrincipalId {
    let component = PlatformComponent::Provisioning;
    let id: PrincipalId = wamn_test_infrastructure::identity::platform_principal_id(
        client,
        &component.principal_name(),
    )
    .await
    .unwrap();
    let row = sqlx::query(
        "SELECT subject, display_name, created_by::text, updated_by::text, type \
             FROM identity.principal WHERE id = $1::text::uuid",
    )
    .bind(id.to_string().as_str())
    .fetch_one(&mut *client)
    .await
    .expect("read the seeded wamn:provisioning row");
    assert_eq!(row.get::<String, _>(0), component.principal_name());
    assert_eq!(row.get::<String, _>(1), component.principal_name());
    assert_eq!(row.get::<String, _>(2), id.to_string().as_str());
    assert_eq!(row.get::<String, _>(3), id.to_string().as_str());
    assert_eq!(row.get::<String, _>(4), "platform");
    let principal = resolve_principal(client, &id)
        .await
        .expect("resolve the platform principal")
        .expect("the platform principal is stored");
    assert_eq!(principal.id(), &id);
    id
}

/// A write to an identity authority relation with no bound actor raises
/// SQLSTATE 55000 with the message actor-required. The stamp trigger runs
/// before every constraint, so the rows need no valid references.
async fn unbound_identity_writes_refuse(client: &mut sqlx::PgConnection) {
    const PRINCIPAL: &str = "00000000-0000-4000-8000-0000000000f1";
    for statement in [
        "INSERT INTO identity.principal (type, subject, display_name) \
         VALUES ('user', 'unbound', 'Unbound')"
            .to_owned(),
        format!(
            "INSERT INTO identity.project_role (principal_id, org, project, env, role) \
             VALUES ('{PRINCIPAL}', 'demo', 'widgets','dev', 'unbound')"
        ),
        format!(
            "INSERT INTO identity.project_env_membership (principal_id, org, project, env) \
             VALUES ('{PRINCIPAL}', 'demo', 'widgets', 'dev')"
        ),
        "UPDATE identity.principal SET display_name = 'Unbound'".to_owned(),
    ] {
        let error = sqlx::query(sqlx::AssertSqlSafe((statement.as_str()).to_string()))
            .execute(&mut *client)
            .await
            .map(|result| result.rows_affected())
            .expect_err("a write with no bound actor must refuse");
        assert_eq!(
            error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref(),
            Some("55000"),
            "{statement}"
        );
    }
}

/// `principal_platform_principal_check` reserves the platform principal rows
/// and their `wamn:` names.
///
/// The last row checks that a user needs an email.
async fn platform_principal_constraint_refuses_other_rows(client: &mut sqlx::PgConnection) {
    const OTHER: &str = "00000000-0000-4000-8000-0000000000f2";
    const ADDRESS: Option<&str> = Some("refused@example.invalid");
    let provisioning = PlatformComponent::Provisioning;
    let executor = PlatformComponent::Executor;
    let executor_id = wamn_test_infrastructure::identity::platform_principal_id(
        client,
        &executor.principal_name(),
    )
    .await
    .unwrap();
    let provisioning_id = wamn_test_infrastructure::identity::platform_principal_id(
        client,
        &provisioning.principal_name(),
    )
    .await
    .unwrap();
    for (type_, id, subject, email, display_name) in [
        (
            "platform",
            OTHER.parse::<PrincipalId>().unwrap(),
            provisioning.principal_name().as_str(),
            None,
            provisioning.principal_name().as_str(),
        ),
        (
            "platform",
            executor_id,
            provisioning.principal_name().as_str(),
            None,
            provisioning.principal_name().as_str(),
        ),
        (
            "platform",
            executor_id,
            executor.principal_name().as_str(),
            None,
            executor.principal_name().as_str(),
        ),
        (
            "platform",
            provisioning_id,
            provisioning.principal_name().as_str(),
            None,
            "Provisioning",
        ),
        (
            "user",
            OTHER.parse::<PrincipalId>().unwrap(),
            "user",
            ADDRESS,
            "wamn:user",
        ),
        (
            "user",
            OTHER.parse::<PrincipalId>().unwrap(),
            provisioning.principal_name().as_str(),
            ADDRESS,
            "User",
        ),
        (
            "user",
            OTHER.parse::<PrincipalId>().unwrap(),
            "mailless",
            None,
            "Mailless",
        ),
    ] {
        let error = sqlx::query(
            "INSERT INTO identity.principal (id, type, subject, email, display_name) \
                 VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(sqlx::types::Uuid::from(id))
        .bind(type_)
        .bind(subject)
        .bind(email)
        .bind(display_name)
        .execute(&mut *client)
        .await
        .map(|result| result.rows_affected())
        .expect_err("the principal CHECKs must refuse this row");
        assert_eq!(
            error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref(),
            Some("23514"),
            "{type_} {id} {subject} {display_name}"
        );
    }
}
