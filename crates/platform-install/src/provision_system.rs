//! Initialize the control store and configure its logins.

use std::{fmt, io};

use anyhow::Context as _;
use sqlx::PgConnection as Client;
use sqlx::Row as _;

use wamn_postgres::connection_readiness::{connect_with_retry, wait_group_role};
use wamn_postgres::database::ConnectionConfig;
use wamn_postgres::grant_identity_surface_sql;
use wamn_registry::name::SYSTEM_DATABASE;
use wamn_registry::platform_domain::PlatformDomain;

use crate::{
    CONTROL_PORTABLE_STORE_SQL,
    apply::{APPLY_AUTHORIZATION_GRANTS_SQL, apply_grants_sql},
    sql, system_schema_sql,
};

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
    install_system(&mut client, &pooler, &request.platform_domain).await
}

/// Install the control store and Pooler authentication, then grant its surfaces and record the platform domain.
pub async fn install_system(
    client: &mut Client,
    pooler_input: &str,
    platform_domain: &PlatformDomain,
) -> anyhow::Result<()> {
    install_control_store(client).await?;
    install_pooler_auth(pooler_input).await?;
    finalize(client, platform_domain).await
}

async fn finalize(client: &mut Client, platform_domain: &PlatformDomain) -> anyhow::Result<()> {
    let mut transaction =
        wamn_postgres::provisioning_transaction::provisioning_transaction(client).await?;
    sqlx::raw_sql("SET LOCAL ROLE wamn_system")
        .execute(&mut *transaction)
        .await
        .context("assume the control owner to finalize system provisioning")?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        [
            IDENTITY_ISSUER_GRANTS_SQL,
            &grant_identity_surface_sql(wamn_role::IDENTITY_ISSUER_ROLE),
        ]
        .concat(),
    ))
    .execute(&mut *transaction)
    .await
    .context("grant the identity issuer surface")?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(apply_grants_sql()))
        .execute(&mut *transaction)
        .await
        .context("grant the apply surface")?;
    sqlx::query(crate::platform_sql::UPDATE_PLATFORM_META_SQL)
        .bind(platform_domain.as_str())
        .execute(&mut *transaction)
        .await
        .context("record the platform domain")?;
    transaction.commit().await?;
    Ok(())
}

async fn install_pooler_auth(database: &str) -> anyhow::Result<()> {
    use sqlx::Connection as _;

    let mut admin = connect_system_database(database)
        .await
        .context("connect to postgres for Pooler authentication setup")?;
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

/// Database state recorded by the atomic system bootstrap.
#[derive(Debug, PartialEq, Eq)]
pub enum SystemState {
    /// No control-store schema exists.
    Absent,
    /// The control store is initialized.
    Complete,
    /// Only part of the control store exists.
    Incomplete,
}

impl fmt::Display for SystemState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => formatter.write_str("system initialization absent"),
            Self::Complete => formatter.write_str("system initialization complete"),
            Self::Incomplete => formatter.write_str(
                "incomplete system initialization. Restore a verified system database backup before you rerun provision-system. Do not replay bootstrap or reset the database",
            ),
        }
    }
}

/// Read the state of the control store.
pub async fn system_state(client: &mut sqlx::PgConnection) -> anyhow::Result<SystemState> {
    // Development resets retain the shared history schema. It does not identify
    // a control-store installation on its own.
    let present: bool = sqlx::query(
        "SELECT EXISTS (SELECT FROM pg_namespace WHERE nspname IN \
         ('registry', 'provisioning', 'identity', 'catalog', 'wamn_run', 'wamn_authority'))",
    )
    .fetch_one(&mut *client)
    .await
    .context("look for control-store schemas")?
    .get(0);
    if !present {
        return Ok(SystemState::Absent);
    }
    let complete: bool = sqlx::query_scalar(
        "SELECT to_regclass('registry.meta') IS NOT NULL
            AND to_regnamespace('catalog') IS NOT NULL",
    )
    .fetch_one(client)
    .await
    .context("look for the installed control store")?;
    Ok(if complete {
        SystemState::Complete
    } else {
        SystemState::Incomplete
    })
}

/// Install the control store atomically. Return true only for a new installation.
pub async fn install_control_store(admin: &mut Client) -> anyhow::Result<bool> {
    sqlx::raw_sql("BEGIN")
        .execute(&mut *admin)
        .await
        .map(drop)
        .context("begin system initialization")?;
    let result = async {
        sqlx::raw_sql(sqlx::AssertSqlSafe(wamn_postgres::role_bootstrap_lock_sql()))
            .execute(&mut *admin)
            .await
            .map(drop)
            .context("lock system initialization")?;
        let absent = match system_state(admin).await? {
            SystemState::Absent => true,
            SystemState::Complete => false,
            state @ SystemState::Incomplete => anyhow::bail!("{state}"),
        };

        sqlx::raw_sql(sqlx::AssertSqlSafe(sql::ensure_system_roles_sql()))
            .execute(&mut *admin)
            .await?;
        if absent {
            sqlx::raw_sql(sqlx::AssertSqlSafe(
                ("DO $$ BEGIN EXECUTE format('ALTER DATABASE %I OWNER TO wamn_system', \
                                                current_database()); END $$;")
                    .to_string(),
            ))
            .execute(&mut *admin)
            .await
            .map(drop)
            .context("give wamn_system the system database")?;
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(
            (sql::revoke_public_connect_base_grants_sql()).to_string(),
        ))
        .execute(&mut *admin)
        .await
        .map(drop)
        .context("converge the cluster PUBLIC CONNECT base grants")?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(
            ("DO $$ BEGIN EXECUTE format(\
                   'REVOKE TEMPORARY ON DATABASE %I FROM PUBLIC', current_database()); END $$;")
                .to_string(),
        ))
        .execute(&mut *admin)
        .await
        .map(drop)
        .context("converge the system database PUBLIC TEMPORARY base grants")?;
        if absent {
            sqlx::raw_sql("SET LOCAL ROLE wamn_system")
                .execute(&mut *admin)
                .await
                .map(drop)
                .context("assume the control owner")?;
            for stage in [
                system_schema_sql(),
                CONTROL_PORTABLE_STORE_SQL,
                CONTROL_GRANTS_SQL,
                SYSTEM_OWNER_GRANTS_SQL,
                IDENTITY_ISSUER_BOOTSTRAP_GRANTS_SQL,
                APPLY_AUTHORIZATION_GRANTS_SQL,
            ] {
                sqlx::raw_sql(sqlx::AssertSqlSafe(stage))
                    .execute(&mut *admin)
                    .await
                    .map(drop)
                    .context("install the control store")?;
            }
            sqlx::raw_sql(sqlx::AssertSqlSafe(
                [
                    SYSTEM_READER_GRANTS_SQL,
                    &grant_identity_surface_sql(wamn_role::SYSTEM_READER_ROLE),
                ]
                .concat(),
            ))
            .execute(&mut *admin)
            .await?;
        }
        sqlx::raw_sql("COMMIT")
            .execute(&mut *admin)
            .await
            .map(drop)
            .context("commit system initialization")?;
        Ok(absent)
    }
    .await;
    match result {
        Ok(initialized) => Ok(initialized),
        Err(error) => {
            sqlx::raw_sql("ROLLBACK")
                .execute(&mut *admin)
                .await
                .map(drop)
                .with_context(|| format!("roll back system initialization after {error:#}"))?;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
