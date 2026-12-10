//! Caller identity scoped to a PostgreSQL transaction.

use std::fmt::{self, Write as _};

use futures_util::TryStreamExt as _;
use postgres_protocol::escape;
use postgres_protocol::escape::{escape_identifier, escape_literal};
use sqlx::{PgConnection, Row as _};
use tokio_postgres::{SimpleQueryMessage, SimpleQueryStream};
use tracing::Instrument as _;
use wamn_identity_protocol::AuthorityClass;
use wamn_package::canonical_name::CanonicalName;
use wamn_principal::{PlatformComponent, PrincipalId};
use wamn_registry::AppName;
use wamn_role::{
    APP_ROLE, APPLY_ROLE, CONTROL_ROLE, IDENTITY_ISSUER_ROLE, PLATFORM_ROLE, SYSTEM_READER_ROLE,
    SYSTEM_ROLE,
};

use crate::{GuestSession, SqlError, map_guest_error, map_pg_error};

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

/// Allow a role to bind and read its own transaction identity through the authority functions.
pub fn grant_identity_surface_sql(role: &str) -> String {
    let role = escape_identifier(role);
    format!(
        "GRANT USAGE ON SCHEMA platform, wamn_authority TO {role}; \
         REVOKE ALL ON platform.tx_identity, platform.login_principal FROM {role}; \
         GRANT INSERT ON platform.tx_identity TO {role}; \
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
    let statement = transaction_identity_sql(principal, role, app, operation, runner);
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
        .execute(connection)
        .await?;
    Ok(())
}

/// Render the binding statement for a simple-protocol transaction batch.
pub fn transaction_identity_sql(
    principal: &PrincipalId,
    role: &str,
    app: &str,
    operation: Option<&str>,
    runner: Option<&str>,
) -> String {
    let role = escape_literal(role);
    let app = escape_literal(app);
    let operation = operation.map(escape_literal);
    let runner = runner.map(escape_literal);
    format!(
        "INSERT INTO platform.tx_identity (principal_id, role, app, operation, runner) \
         VALUES ('{principal}'::uuid, {role}, {app}, {}, {})",
        operation.as_deref().unwrap_or("NULL"),
        runner.as_deref().unwrap_or("NULL"),
    )
}

/// Open a host write transaction before inserting its caller.
const BEGIN_READ_COMMITTED: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

/// Use the snapshot taken for the caller insert until the read ends.
const BEGIN_READ_SNAPSHOT: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ";

// End the WAL lookup transaction before starting the operation's snapshot.
const READ_WAL_POSITION: &str =
    "BEGIN READ ONLY; SELECT pg_catalog.pg_current_wal_lsn()::pg_catalog.text; COMMIT;";

/// Caller identity and setup sent in one simple-protocol batch.
pub struct BoundIdentity {
    batch: String,
    class: AuthorityClass,
    read: bool,
    appended: usize,
}

impl fmt::Debug for BoundIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundIdentity")
            .field("class", &self.class)
            .finish_non_exhaustive()
    }
}

impl BoundIdentity {
    /// Add a statement to run after identity setup in the same batch.
    pub fn append_statement(&mut self, statement: impl sqlx::SqlSafeStr) {
        self.batch.push_str(statement.into_sql_str().as_str());
        self.batch.push(';');
        self.appended += 1;
    }

    /// Start the transaction, bind the caller, and return its transaction ID.
    pub async fn bind(&self, conn: &mut sqlx::PgConnection) -> Result<String, SqlError> {
        async {
            // Simple protocol permits BEGIN and setup in one round trip. Every
            // value is escaped with PostgreSQL's literal rules before batching.
            let rows = sqlx::raw_sql(sqlx::AssertSqlSafe(self.batch.as_str()))
                .fetch_all(conn)
                .await
                .map_err(|error| map_pg_error(&error))?;
            rows.first()
                .ok_or(sqlx::Error::RowNotFound)
                .and_then(|row| row.try_get(0))
                .map_err(|error| map_pg_error(&error))
        }
        .instrument(tracing::info_span!(
            "wamn.postgres.bind_identity",
            wamn.authority_class = self.class.as_str()
        ))
        .await
    }

    /// Hold the guest setup batch with an optional last statement. Sends nothing.
    pub fn hold_guest(
        mut self,
        session: &GuestSession,
        identity: &SessionIdentity,
        last: Option<sqlx::AssertSqlSafe<String>>,
    ) -> GuestBegin {
        if self.read {
            self.batch.insert_str(0, READ_WAL_POSITION);
        }
        // BEGIN, identity, optional READ ONLY and session settings. The WAL
        // lookup adds BEGIN, SELECT and COMMIT. Causation adds one SELECT.
        let setup_statements = (if self.read { 7 } else { 3 }) + self.appended;
        if let Some(statement) = last {
            self.append_statement(statement);
        }
        let app = identity.app.as_ref().map_or("", |app| app.as_str());
        let search_path = identity.schema.as_deref().unwrap_or("public");
        GuestBegin {
            batch: self.batch,
            class: self.class,
            read: self.read,
            setup_statements,
            new_owner: (!session.is_statement_owner(app, search_path))
                .then(|| (app.to_owned(), search_path.to_owned())),
        }
    }
}

