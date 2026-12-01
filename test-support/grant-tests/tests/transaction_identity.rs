//! The identity of a project database transaction: a bound identity holds for
//! its own transaction only, and the migration and platform logins resolve
//! theirs through `platform.login_principal`.

use sqlx::Connection as _;
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_principal::PlatformComponent;
use wamn_test_infrastructure::database;

/// The principal, application and operation that the current transaction acts as.
const CURRENT: &str = "SELECT principal_id::text, app, operation \
                       FROM wamn_authority.current_identity() WHERE principal_id IS NOT NULL";

type Identity = Option<(String, String, Option<String>)>;

async fn current(connection: &mut sqlx::PgConnection) -> anyhow::Result<Identity> {
    Ok(sqlx::query_as(CURRENT).fetch_optional(connection).await?)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_bound_identity_holds_for_its_own_transaction_only() -> anyhow::Result<()> {
    let project = database::project().await?;
    let login = WorkloadRoleFamily::App.login_name();
    let mut connection = wamn_postgres::connect(project.login_url(login)?.as_str()).await?;
    let principal = wamn_test_infrastructure::identity::platform_principal_id(
        &mut connection,
        &PlatformComponent::Executor.principal_name(),
    )
    .await?;
    for (app, operation) in [
        ("orders", "orders:order/place@1.0.0"),
        ("billing", "billing:invoice/send@1.0.0"),
    ] {
        let mut transaction = connection.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction,
            &principal,
            "viewer",
            app,
            Some(operation),
            None,
        )
        .await?;
        assert_eq!(
            current(&mut transaction).await?,
            Some((
                principal.to_string(),
                app.to_owned(),
                Some(operation.to_owned())
            ))
        );
        transaction.commit().await?;
        // The next transaction on the same connection carries no identity.
        let mut next = connection.begin().await?;
        assert_eq!(current(&mut next).await?, None, "{app}");
        next.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn migration_and_platform_logins_resolve_their_principal_by_login() -> anyhow::Result<()> {
    let project = database::project().await?;
    let mut admin = project.admin().await?;
    let bound = wamn_test_infrastructure::identity::platform_principal_id(
        &mut admin,
        &PlatformComponent::AuditRetention.principal_name(),
    )
    .await?;
    for family in WorkloadRoleFamily::ALL {
        let login = family.login_name();
        let mut actor = wamn_postgres::connect(project.login_url(login)?.as_str()).await?;
        let resolved = current(&mut actor).await?;
        if !matches!(
            family,
            WorkloadRoleFamily::Migration | WorkloadRoleFamily::Platform
        ) {
            assert_eq!(resolved, None, "{login}");
            continue;
        }
        let (principal, _, _) = resolved.unwrap_or_else(|| panic!("{login} resolves no identity"));
        let seeded: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM platform.\"user\" WHERE id = $1::text::uuid AND type = 'platform')",
        )
        .bind(&principal)
        .fetch_one(&mut admin)
        .await?;
        assert!(
            seeded,
            "{login} resolves {principal} with no platform user row"
        );

        // A bound identity takes the place of the login's principal.
        let mut transaction = actor.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction,
            &bound,
            "",
            "retention",
            None,
            None,
        )
        .await?;
        let (principal, _, _) = current(&mut transaction).await?.unwrap();
        assert_eq!(principal, bound.to_string(), "{login}");
        transaction.rollback().await?;
    }
    Ok(())
}
