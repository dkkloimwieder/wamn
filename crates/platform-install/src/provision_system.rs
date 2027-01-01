//! Initialize the control store and configure its logins.

use std::{io, time::Duration};

use anyhow::Context as _;
use sqlx::{Connection as _, PgConnection as Client, migrate::Migrator};
use tokio::time::Instant;

use wamn_postgres::connection_readiness::{connect_with_retry, wait_group_role, wait_role};
use wamn_postgres::database::ConnectionConfig;
use wamn_postgres::{ROLE_BOOTSTRAP_LOCK_KEY, migrations, record_history_sql};
use wamn_registry::name::SYSTEM_DATABASE;
use wamn_registry::platform_domain::PlatformDomain;

use crate::sql;

const SYSTEM_MIGRATIONS: Migrator = sqlx::migrate!("../../deploy/sql/system");

const SYSTEM_LOCK_TIMEOUT: Duration = Duration::from_mins(10);

/// CloudNativePG creates this login after PostgreSQL starts, so its CONNECT grant must wait.
pub const STREAMING_REPLICA: &str = "streaming_replica";

const CONTROL_GRANTS_SQL: &str = include_str!("../../../deploy/sql/control-grants.sql");
const IDENTITY_ISSUER_BOOTSTRAP_GRANTS_SQL: &str =
    include_str!("../../../deploy/sql/identity-issuer-bootstrap-grants.sql");
const IDENTITY_ISSUER_GRANTS_SQL: &str =
    include_str!("../../../deploy/sql/identity-issuer-grants.sql");
const SYSTEM_OWNER_GRANTS_SQL: &str = include_str!("../../../deploy/sql/system-owner-grants.sql");
const SYSTEM_READER_GRANTS_SQL: &str = include_str!("../../../deploy/sql/system-reader-grants.sql");

/// Inputs of one `provision-system` run.
#[derive(Debug)]
pub struct ProvisionSystemRequest {
    /// Public connection settings for the system database's postgres certificate.
    pub database: ConnectionConfig,
    /// The email domain of the platform principal rows.
    pub platform_domain: PlatformDomain,
    /// The new archive name when the system database starts from a backup.
    pub recovery_archive: Option<String>,
}

/// Install the control store and record the platform domain.
pub async fn provision_system(request: &ProvisionSystemRequest) -> anyhow::Result<()> {
    anyhow::ensure!(
        request.database.username.as_str() == "postgres"
            && request.database.database == SYSTEM_DATABASE,
        "platform SQL requires the system database's postgres login"
    );
    let database = request.database.to_json()?;
    let mut client = connect_system_database(&database)
        .await
        .context("connect to the system database")?;
    wait_group_role(&mut client, &wamn_role::APPLY_ROLE.parse()?).await?;
    let pooler = wamn_postgres::database_configuration(&database, "postgres")
        .await
        .context("select postgres for Pooler authentication setup")?;
    install_system(&mut client, &pooler, &request.platform_domain).await?;
    if let Some(archive) = &request.recovery_archive {
        recover_system(&mut client, archive).await?;
    }
    Ok(())
}

/// End restored logins and advance project copies once per new archive.
pub async fn recover_system(client: &mut Client, archive: &str) -> anyhow::Result<()> {
    let minutes = std::time::SystemTime::UNIX_EPOCH.elapsed()?.as_secs() / 60;
    recover_at(client, archive, minutes.try_into()?).await
}

async fn recover_at(client: &mut Client, archive: &str, minutes: i64) -> anyhow::Result<()> {
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(client).await?;
    sqlx::query("SET LOCAL ROLE wamn_system")
        .execute(&mut *tx)
        .await?;
    // Concurrent retries wait for the same metadata row and recheck the archive.
    let changed = sqlx::query(
        "UPDATE registry.meta SET recovery_archive = $1 WHERE recovery_archive IS DISTINCT FROM $1",
    )
    .bind(archive)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() != 0 {
        sqlx::query(crate::platform_sql::RECOVER_STATUS_SQL)
            .bind(minutes)
            .execute(&mut *tx)
            .await?;
        sqlx::raw_sql(crate::platform_sql::RECOVER_SYSTEM_SQL)
            .execute(&mut *tx)
            .await
            .context("end restored sessions and advance project versions")?;
    }
    tx.commit().await?;
    Ok(())
}

/// Install the control store, Pooler authentication and replica access to postgres,
/// then record the platform domain.
pub async fn install_system(
    client: &mut Client,
    pooler_input: &str,
    platform_domain: &PlatformDomain,
) -> anyhow::Result<()> {
    let mut pooler = connect_system_database(pooler_input)
        .await
        .context("connect to postgres for Pooler authentication setup")?;
    install_control_store(client).await?;
    install_pooler_auth(&mut pooler).await?;
    record_platform_domain(client, platform_domain).await
}