/// The guest setup batch, held until it is sent.
pub struct GuestBegin {
    batch: String,
    class: AuthorityClass,
    read: bool,
    setup_statements: usize,
    // The app and search path that take over the prepared statements, if they
    // differ from the owner of the session.
    new_owner: Option<(String, String)>,
}

impl fmt::Debug for GuestBegin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestBegin")
            .field("class", &self.class)
            .finish_non_exhaustive()
    }
}

/// The answer to a guest setup batch.
#[derive(Debug)]
pub struct BeginAnswer {
    pub xid: String,
    /// The WAL position from before the snapshot of a read.
    pub wal_position: Option<String>,
    /// Whether the optional last statement returned a row.
    pub returned_row: bool,
}

impl GuestBegin {
    /// Set the statement cache owner of the session, queue the batch, and
    /// return its answer stream. Waits for nothing.
    ///
    /// # Errors
    ///
    /// Returns the mapped driver error if the connection is closed.
    pub async fn send(
        &mut self,
        session: &mut GuestSession,
    ) -> Result<SimpleQueryStream, SqlError> {
        // A changed owner queues the closes of its statements ahead of the batch.
        if let Some(owner) = self.new_owner.take() {
            session.set_statement_owner(owner);
        }
        // Simple protocol permits BEGIN and setup in one message. Every value
        // is escaped with PostgreSQL's literal rules before batching.
        session
            .client()
            .simple_query_raw(&self.batch)
            .await
            .map_err(|error| map_guest_error(&error))
    }

    /// Read the answer of the sent batch. The flag says whether the setup
    /// statements ran, so that an error comes from the optional last statement.
    ///
    /// # Errors
    ///
    /// Returns the first error of the batch, or a missing row error.
    pub async fn answer(
        &self,
        results: SimpleQueryStream,
        mut started_last: Option<&mut bool>,
    ) -> Result<BeginAnswer, SqlError> {
        let mut results = std::pin::pin!(results);
        let mut xid = None;
        let mut wal_position = None;
        let mut completed = 0;
        let mut returned_row = false;
        let read = async {
            while let Some(result) = results.try_next().await? {
                match result {
                    SimpleQueryMessage::Row(row) if completed == 1 && self.read => {
                        wal_position = row.try_get(0)?.map(str::to_owned);
                    }
                    SimpleQueryMessage::Row(row) if completed == if self.read { 4 } else { 1 } => {
                        xid = row.try_get(0)?.map(str::to_owned);
                    }
                    SimpleQueryMessage::Row(_) if started_last.as_deref() == Some(&true) => {
                        returned_row = true;
                    }
                    SimpleQueryMessage::CommandComplete(_) => {
                        completed += 1;
                        if completed == self.setup_statements
                            && let Some(started) = started_last.as_deref_mut()
                        {
                            *started = true;
                        }
                    }
                    _ => {}
                }
            }
            Ok::<_, tokio_postgres::Error>(())
        };
        read.await.map_err(|error| map_guest_error(&error))?;
        if let Some(started) = started_last.as_deref_mut() {
            *started = false;
        }
        let missing = || map_pg_error(&sqlx::Error::RowNotFound);
        let xid = xid.ok_or_else(missing)?;
        let wal_position = if self.read {
            Some(wal_position.ok_or_else(missing)?)
        } else {
            None
        };
        if let Some(started) = started_last {
            *started = true;
        }
        Ok(BeginAnswer {
            xid,
            wal_position,
            returned_row,
        })
    }

    /// Send the batch alone and wait for its answer.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::send`] and [`Self::answer`].
    pub async fn bind(
        &mut self,
        session: &mut GuestSession,
        started_last: Option<&mut bool>,
    ) -> Result<BeginAnswer, SqlError> {
        let span = tracing::info_span!(
            "wamn.postgres.bind_identity",
            wamn.authority_class = self.class.as_str()
        );
        async {
            let results = self.send(session).await?;
            self.answer(results, started_last).await
        }
        .instrument(span)
        .await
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
    let bind = transaction_identity_sql(
        principal,
        role.unwrap_or_default(),
        app.map_or("", AppName::as_str),
        operation.map(CanonicalName::as_str),
        runner,
    );
    Ok(prepare_bound_identity(
        class,
        read,
        schema,
        &bind,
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
    let bind = crate::platform_identity::platform_identity_sql(PlatformComponent::Executor);
    Ok(prepare_bound_identity(
        AuthorityClass::Platform,
        read,
        schema,
        &bind,
        statement_timeout_ms,
        false,
    ))
}

fn prepare_bound_identity(
    class: AuthorityClass,
    read: bool,
    schema: Option<&str>,
    bind: &str,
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
    let mut batch = format!("{begin}; {bind} RETURNING pg_current_xact_id()::text;");
    if read {
        batch.push_str("SET TRANSACTION READ ONLY;");
    }
    write!(
        batch,
        "SELECT set_config('statement_timeout', '{statement_timeout_ms}', true), \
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
    BoundIdentity {
        batch,
        class,
        read,
        appended: 0,
    }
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
