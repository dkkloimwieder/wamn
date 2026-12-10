//! Caller identity scoped to a PostgreSQL transaction.

use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::sync::Mutex;

use futures_util::TryStreamExt as _;
use postgres_protocol::escape;
use postgres_protocol::escape::{escape_identifier, escape_literal};
use sqlx::types::chrono::{DateTime, Utc};
use sqlx::{Column as _, Connection as _, Either, PgConnection, Row as _};
use tracing::Instrument as _;
use wamn_identity_protocol::AuthorityClass;
use wamn_package::canonical_name::CanonicalName;
use wamn_principal::{PlatformComponent, PrincipalId};
use wamn_registry::AppName;
use wamn_role::{
    APP_ROLE, APPLY_ROLE, CONTROL_ROLE, IDENTITY_ISSUER_ROLE, PLATFORM_ROLE, SYSTEM_READER_ROLE,
    SYSTEM_ROLE,
};

use crate::{SqlError, map_pg_error};

/// The complete host-injected identity set for an operation session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionIdentity {
    /// The target project environment, required before database selection.
    pub project_env_key: Option<wamn_registry::ProjectEnvKey>,
    /// The selected project database. If absent, use the default project.
    pub project: Option<wamn_registry::ProjectId>,
    /// The local search path. If absent, use `public`.
    pub schema: Option<String>,
    /// Use the written join order in guest transactions.
    pub written_join_order: bool,
    pub runner: Option<String>,
    pub role: Option<String>,
    pub user_id: Option<PrincipalId>,
    pub operation: Option<CanonicalName>,
    pub app: Option<AppName>,
}