async fn record_platform_domain(
    client: &mut Client,
    platform_domain: &PlatformDomain,
) -> anyhow::Result<()> {
    let mut transaction =
        wamn_postgres::provisioning_transaction::provisioning_transaction(client).await?;
    sqlx::raw_sql("SET LOCAL ROLE wamn_system")
        .execute(&mut *transaction)
        .await
        .context("assume the system database owner to record the platform domain")?;
    sqlx::query(crate::platform_sql::UPDATE_PLATFORM_META_SQL)
        .bind(platform_domain.as_str())
        .execute(&mut *transaction)
        .await
        .context("record the platform domain")?;
    transaction.commit().await?;
    Ok(())
}

async fn install_pooler_auth(admin: &mut Client) -> anyhow::Result<()> {
    wait_role(admin, &STREAMING_REPLICA.parse()?).await?;
    let mut transaction = admin
        .begin()
        .await
        .context("begin Pooler authentication setup")?;
    sqlx::raw_sql(include_str!("../../../deploy/sql/system-pooler-auth.sql"))
        .execute(&mut *transaction)
        .await
        .context("install Pooler authentication in postgres")?;
    transaction
        .commit()
        .await
        .context("commit Pooler authentication setup")
}

// A Job can start before the database listens or CNPG reloads its pod IP in pg_hba.
const CONNECT_RETRIES: u32 = 30;

pub(crate) async fn connect_system_database(url: &str) -> anyhow::Result<Client> {
    let mut retries = 0;
    connect_with_retry(url, |error| {
        if !retries_connect(url, &error) || retries == CONNECT_RETRIES {
            return Err(error);
        }
        retries += 1;
        Ok(())
    })
    .await
}

/// Retry a refused connection, and the pg_hba refusal of a configuration input.
fn retries_connect(url: &str, error: &anyhow::Error) -> bool {
    let refused = error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == io::ErrorKind::ConnectionRefused)
    });
    let awaiting_hba = url.starts_with('{')
        && error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref()
            == Some("28000");
    refused || awaiting_hba
}

/// Install or update the control store on a direct administrator connection.
pub async fn install_control_store(admin: &mut Client) -> anyhow::Result<()> {
    install_control_store_with(admin, SYSTEM_MIGRATIONS).await
}

async fn install_control_store_with(admin: &mut Client, migrator: Migrator) -> anyhow::Result<()> {
    let lock = migrations::lock_session(
        admin,
        ROLE_BOOTSTRAP_LOCK_KEY,
        Instant::now() + SYSTEM_LOCK_TIMEOUT,
    )
    .await?;
    let result: anyhow::Result<()> = async {
        let install = apply_system_sql(admin, migrator).await;
        let reset = sqlx::raw_sql("RESET ROLE").execute(&mut *admin).await;
        install?;
        reset.context("restore the system administrator role")?;

        // Grants on other databases require the administrator role.
        sqlx::raw_sql(sql::revoke_public_connect_base_grants_sql())
            .execute(&mut *admin)
            .await
            .context("revoke PUBLIC CONNECT across the system cluster")?;
        Ok(())
    }
    .await;
    let unlock = migrations::unlock_session(admin, lock).await;
    result?;
    unlock
}

async fn apply_system_sql(admin: &mut Client, migrator: Migrator) -> anyhow::Result<()> {
    apply_system_migrations(admin, migrator).await?;
    apply_system_grants(admin).await
}

// Prepare the roles and apply migrations. The caller resets the role after setup.
async fn apply_system_migrations(admin: &mut Client, migrator: Migrator) -> anyhow::Result<()> {
    sqlx::raw_sql(sql::ensure_system_roles_sql())
        .execute(&mut *admin)
        .await
        .context("ensure system roles")?;
    sqlx::raw_sql("SET ROLE wamn_system")
        .execute(&mut *admin)
        .await
        .context("assume the system database owner")?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(record_history_sql()))
        .execute(&mut *admin)
        .await
        .context("install system record history helpers")?;
    sqlx::raw_sql(include_str!(
        "../../../deploy/sql/record-history-app-grants.sql"
    ))
    .execute(&mut *admin)
    .await
    .context("grant system record history access")?;
    migrations::run(
        admin,
        migrator,
        migrations::platform_history_table("system"),
    )
    .await
    .context("apply system migrations")?;
    Ok(())
}

