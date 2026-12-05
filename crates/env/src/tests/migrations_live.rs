//! PostgreSQL contracts of SQLx package migrations and the restricted login.

use crate::project_migration;
use sqlx::SqlSafeStr as _;
use sqlx::migrate::{MigrateError, Migration, MigrationType, Migrator};
use wamn_postgres::migrations;

fn source(version: i64, sql: &str) -> Migration {
    Migration::new(
        version,
        "change".into(),
        MigrationType::Simple,
        sqlx::AssertSqlSafe(sql.to_owned()).into_sql_str(),
        sql.starts_with("-- no-transaction"),
    )
}
fn migrator(sources: &[Migration]) -> Migrator {
    Migrator::with_migrations(sources.to_vec())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn sqlx_commits_files_with_their_history_and_refuses_checksum_drift() -> anyhow::Result<()> {
    use sqlx::{Connection as _, migrate::Migrate as _};
    use wamn_test_infrastructure::database;

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let database_name = "project";
    let migration_url = database::bootstrap_project(&postgres, database_name).await?;
    let mut executor = wamn_postgres::connect(migration_url.as_str()).await?;
    crate::project_setup::install_project(&mut executor, database_name).await?;
    let admin_url = database::database_admin_url(&postgres, database_name)?;
    let mut admin = wamn_postgres::connect(admin_url.as_str()).await?;
    let mut observer = database::observer(&postgres, database_name).await?;
    let component = wamn_principal::PlatformComponent::ApplyPackage;
    let principal_id = uuid::Uuid::from(
        wamn_test_infrastructure::identity::platform_principal_id(
            &mut admin,
            &component.principal_name(),
        )
        .await?,
    );
    let table = project_migration::history_table(
        &"fixture--dev--one".parse().unwrap(),
        &"orders".parse().unwrap(),
    );
    let login = wamn_postgres::database::project_migration_login();
    migrations::prepare_history(&mut admin, &table, &login).await?;
    let first = source(
        10,
        r#"CREATE TABLE public.migration_effect(
            id int PRIMARY KEY,
            created_at timestamptz NOT NULL,
            created_by uuid NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT,
            updated_at timestamptz NOT NULL,
            updated_by uuid NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT
        );
        CREATE TRIGGER wamn_record_history_stamp BEFORE INSERT OR UPDATE ON public.migration_effect FOR EACH ROW EXECUTE FUNCTION wamn_history.stamp_row('created_at','created_by','updated_at','updated_by');
        SELECT wamn_history.create_history_table('public','migration_effect');
        CREATE TRIGGER wamn_record_history_log AFTER INSERT OR UPDATE OR DELETE ON public.migration_effect FOR EACH ROW EXECUTE FUNCTION wamn_history.log_row_change('unlimited');"#,
    );
    let failing = source(
        30,
        "INSERT INTO public.migration_effect(id) VALUES (1); SELECT 1/0",
    );
    assert!(
        migrations::run(
            &mut executor,
            migrator(&[first.clone(), failing]),
            table.clone()
        )
        .await
        .is_err()
    );
    let rows: Vec<i32> = sqlx::query_scalar("SELECT id FROM public.migration_effect")
        .fetch_all(&mut observer)
        .await?;
    assert!(rows.is_empty());
    let last = source(30, "INSERT INTO public.migration_effect(id) VALUES (1)");
    let sources = [
        first,
        last,
        source(40, "UPDATE public.migration_effect SET id=2 WHERE id=1"),
        source(
            50,
            "-- no-transaction\nUPDATE public.migration_effect SET id=1 WHERE id=2",
        ),
    ];
    migrations::run(&mut executor, migrator(&sources), table.clone()).await?;
    let applied = observer.list_applied_migrations(&table).await?;
    for expected in migrator(&sources).iter() {
        assert!(applied.iter().any(
            |actual| actual.version == expected.version && actual.checksum == expected.checksum
        ));
    }
    let stamps: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT bool_and(created_by=$1 AND updated_by=$1) FROM {table}"
    )))
    .bind(principal_id)
    .fetch_one(&mut observer)
    .await?;
    assert!(stamps);
    let actors: bool =
        sqlx::query_scalar("SELECT bool_and(changed_by=$1) FROM public.migration_effect_history")
            .bind(principal_id)
            .fetch_one(&mut observer)
            .await?;
    assert!(actors);
    let principal: uuid::Uuid =
        sqlx::query_scalar("SELECT updated_by FROM public.migration_effect WHERE id=1")
            .fetch_one(&mut observer)
            .await?;
    assert_eq!(principal, principal_id);
    sqlx::raw_sql(
        "GRANT INSERT ON public.migration_effect TO wamn_app; SET ROLE wamn_app;
        DO $$ BEGIN
            BEGIN
                INSERT INTO public.migration_effect(id) VALUES(99);
                RAISE EXCEPTION 'application write succeeded without its transaction identity';
            EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL;
            END;
        END $$; RESET ROLE;",
    )
    .execute(&mut admin)
    .await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM public.migration_effect")
        .fetch_one(&mut observer)
        .await?;
    assert_eq!(count, 1);
    assert_eq!(
        migrations::run(&mut executor, migrator(&sources), table.clone()).await?,
        0
    );
    let mut changed = sources.clone();
    changed[0] = source(10, "SELECT 1");
    let error = migrations::run(&mut executor, migrator(&changed), table.clone())
        .await
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<MigrateError>(),
        Some(MigrateError::VersionMismatch(_))
    ));
    let error = migrations::run(&mut executor, migrator(&sources[..1]), table.clone())
        .await
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<MigrateError>(),
        Some(MigrateError::VersionMissing(_))
    ));
    // An unavailable history write rolls the migration's data back with it.
    let extra = source(60, "INSERT INTO public.migration_effect(id) VALUES (2)");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE FUNCTION public.refuse_record() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'unavailable'; END $$; CREATE TRIGGER refuse_record BEFORE INSERT ON {table} FOR EACH ROW EXECUTE FUNCTION public.refuse_record()")))
        .execute(&mut admin).await?;
    let mut with_extra = sources.to_vec();
    with_extra.push(extra);
    assert!(
        migrations::run(&mut executor, migrator(&with_extra), table.clone())
            .await
            .is_err()
    );
    let rows: Vec<i32> = sqlx::query_scalar("SELECT id FROM public.migration_effect ORDER BY id")
        .fetch_all(&mut observer)
        .await?;
    assert_eq!(rows, [1]);
    // SQLx retries a nontransactional file whose effects committed before its history write failed.
    let mut nontransactional = sources.to_vec();
    nontransactional.push(source(60, "-- no-transaction\nCREATE INDEX CONCURRENTLY IF NOT EXISTS migration_effect_idx ON public.migration_effect(id)"));
    assert!(
        migrations::run(&mut executor, migrator(&nontransactional), table.clone())
            .await
            .is_err()
    );
    let indexed: bool = sqlx::query_scalar(
        "SELECT indisvalid FROM pg_index WHERE indexrelid='public.migration_effect_idx'::regclass",
    )
    .fetch_one(&mut observer)
    .await?;
    assert!(indexed);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP TRIGGER refuse_record ON {table}"
    )))
    .execute(&mut admin)
    .await?;
    migrations::run(&mut executor, migrator(&nontransactional), table.clone()).await?;
    for sql in [
        format!("DELETE FROM {table}"),
        format!("UPDATE {table} SET checksum='changed'::bytea"),
    ] {
        let mut tx = admin.begin().await?;
        wamn_postgres::bind_platform_principal(&mut tx, component).await?;
        assert!(
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&mut *tx)
                .await
                .is_err()
        );
        tx.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_setup_runs_twice_and_applies_a_new_migration_after_reset() -> anyhow::Result<()> {
    use crate::env::database::DatabaseConnection;
    use crate::project_setup::{install_project, install_project_with};
    use crate::registry::lifecycle_lock::LifecycleLock;
    use std::{fs, path::Path};
    use wamn_platform_install::provision_org::create_env_worker_login;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_registry::Triple;
    use wamn_test_infrastructure::database;

    let system = database::system().await?;
    let triple = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
    let system_url = database::database_admin_url(&system.postgres, &system.database)?;
    let mut admin = system.admin().await?;
    create_env_worker_login(&mut admin, &triple.org, &triple.env, false, None).await?;
    crate::tests::create_projects(&system, &triple.org, [&triple.project]).await?;
    let mut tx = provisioning_transaction(&mut admin).await?;
    crate::env_registry::record_project_env(
        &mut tx,
        &triple,
        "cloud",
        &"abcd1234".parse()?,
        false,
        true,
    )
    .await?;
    tx.commit().await?;
    let database_name = "project";
    let url = database::bootstrap_project(&system.postgres, database_name).await?;
    let mut client = wamn_postgres::connect(url.as_str()).await?;
    install_project(&mut client, database_name).await?;
    install_project(&mut client, database_name).await?;
    let owner = database::database_admin_url(&system.postgres, database_name)?;
    LifecycleLock::hold(
        DatabaseConnection::Direct(system_url.as_str()),
        &triple,
        async |lock| {
            crate::env_sql_effects::reset_database(lock, owner.as_str(), url.as_str(), &triple).await
        },
    )
    .await?;

    let dir = tempfile::tempdir()?;
    let product = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/sql/project");
    for entry in fs::read_dir(product)? {
        let entry = entry?;
        fs::copy(entry.path(), dir.path().join(entry.file_name()))?;
    }
    let version = Migrator::new(dir.path())
        .await?
        .iter()
        .last()
        .expect("missing project migration")
        .version
        + 1;
    fs::write(
        dir.path().join(format!("{version:04}_add_test_table.sql")),
        "CREATE TABLE catalog.migration_test (id integer PRIMARY KEY);",
    )?;
    install_project_with(&mut client, database_name, Migrator::new(dir.path()).await?).await?;

    let mut observer = database::observer(&system.postgres, database_name).await?;
    let installed: bool =
        sqlx::query_scalar("SELECT to_regclass('catalog.migration_test') IS NOT NULL")
            .fetch_one(&mut observer)
            .await?;
    assert!(installed, "the new project migration did not create the table");
    Ok(())
}
