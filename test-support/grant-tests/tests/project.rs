//! Every restricted login of a project database is refused all it was not granted.

pub mod common;

use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_test_infrastructure::database::{self, PASSWORD, Project, execute};

/// Log in as `login`, then check its catalog-derived refusals and the `contract` actions.
async fn login_refusals(
    project: &Project,
    login: &str,
    replication: bool,
    contract: &[String],
) -> anyhow::Result<usize> {
    let mut admin = project.admin().await?;
    common::assert_unelevated(&mut admin, login, replication).await?;
    let mut actor = common::log_in(&project.login_url(login)?).await?;
    common::assert_login_refusals(
        &mut admin,
        &project.postgres,
        login,
        PASSWORD,
        &mut actor,
        contract,
    )
    .await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn migration_login_refusals() -> anyhow::Result<()> {
    let project = database::project().await?;
    let login = WorkloadRoleFamily::Migration.login_name();
    let mut actor = common::log_in(&project.login_url(login)?).await?;
    wamn_postgres::migration_scope::require_project_login(&mut actor).await?;
    let checked = login_refusals(&project, login, false, &[]).await?;
    common::assert_mapped_logins_are_platform_components(&mut project.admin().await?).await?;
    println!("{login}: {checked} refused actions");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn numbering_sets_require_the_bound_application_and_operation() -> anyhow::Result<()> {
    use sqlx::Connection as _;
    use sqlx::types::Uuid;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_routes::{HostOperation, HostRouteSet};

    let project = database::project().await?;
    let mut admin = project.admin().await?;
    let principal = wamn_test_infrastructure::identity::platform_principal_id(
        &mut admin,
        "wamn:provisioning",
    )
    .await?;
    let mut seed = provisioning_transaction(&mut admin).await?;
    let source = "PO-{seq:n}-{seq:batch,per=customer}";
    let sequence: Uuid = sqlx::query_scalar(
        "INSERT INTO platform.number_sequence (app, name, pattern, pattern_parts)
         VALUES ('receiving', 'orders', $1, $2::text::jsonb) RETURNING id",
    )
    .bind(source)
    .bind(wamn_number_pattern::postgres_parts(&wamn_number_pattern::parse(source)?).to_string())
    .fetch_one(&mut *seed)
    .await?;
    seed.commit().await?;

    let operation = |route| {
        HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == route)
            .expect("the numbering route is registered")
            .1
            .operation
            .as_str()
    };
    let counter = operation(HostOperation::NumberCounterSet);
    let pattern = operation(HostOperation::NumberSequenceSet);
    let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
    let mut guest = common::log_in(&login).await?;
    for statement in [
        "SELECT platform.bump_counter($1, 'n', '')",
        "SELECT platform.assign_counter($1, 'batch', 'customer')",
    ] {
        let mut transaction = guest.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction, &principal, "", "shipping", None, None,
        )
        .await?;
        let error = sqlx::query(statement)
            .bind(sequence)
            .execute(&mut *transaction)
            .await
            .expect_err("the numbering functions must refuse another application's sequence");
        assert_eq!(common::sqlstate(&error).as_deref(), Some("42704"));
        transaction.rollback().await?;
    }
    for (key, sqlstate) in [(None, "22004"), (Some(""), "22023")] {
        let mut transaction = guest.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction, &principal, "", "receiving", None, None,
        )
        .await?;
        let error = sqlx::query("SELECT platform.assign_counter($1, 'batch', $2)")
            .bind(sequence)
            .bind(key)
            .execute(&mut *transaction)
            .await
            .expect_err("a per-key counter requires a nonempty key");
        assert_eq!(common::sqlstate(&error).as_deref(), Some(sqlstate));
        transaction.rollback().await?;
    }
    let proposed = "ORDER-{seq:n}-{seq:batch,per=customer}";
    let proposed_parts =
        wamn_number_pattern::postgres_parts(&wamn_number_pattern::parse(proposed)?).to_string();
    for (statement, required, other) in [
        (
            "SELECT platform.set_pattern(
                $1, $2, $3::text::jsonb, ARRAY['n'], ARRAY['batch']
             )",
            pattern,
            counter,
        ),
        ("SELECT platform.set_counter($1, 'n', '', 7)", counter, pattern),
    ] {
        let query = || {
            let query = sqlx::query(statement).bind(sequence);
            if required == pattern {
                query.bind(proposed).bind(proposed_parts.as_str())
            } else {
                query
            }
        };
        for (app, bound) in [
            ("receiving", Some(other)),
            ("shipping", Some(required)),
            ("receiving", None),
        ] {
            let mut transaction = guest.begin().await?;
            wamn_postgres::bind_transaction_identity(
                &mut transaction, &principal, "", app, bound, None,
            )
            .await?;
            let error = query()
                .execute(&mut *transaction)
                .await
                .expect_err("the bound application and operation must both match");
            assert_eq!(common::sqlstate(&error).as_deref(), Some("42501"));
            transaction.rollback().await?;
        }

        let mut transaction = guest.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction, &principal, "", "receiving", Some(required), None,
        )
        .await?;
        query()
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
    }

    let mut transaction = guest.begin().await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction, &principal, "", "receiving", Some(counter), None,
    )
    .await?;
    sqlx::query("SELECT platform.set_counter($1, 'n', '', 13)")
        .bind(sequence)
        .execute(&mut *transaction)
        .await?;
    transaction.rollback().await?;

    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let (pattern, value, last_issued): (String, i64, Option<i64>) = sqlx::query_as(
        "SELECT s.pattern, c.next_value, c.last_issued
         FROM platform.number_sequence AS s
         JOIN platform.number_counter AS c ON c.sequence_id = s.id
         WHERE s.id = $1 AND c.counter = 'n' AND c.key_value = ''",
    )
    .bind(sequence)
    .fetch_one(&mut observer)
    .await?;
    assert_eq!(pattern, proposed);
    assert_eq!(value, 7);
    assert_eq!(last_issued, None);

    let has_sequence_rights: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM pg_sequences AS s
             WHERE s.schemaname = 'platform' AND starts_with(s.sequencename::text, 'number_counter_')
               AND has_sequence_privilege($1::name, format('%I.%I', s.schemaname, s.sequencename),
                                          'USAGE, SELECT, UPDATE')
         )",
    )
    .bind(WorkloadRoleFamily::App.login_name())
    .fetch_one(&mut observer)
    .await?;
    assert!(!has_sequence_rights);

    let mut transaction = guest.begin().await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction, &principal, "", "receiving", None, None,
    )
    .await?;
    let issued: i64 = sqlx::query_scalar("SELECT platform.bump_counter($1, 'n', '')")
        .bind(sequence)
        .fetch_one(&mut *transaction)
        .await?;
    assert_eq!(issued, 7);
    transaction.commit().await?;

    let mut snapshot = observer
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    sqlx::query("SELECT pg_current_snapshot()")
        .execute(&mut *snapshot)
        .await?;
    let mut transaction = guest.begin().await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction, &principal, "", "receiving", Some(counter), None,
    )
    .await?;
    sqlx::query("SELECT platform.set_counter($1, 'n', '', 20)")
        .bind(sequence)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    let (legacy, last_issued, next): (i64, Option<i64>, i64) = sqlx::query_as(
        "SELECT value, last_issued, next_value FROM platform.number_counter
         WHERE sequence_id = $1 AND counter = 'n' AND key_value = ''",
    )
    .bind(sequence)
    .fetch_one(&mut *snapshot)
    .await?;
    assert_eq!(legacy - 1, issued);
    assert_eq!(last_issued, Some(issued));
    assert_eq!(next, 20);
    snapshot.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn app_login_refusals() -> anyhow::Result<()> {
    use sqlx::Connection as _;

    let project = database::project().await?;
    let login = WorkloadRoleFamily::App.login_name();
    let mut admin = project.admin().await?;
    common::assert_no_grant_options(&mut admin, login).await?;
    let reached = common::mapped_logins_reached(&mut admin, login).await?;
    assert!(
        reached.is_empty(),
        "{login} reaches mapped platform logins: {reached:?}"
    );

    // Identity storage: no read, no login mapping, no change to a bound identity.
    let mut contract: Vec<String> = [
        "SELECT FROM platform.tx_identity",
        "SELECT FROM platform.login_principal",
        "INSERT INTO platform.login_principal (login, principal_id) \
         VALUES (current_user, uuidv7())",
        "UPDATE platform.tx_identity SET role = role",
        "DELETE FROM platform.tx_identity",
        "TRUNCATE platform.tx_identity",
    ]
    .map(String::from)
    .to_vec();
    // The application login has no write privileges on platform or catalog history.
    for table in common::history_tables(&mut admin).await? {
        let can_write: bool = sqlx::query_scalar(
            "SELECT has_any_column_privilege($1::name, $2::text, 'INSERT,UPDATE')
                 OR has_any_column_privilege('wamn_app'::name, $2::text, 'INSERT,UPDATE')",
        )
        .bind(login)
        .bind(&table)
        .fetch_one(&mut admin)
        .await?;
        assert!(
            !can_write,
            "{login} can insert or update a column of {table}"
        );
        contract.push(format!("SELECT FROM {table}"));
        contract.push(common::history_insert(&table));
        contract.push(format!("UPDATE {table} SET operation = 'admin:grant-test'"));
        contract.push(format!("DELETE FROM {table}"));
        contract.push(format!("TRUNCATE {table}"));
    }
    let checked = login_refusals(&project, login, false, &contract).await?;

    let mut actor = common::log_in(&project.login_url(login)?).await?;
    // The history read utilities stay usable.
    sqlx::query("SELECT wamn_history.timestamptz_image(now())")
        .execute(&mut actor)
        .await?;

    // A bound identity is not replaced, and no identity binds another transaction.
    let principal = wamn_test_infrastructure::identity::platform_principal_id(
        &mut admin,
        &wamn_principal::PlatformComponent::Executor.principal_name(),
    )
    .await?;
    let mut transaction = actor.begin().await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction,
        &principal,
        "viewer",
        "fixture",
        None,
        None,
    )
    .await?;
    let replaced = wamn_postgres::bind_transaction_identity(
        &mut transaction,
        &principal,
        "admin",
        "fixture",
        None,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(common::sqlstate(&replaced).as_deref(), Some("23505"));
    transaction.rollback().await?;
    let mut transaction = actor.begin().await?;
    let other = sqlx::query(
        "INSERT INTO platform.tx_identity (xid, principal_id, role, app) \
         VALUES ('1'::xid8, $1, 'viewer', 'fixture')",
    )
    .bind(sqlx::types::Uuid::from(principal))
    .execute(&mut *transaction)
    .await
    .unwrap_err();
    assert_eq!(common::sqlstate(&other).as_deref(), Some("42501"));
    transaction.rollback().await?;

    // Catalog rows stay hidden from a transaction without a bound identity.
    let mut seed = admin.begin().await?;
    wamn_postgres::bind_platform_identity(
        &mut seed,
        wamn_principal::PlatformComponent::ApplyPackage,
        "fixture",
        Some("wamn:apply-package"),
    )
    .await?;
    execute(
        &mut seed,
        "INSERT INTO catalog.package (package_id, package_version) VALUES ('probe', '1.0.0')",
    )
    .await?;
    seed.commit().await?;
    let count = "SELECT count(*) FROM catalog.package";
    let hidden: i64 = sqlx::query_scalar(count).fetch_one(&mut actor).await?;
    assert_eq!(hidden, 0, "{login} reads catalog rows without an identity");
    let mut transaction = actor.begin().await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction,
        &principal,
        "viewer",
        "fixture",
        None,
        None,
    )
    .await?;
    let visible: i64 = sqlx::query_scalar(count)
        .fetch_one(&mut *transaction)
        .await?;
    assert_eq!(visible, 1);
    transaction.rollback().await?;
    println!("{login}: {checked} refused actions");
    Ok(())
}