async fn apply_system_grants(owner: &mut Client) -> anyhow::Result<()> {
    let mut tx = owner.begin().await?;
    for sql in [
        include_str!("../../../deploy/sql/definer-privileges.sql"),
        CONTROL_GRANTS_SQL,
        SYSTEM_OWNER_GRANTS_SQL,
        IDENTITY_ISSUER_BOOTSTRAP_GRANTS_SQL,
        SYSTEM_READER_GRANTS_SQL,
        IDENTITY_ISSUER_GRANTS_SQL,
        include_str!("../../../deploy/sql/apply-grants.sql"),
        "DO $$ BEGIN
            EXECUTE format('ALTER DATABASE %I OWNER TO wamn_system', current_database());
            EXECUTE format('REVOKE CONNECT, TEMPORARY ON DATABASE %I FROM PUBLIC', current_database());
        END $$;",
    ] {
        sqlx::raw_sql(sql)
            .execute(&mut *tx)
            .await
            .context("apply system privileges")?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn later_restore_from_the_same_backup_advances_the_base() -> anyhow::Result<()> {
        use wamn_test_infrastructure::database;

        let system = database::system().await?;
        let mut admin = system.admin().await?;
        let mut reader = database::observer(&system.postgres, &system.database).await?;
        for (archive, minute) in [("system-r2", 100_i64), ("system-r3", 101)] {
            let mut tx =
                wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin)
                    .await?;
            sqlx::query("UPDATE registry.org SET status_version = 7 WHERE id = 'acme'")
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            recover_at(&mut admin, archive, minute).await?;
            let version: i64 =
                sqlx::query_scalar("SELECT status_version FROM registry.org WHERE id = 'acme'")
                    .fetch_one(&mut reader)
                    .await?;
            assert_eq!(version, (minute << 32) + 7);
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn system_history_denies_platform_access_before_grants() -> anyhow::Result<()> {
        use sqlx::postgres::types::Oid;
        use wamn_test_infrastructure::{containers::start_postgres, database};

        let postgres = start_postgres().await?;
        let url = database::bootstrap_system(&postgres).await?;
        let mut admin = wamn_postgres::connect(url.as_str()).await?;
        sqlx::raw_sql("CREATE ROLE wamn_platform")
            .execute(&mut admin)
            .await?;
        apply_system_migrations(&mut admin, SYSTEM_MIGRATIONS).await?;

        let mut observer = database::observer(&postgres, SYSTEM_DATABASE).await?;
        let platform: Oid = sqlx::query_scalar(
            "SELECT oid FROM pg_catalog.pg_roles WHERE rolname = $1::text::name",
        )
        .bind(wamn_role::PLATFORM_ROLE)
        .fetch_one(&mut observer)
        .await
        .context("wamn_platform must exist after the system migrations")?;
        let history: Vec<(String, bool)> = sqlx::query_as(
            "SELECT format('%I.%I', namespace.nspname, relation.relname),
                    has_table_privilege($1, relation.oid,
                        'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER, MAINTAIN')
                    OR has_any_column_privilege($1, relation.oid,
                        'SELECT, INSERT, UPDATE, REFERENCES')
             FROM pg_catalog.pg_class AS relation
             JOIN pg_catalog.pg_namespace AS namespace ON namespace.oid = relation.relnamespace
             WHERE relation.relkind IN ('r', 'p')
               AND relation.relname LIKE '%!_history' ESCAPE '!'
             ORDER BY 1",
        )
        .bind(platform)
        .fetch_all(&mut observer)
        .await?;

        assert!(
            !history.is_empty(),
            "system setup must create history tables"
        );
        let accessible: Vec<_> = history
            .into_iter()
            .filter_map(|(table, has_access)| has_access.then_some(table))
            .collect();
        assert!(
            accessible.is_empty(),
            "wamn_platform has privileges on history tables before step 4: {accessible:?}"
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn system_setup_applies_a_new_migration_and_refuses_edits() -> anyhow::Result<()> {
        use sqlx::migrate::MigrateError;
        use std::{fs, path::Path};
        use wamn_test_infrastructure::{containers::start_postgres, database};

        let postgres = start_postgres().await?;
        let url = database::bootstrap_system(&postgres).await?;
        let mut client = wamn_postgres::connect(url.as_str()).await?;
        install_control_store(&mut client).await?;

        let dir = tempfile::tempdir()?;
        let product = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/sql/system");
        for entry in fs::read_dir(product)? {
            let entry = entry?;
            fs::copy(entry.path(), dir.path().join(entry.file_name()))?;
        }
        let version = Migrator::new(dir.path())
            .await?
            .iter()
            .last()
            .context("missing system migration")?
            .version
            + 1;
        fs::write(
            dir.path().join(format!("{version:04}_add_test_table.sql")),
            "CREATE TABLE registry.migration_test (id integer PRIMARY KEY);",
        )?;
        install_control_store_with(&mut client, Migrator::new(dir.path()).await?).await?;

        let mut observer = database::observer(&postgres, SYSTEM_DATABASE).await?;
        let installed: bool =
            sqlx::query_scalar("SELECT to_regclass('registry.migration_test') IS NOT NULL")
                .fetch_one(&mut observer)
                .await?;
        assert!(
            installed,
            "the new system migration did not create the table"
        );

        fs::write(dir.path().join("0001_initial.sql"), "SELECT 1;")?;
        let error = install_control_store_with(&mut client, Migrator::new(dir.path()).await?)
            .await
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<MigrateError>(),
            Some(MigrateError::VersionMismatch(1))
        ));
        let restored: bool = sqlx::query_scalar("SELECT current_user = session_user")
            .fetch_one(&mut client)
            .await?;
        assert!(restored, "system setup must restore the administrator role");
        Ok(())
    }

    const URL: &str = "postgresql://wamn@127.0.0.1:5432/system";

    fn io_error(type_: io::ErrorKind) -> anyhow::Error {
        sqlx::Error::Io(io::Error::from(type_)).into()
    }

    #[test]
    fn initial_connect_retries_only_connection_refusal() {
        assert!(retries_connect(
            URL,
            &io_error(io::ErrorKind::ConnectionRefused)
        ));
        for type_ in [
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::PermissionDenied,
        ] {
            assert!(!retries_connect(URL, &io_error(type_)), "{type_:?}");
        }
        assert!(!retries_connect(
            URL,
            &sqlx::Error::Protocol("unexpected message".into()).into()
        ));
    }
    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn migration_preserves_admin_in_active_environments() -> anyhow::Result<()> {
        use wamn_test_infrastructure::{containers::start_postgres, database};

        let postgres = start_postgres().await?;
        let url = database::bootstrap_system(&postgres).await?;
        let mut client = wamn_postgres::connect(url.as_str()).await?;
        let mut previous = SYSTEM_MIGRATIONS;
        previous
            .migrations
            .to_mut()
            .retain(|migration| migration.version <= 12);
        apply_system_migrations(&mut client, previous).await?;
        sqlx::query("RESET ROLE").execute(&mut client).await?;
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut client).await?;
        sqlx::raw_sql(
            "INSERT INTO registry.org (id) VALUES ('acme');
             INSERT INTO registry.project (org,id) VALUES ('acme','alpha');
             SELECT registry.provision_env('acme', name) FROM unnest(ARRAY['dev','prod','old']) name;
             INSERT INTO registry.project_env (org,project,env,active,instance_suffix)
             VALUES ('acme','alpha','dev',true,'aaaaaaa1'), ('acme','alpha','prod',true,'aaaaaaa2'),
                    ('acme','alpha','old',false,'aaaaaaa3');
             INSERT INTO identity.principal (type,subject,email,display_name)
             SELECT 'user',email,email,email FROM unnest(ARRAY['admin@example.invalid','owner@example.invalid']) email;
             INSERT INTO identity.org_membership (principal_id,org)
             SELECT id,'acme' FROM identity.principal WHERE type='user';
             INSERT INTO identity.org_role (principal_id,org,role)
             SELECT id,'acme','org-admin' FROM identity.principal WHERE email='owner@example.invalid';
             INSERT INTO identity.project_role (principal_id,org,project,role)
             SELECT id,'acme','alpha','project-admin' FROM identity.principal WHERE email='admin@example.invalid';
             INSERT INTO identity.project_env_membership (principal_id,org,project,env)
             SELECT id,'acme','alpha','dev' FROM identity.principal WHERE email='admin@example.invalid';"
        ).execute(&mut *tx).await?;
        tx.commit().await?;
        let versions = async |reader: &mut Client| -> anyhow::Result<Vec<(String, String)>> {
            Ok(sqlx::query_as(
                "SELECT 'authority',to_jsonb(v)::text FROM identity.project_authority_version v
                 UNION ALL SELECT 'loss',to_jsonb(l)::text FROM identity.project_access_loss l ORDER BY 1,2"
            ).fetch_all(reader).await?)
        };
        let mut observer = database::observer(&postgres, SYSTEM_DATABASE).await?;
        let before = versions(&mut observer).await?;
        install_control_store(&mut client).await?;
        assert_eq!(versions(&mut observer).await?, before);
        let mut reader = client.begin_with("BEGIN READ ONLY").await?;
        let rows: Vec<(String,bool,bool,bool)> = sqlx::query_as(
            "SELECT e.env, r.principal_id IS NOT NULL,
                    identity.is_project_admin(p.id,e.org,e.env,e.project),
                    identity.has_project_access(p.id,e.org,e.env,e.project)
             FROM registry.project_env e CROSS JOIN identity.principal p
             LEFT JOIN identity.project_role r ON (r.principal_id,r.org,r.project,r.env)=(p.id,e.org,e.project,e.env)
             WHERE p.email='admin@example.invalid' ORDER BY e.env"
        ).fetch_all(&mut *reader).await?;
        assert_eq!(
            rows,
            [
                ("dev".into(), true, true, true),
                ("old".into(), false, false, false),
                ("prod".into(), true, true, true),
            ]
        );
        Ok(())
    }
}