/// Test whether a runner is a valid owner for a durable queue lease.
pub fn valid_runner(runner: &str) -> bool {
    !runner.is_empty()
        && runner.len() <= 128
        && runner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Test whether the name fits the schema rules for SQL and migrations.
pub fn valid_schema(schema: &str) -> bool {
    !schema.is_empty()
        && schema.len() <= 63
        && schema
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && schema
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Refuse a malformed session identity before binding the transaction.
fn validate_sql_identity(
    schema: Option<&str>,
    runner: Option<&str>,
    role: Option<&str>,
) -> Result<(), SqlError> {
    if let Some(schema) = schema
        && !valid_schema(schema)
    {
        return Err(SqlError::QueryError((
            "WAMN0".to_string(),
            "invalid search_path schema".to_string(),
        )));
    }
    if let Some(runner) = runner
        && !valid_runner(runner)
    {
        return Err(SqlError::QueryError((
            "WAMN0".to_string(),
            "invalid runner owner".to_string(),
        )));
    }
    if let Some(role) = role
        && !role
            .parse::<wamn_role::RoleName>()
            .is_ok_and(|parsed| parsed.as_str() == role)
    {
        return Err(SqlError::QueryError((
            "WAMN0".to_string(),
            "invalid caller role".to_string(),
        )));
    }
    Ok(())
}

/// Allow a role to read the caller of its transaction through the authority functions.
pub fn grant_identity_surface_sql(role: &str) -> String {
    let role = escape_identifier(role);
    format!(
        "GRANT USAGE ON SCHEMA platform, wamn_authority TO {role}; \
         REVOKE ALL ON platform.login_principal FROM {role}; \
         GRANT EXECUTE ON FUNCTION wamn_authority.current_identity(), \
           wamn_authority.current_principal_id(), wamn_authority.current_role(), \
           wamn_authority.current_app(), wamn_authority.platform_principal(text) TO {role};"
    )
}

/// Install the history schema and grant identity access to roles that already exist.
pub fn record_history_sql() -> String {
    let mut sql = String::from(include_str!("../../../deploy/sql/record-history.sql"));
    sql.push_str("\nDO $identity_grants$ BEGIN\n");
    for role in [
        APP_ROLE,
        PLATFORM_ROLE,
        SYSTEM_ROLE,
        SYSTEM_READER_ROLE,
        CONTROL_ROLE,
        IDENTITY_ISSUER_ROLE,
        APPLY_ROLE,
    ] {
        writeln!(
            sql,
            "IF {role} <> current_user AND EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = {role}) THEN
                 {grant}
             END IF;",
            role = escape_literal(role),
            grant = grant_identity_surface_sql(role),
        )
        .expect("writing to String cannot fail");
    }
    sql.push_str("END $identity_grants$;\n");
    sql
}

/// Bind one caller to the open transaction before running protected SQL.
pub async fn bind_transaction_identity(
    connection: &mut PgConnection,
    principal: &PrincipalId,
    role: &str,
    app: &str,
    operation: Option<&str>,
    runner: Option<&str>,
) -> Result<(), sqlx::Error> {
    let statement = format!(
        "SELECT {}",
        caller_settings_expressions(["$1", "$2", "$3", "$4", "$5"])
    );
    sqlx::query(sqlx::AssertSqlSafe(statement))
        .bind(principal.to_string())
        .bind(role)
        .bind(app)
        .bind(operation.unwrap_or_default())
        .bind(runner.unwrap_or_default())
        .execute(connection)
        .await?;
    Ok(())
}

/// The settings that hold the caller of a transaction: principal, role,
/// application, operation and runner.
const CALLER_SETTINGS: [&str; 5] = [
    "wamn.principal_id",
    "wamn.role",
    "wamn.app",
    "wamn.operation",
    "wamn.runner",
];

/// Render the binding statements for a simple-protocol transaction batch.
/// `SET LOCAL` also runs inside PL/pgSQL, where a `SELECT` needs a destination.
pub fn transaction_identity_sql(
    principal: &PrincipalId,
    role: &str,
    app: &str,
    operation: Option<&str>,
    runner: Option<&str>,
) -> String {
    CALLER_SETTINGS
        .iter()
        .zip(caller_literals(principal, role, app, operation, runner))
        .map(|(name, value)| format!("SET LOCAL {name} = {value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Escape the caller values in the order of `CALLER_SETTINGS`.
/// An absent operation or runner is the empty string, which reads as no value.
fn caller_literals(
    principal: &PrincipalId,
    role: &str,
    app: &str,
    operation: Option<&str>,
    runner: Option<&str>,
) -> [String; 5] {
    [
        escape_literal(&principal.to_string()),
        escape_literal(role),
        escape_literal(app),
        escape_literal(operation.unwrap_or_default()),
        escape_literal(runner.unwrap_or_default()),
    ]
}

/// Set each caller setting from a SQL text expression in the order of
/// `CALLER_SETTINGS`, for the open transaction only.
pub(crate) fn caller_settings_expressions<T: AsRef<str>>(values: [T; 5]) -> String {
    CALLER_SETTINGS
        .iter()
        .zip(values)
        .map(|(name, value)| {
            format!(
                "pg_catalog.set_config('{name}', {}, true)",
                value.as_ref()
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Open a host write transaction.
const BEGIN_READ_COMMITTED: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

/// Use the snapshot that the setup statement takes until the read ends.
const BEGIN_READ_SNAPSHOT: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ";

// End the WAL lookup transaction before starting the operation's snapshot.
const READ_WAL_POSITION: &str =
    "BEGIN READ ONLY; SELECT pg_catalog.pg_current_wal_lsn()::pg_catalog.text; COMMIT;";

const STATEMENT_SCOPE: &str = "SELECT pid AS statement_cache_pid, backend_start,
       wamn_authority.current_app(), pg_catalog.current_setting('search_path')
FROM pg_catalog.pg_stat_get_activity(pg_catalog.pg_backend_pid());";

/// Records the app and search path that can reuse each backend's guest cache.
pub struct GuestStatementCache {
    owners: Mutex<VecDeque<StatementCacheOwner>>,
    capacity: usize,
}

impl fmt::Debug for GuestStatementCache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GuestStatementCache")
            .finish_non_exhaustive()
    }
}

struct StatementCacheOwner {
    backend: (i32, DateTime<Utc>),
    app: String,
    search_path: String,
}

impl GuestStatementCache {
    /// Keep at most one remembered owner per connection in the pool budget.
    pub fn new(pool_capacity: u32) -> Self {
        Self {
            owners: Mutex::new(VecDeque::new()),
            capacity: pool_capacity as usize,
        }
    }

    fn changed(&self, row: &sqlx::postgres::PgRow) -> Result<bool, sqlx::Error> {
        let backend = (row.try_get(0)?, row.try_get(1)?);
        let app: &str = row.try_get(2)?;
        let search_path: &str = row.try_get(3)?;
        let mut owners = self
            .owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = owners
            .iter()
            .position(|owner| owner.backend == backend)
            .and_then(|index| owners.remove(index));
        if let Some(owner) = previous
            && owner.app == app
            && owner.search_path == search_path
        {
            owners.push_back(owner);
            return Ok(false);
        }
        if owners.len() >= self.capacity {
            owners.pop_front();
        }
        owners.push_back(StatementCacheOwner {
            backend,
            app: app.to_owned(),
            search_path: search_path.to_owned(),
        });
        Ok(true)
    }
}

/// Caller identity and setup sent in one simple-protocol batch.
#[derive(Debug)]
pub struct BoundIdentity {
    batch: String,
    class: AuthorityClass,
    read: bool,
}

impl BoundIdentity {
    /// Add a statement to run after identity setup in the same batch.
    pub fn append_statement(&mut self, statement: impl sqlx::SqlSafeStr) {
        self.batch.push_str(statement.into_sql_str().as_str());
        self.batch.push(';');
    }

    /// Start the transaction and set its caller.
    pub async fn bind(&self, conn: &mut sqlx::PgConnection) -> Result<(), SqlError> {
        // Simple protocol permits BEGIN and setup in one round trip. Every
        // value is escaped with PostgreSQL's literal rules before batching.
        sqlx::raw_sql(sqlx::AssertSqlSafe(self.batch.as_str()))
            .execute(conn)
            .instrument(tracing::info_span!(
                "wamn.postgres.bind_identity",
                wamn.authority_class = self.class.as_str()
            ))
            .await
            .map(drop)
            .map_err(|error| map_pg_error(&error))
    }

    /// Bind the guest transaction and reuse compatible plans.
    /// Return whether the optional last statement returned a row.
    /// For a read, also return the WAL position from before its snapshot.
    /// Its flag identifies errors from the last statement.
    pub async fn bind_guest(
        mut self,
        conn: &mut PgConnection,
        statements: &GuestStatementCache,
        last: Option<(sqlx::AssertSqlSafe<String>, &mut bool)>,
    ) -> Result<(Option<String>, bool), SqlError> {
        if self.read {
            self.batch.insert_str(0, READ_WAL_POSITION);
        }
        self.batch.push_str(STATEMENT_SCOPE);
        let mut started_last = last.map(|(statement, started)| {
            self.append_statement(statement);
            started
        });
        let (wal_position, changed, returned_row) = async {
            let mut results = sqlx::raw_sql(sqlx::AssertSqlSafe(self.batch)).fetch_many(&mut *conn);
            let mut wal_position = None;
            let mut owner = None;
            let mut returned_row = false;
            while let Some(result) = results.try_next().await? {
                match result {
                    Either::Right(_) if owner.is_some() => returned_row = true,
                    Either::Right(row)
                        if row.len() == 4 && row.column(0).name() == "statement_cache_pid" =>
                    {
                        owner = Some(row);
                    }
                    Either::Right(row) if self.read && wal_position.is_none() => {
                        wal_position = Some(row.try_get(0)?);
                    }
                    Either::Left(_) if owner.is_some() => {
                        if let Some(started) = started_last.as_deref_mut() {
                            *started = true;
                        }
                    }
                    _ => {}
                }
            }
            let owner = owner.ok_or(sqlx::Error::RowNotFound)?;
            if let Some(started) = started_last.as_deref_mut() {
                *started = false;
            }
            Ok::<_, sqlx::Error>((wal_position, statements.changed(&owner)?, returned_row))
        }
        .instrument(tracing::info_span!(
            "wamn.postgres.bind_identity",
            wamn.authority_class = self.class.as_str()
        ))
        .await
        .map_err(|error| map_pg_error(&error))?;
        if changed && conn.cached_statements_size() > 0 {
            conn.clear_cached_statements()
                .instrument(tracing::info_span!("wamn.postgres.clear_statement_cache"))
                .await
                .map_err(|error| map_pg_error(&error))?;
        }
        if let Some(started) = started_last {
            *started = true;
        }
        Ok((wal_position, returned_row))
    }
}

/// Caller identity and schema for one transaction.
#[derive(Debug, Default)]
pub struct TransactionIdentity<'a> {
    pub schema: Option<&'a str>,
    /// Use the written join order in guest transactions.
    pub written_join_order: bool,
    pub runner: Option<&'a str>,
    pub role: Option<&'a str>,
    pub principal: Option<&'a PrincipalId>,
    pub operation: Option<&'a CanonicalName>,
    pub app: Option<&'a AppName>,
}

impl<'a> From<&'a SessionIdentity> for TransactionIdentity<'a> {
    fn from(identity: &'a SessionIdentity) -> Self {
        Self {
            schema: identity.schema.as_deref(),
            written_join_order: identity.written_join_order,
            runner: identity.runner.as_deref(),
            role: identity.role.as_deref(),
            principal: identity.user_id.as_ref(),
            operation: identity.operation.as_ref(),
            app: identity.app.as_ref(),
        }
    }
}

/// Validate the caller and prepare the transaction setup batch.
pub fn prepare_identity(
    class: AuthorityClass,
    read: bool,
    identity: &TransactionIdentity<'_>,
    statement_timeout_ms: u32,
) -> Result<BoundIdentity, SqlError> {
    let TransactionIdentity {
        schema,
        written_join_order,
        runner,
        role,
        principal,
        operation,
        app,
    } = *identity;
    // The project selected this connection credential. Refuse malformed values
    // before opening its transaction.
    validate_sql_identity(schema, runner, role)?;
    let principal = principal
        .ok_or_else(|| SqlError::QueryError(("55000".to_owned(), "actor-required".to_owned())))?;
    let caller = caller_settings_expressions(caller_literals(
        principal,
        role.unwrap_or_default(),
        app.map_or("", AppName::as_str),
        operation.map(CanonicalName::as_str),
        runner,
    ));
    Ok(prepare_bound_identity(
        class,
        read,
        schema,
        &caller,
        statement_timeout_ms,
        written_join_order,
    ))
}

pub(crate) fn prepare_executor_identity(
    read: bool,
    schema: Option<&str>,
    statement_timeout_ms: u32,
) -> Result<BoundIdentity, SqlError> {
    validate_sql_identity(schema, None, None)?;
    let caller = crate::platform_identity::platform_caller_sql(PlatformComponent::Executor);
    Ok(prepare_bound_identity(
        AuthorityClass::Platform,
        read,
        schema,
        &caller,
        statement_timeout_ms,
        false,
    ))
}

fn prepare_bound_identity(
    class: AuthorityClass,
    read: bool,
    schema: Option<&str>,
    caller: &str,
    statement_timeout_ms: u32,
    written_join_order: bool,
) -> BoundIdentity {
    // The isolation level is stated, not inherited from a session default:
    // the write log's retry reads the identity that its insert waited on, and
    // only a fresh READ COMMITTED snapshot sees it
    // (docs/architecture/execution.md#native-dispatch). A host read
    // transaction (`read`) reads one snapshot.
    let begin = if read {
        BEGIN_READ_SNAPSHOT
    } else {
        BEGIN_READ_COMMITTED
    };
    let schema = escape::escape_literal(schema.unwrap_or("public"));
    let mut batch = format!("{begin};");
    if read {
        batch.push_str("SET TRANSACTION READ ONLY;");
    }
    write!(
        batch,
        "SELECT {caller}, set_config('statement_timeout', '{statement_timeout_ms}', true), \
             set_config('search_path', {schema}, true)",
    )
    .expect("writing transaction setup to String cannot fail");
    if class == AuthorityClass::GuestSql {
        batch.push_str(", set_config('client_connection_check_interval', '1s', true)");
        if written_join_order {
            batch.push_str(
                ", set_config('join_collapse_limit', '1', true), \
                 set_config('from_collapse_limit', '1', true)",
            );
        }
    }
    batch.push(';');
    BoundIdentity { batch, class, read }
}

#[cfg(test)]
mod tests {
    use super::validate_sql_identity;

    #[test]
    fn validate_identity_rejects_malformed_identities() {
        assert!(validate_sql_identity(Some("public"), Some("owner-1"), Some("inspector")).is_ok());
        assert!(validate_sql_identity(None, None, None).is_ok());
        assert!(validate_sql_identity(Some("has-hyphen"), None, None).is_err());
        assert!(validate_sql_identity(None, Some("bad;runner"), None).is_err());
        // `''` is the base denial policy, never an identity.
        assert!(validate_sql_identity(None, None, Some("")).is_err());
    }
}