/// The app login writes platform data only through platform functions.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn app_login_writes_no_platform_table() -> anyhow::Result<()> {
    let project = database::project().await?;
    let login = WorkloadRoleFamily::App.login_name();
    let mut admin = project.admin().await?;
    // A column privilege check also counts the privilege on the table.
    let tables: Vec<(String, bool, bool)> = sqlx::query_as(
        "SELECT format('%I.%I', n.nspname, c.relname),
                has_table_privilege($1::name, c.oid, 'DELETE')
                    OR has_any_column_privilege($1::name, c.oid, 'INSERT, UPDATE'),
                has_any_column_privilege($1::name, c.oid, 'SELECT')
         FROM pg_catalog.pg_class AS c
         JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace
         WHERE n.nspname = 'platform' AND c.relkind IN ('r', 'p')
         ORDER BY 1",
    )
    .bind(login)
    .fetch_all(&mut admin)
    .await?;
    let writable: Vec<&str> = tables
        .iter()
        .filter_map(|(table, writes, _)| writes.then_some(table.as_str()))
        .collect();
    let readable: Vec<&str> = tables
        .iter()
        .filter_map(|(table, _, reads)| reads.then_some(table.as_str()))
        .collect();
    println!("{login} reads {readable:?}");
    assert!(
        writable.is_empty(),
        "{login} can insert, update or delete in {writable:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn platform_login_refusals() -> anyhow::Result<()> {
    let project = database::project().await?;
    let login = WorkloadRoleFamily::Platform.login_name();
    let mut admin = project.admin().await?;
    common::assert_no_grant_options(&mut admin, login).await?;
    let contract = common::history_tables(&mut admin)
        .await?
        .iter()
        .map(|table| common::history_insert(table))
        .collect::<Vec<_>>();
    let checked = login_refusals(&project, login, false, &contract).await?;
    println!("{login}: {checked} refused actions");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn cdc_login_refusals() -> anyhow::Result<()> {
    let project = database::project().await?;
    let login = wamn_role::CDC_LOGIN;
    common::assert_no_grant_options(&mut project.admin().await?, login).await?;
    let checked = login_refusals(&project, login, true, &[]).await?;
    println!("{login}: {checked} refused actions");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn public_executes_no_project_security_definer() -> anyhow::Result<()> {
    let project = database::project().await?;
    let checked = common::assert_public_executes_no_definer(&mut project.admin().await?).await?;
    println!("PUBLIC: {checked} refused actions");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_extensions_are_the_declared_extensions() -> anyhow::Result<()> {
    let project = database::project().await?;
    common::assert_extensions(
        &project.postgres,
        &mut project.admin().await?,
        &project.extensions,
    )
    .await
}
