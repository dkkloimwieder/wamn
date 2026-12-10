//! The caller of a transaction: a bound caller holds for its own transaction
//! only, a login with no caller resolves its principal through
//! `platform.login_principal`, and the row rules, stamps and history read it.

use sqlx::Connection as _;
use sqlx::types::Uuid;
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

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn with_no_caller_and_no_login_principal_row_rules_refuse() -> anyhow::Result<()> {
    let project = database::project().await?;
    let mut admin = project.admin().await?;
    let mut seed = admin.begin().await?;
    wamn_postgres::bind_platform_principal(&mut seed, PlatformComponent::ApplyPackage).await?;
    sqlx::raw_sql(
        "INSERT INTO catalog.package (package_id, package_version) VALUES ('probe', '1.0.0')",
    )
    .execute(&mut *seed)
    .await?;
    seed.commit().await?;
    let login = WorkloadRoleFamily::App.login_name();
    let mut app = wamn_postgres::connect(project.login_url(login)?.as_str()).await?;
    let count = "SELECT count(*) FROM catalog.package";
    let hidden: i64 = sqlx::query_scalar(count).fetch_one(&mut app).await?;
    assert_eq!(hidden, 0, "the row rule admits a login with no caller");

    // A login row is the caller of a transaction that sets none.
    sqlx::query(
        "INSERT INTO platform.login_principal (login, principal_id) \
         VALUES ($1, wamn_authority.platform_principal('wamn:executor'))",
    )
    .bind(login)
    .execute(&mut admin)
    .await?;
    let visible: i64 = sqlx::query_scalar(count).fetch_one(&mut app).await?;
    assert_eq!(visible, 1, "the row rule refuses the login's own principal");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_statement_after_its_transaction_ended_sees_no_caller() -> anyhow::Result<()> {
    let project = database::project().await?;
    let login = WorkloadRoleFamily::App.login_name();
    let mut app = wamn_postgres::connect(project.login_url(login)?.as_str()).await?;
    let principal = wamn_test_infrastructure::identity::platform_principal_id(
        &mut app,
        &PlatformComponent::Executor.principal_name(),
    )
    .await?;
    let mut transaction = app.begin().await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction,
        &principal,
        "viewer",
        "orders",
        Some("orders:order/place@1.0.0"),
        Some("runner-1"),
    )
    .await?;
    transaction.commit().await?;
    let caller: (Option<Uuid>, Option<String>, Option<String>, bool) = sqlx::query_as(
        "SELECT wamn_authority.current_principal_id(), wamn_authority.current_role(), \
                wamn_authority.current_app(), wamn_authority.current_identity() IS NULL",
    )
    .fetch_one(&mut app)
    .await?;
    assert_eq!(caller, (None, None, None, true));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn history_and_stamps_record_the_bound_caller_in_both_databases() -> anyhow::Result<()> {
    const OPERATION: &str = "admin:caller-test";

    let project = database::project().await?;
    let mut admin = project.admin().await?;
    let principal = wamn_test_infrastructure::identity::platform_principal_id(
        &mut admin,
        &PlatformComponent::Executor.principal_name(),
    )
    .await?;
    let mut transaction = admin.begin().await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction,
        &principal,
        "",
        "fixture",
        Some(OPERATION),
        None,
    )
    .await?;
    sqlx::raw_sql(
        "INSERT INTO catalog.package (package_id, package_version) VALUES ('probe', '1.0.0')",
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    let stamps: (Uuid, Uuid) = sqlx::query_as(
        "SELECT created_by, updated_by FROM catalog.package WHERE package_id = 'probe'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(stamps, (Uuid::from(principal), Uuid::from(principal)));
    let history: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT changed_by, operation FROM catalog.package_history \
         WHERE after ->> 'package_id' = 'probe'",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(history, [(Uuid::from(principal), OPERATION.to_owned())]);

    let system = database::system().await?;
    let mut admin = system.admin().await?;
    let principal = wamn_test_infrastructure::identity::platform_principal_id(
        &mut admin,
        &PlatformComponent::IdentityService.principal_name(),
    )
    .await?;
    let mut transaction = admin.begin().await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction,
        &principal,
        "",
        "",
        Some(OPERATION),
        None,
    )
    .await?;
    sqlx::raw_sql("UPDATE registry.meta SET platform_domain = 'caller.example'")
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    let updated_by: Uuid = sqlx::query_scalar("SELECT updated_by FROM registry.meta")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(updated_by, Uuid::from(principal));
    Ok(())
}
