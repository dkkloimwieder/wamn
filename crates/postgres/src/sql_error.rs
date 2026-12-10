//! Convert PostgreSQL errors to the application SQL contract.

use std::fmt;

/// Database refusals exposed to an application SQL caller.
#[derive(Debug, Clone)]
pub enum SqlError {
    SerializationFailure,
    ConnectionUnavailable,
    StatementTimeout,
    UniqueViolation(String),
    ForeignKeyViolation(String),
    CheckViolation(String),
    ExclusionViolation(String),
    PermissionDenied,
    QueryError((String, String)),
}

impl SqlError {
    /// A transaction whose connection is already unavailable.
    pub fn closed_transaction() -> Self {
        Self::QueryError((
            "WAMN2".into(),
            "transaction already finished or connection lost".into(),
        ))
    }
}

impl fmt::Display for SqlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for SqlError {}

/// Keep the database message and constraint and omit row-bearing DETAIL and HINT.
pub fn postgres_error_detail(error: &sqlx::Error) -> String {
    match error.as_database_error() {
        Some(database) => match database.constraint() {
            Some(constraint) => format!("{} ({constraint})", database.message()),
            None => database.message().to_owned(),
        },
        None => error.to_string(),
    }
}

/// Map a PostgreSQL failure to the SQL contract.
pub fn map_pg_error(error: &sqlx::Error) -> SqlError {
    if let Some(database) = error.as_database_error() {
        return database_error(
            database.code().as_deref().unwrap_or("XX000"),
            database.constraint(),
            database.message(),
        );
    }
    if connection_lost(error) {
        return SqlError::ConnectionUnavailable;
    }
    SqlError::QueryError(("XX000".into(), error.to_string()))
}

/// Map a guest driver failure to the same SQL contract as the platform driver.
pub fn map_guest_error(error: &tokio_postgres::Error) -> SqlError {
    if let Some(database) = error.as_db_error() {
        return database_error(
            database.code().code(),
            database.constraint(),
            database.message(),
        );
    }
    if guest_connection_lost(error) {
        return SqlError::ConnectionUnavailable;
    }
    SqlError::QueryError(("XX000".into(), error.to_string()))
}

/// Test whether a guest driver error means the connection was lost.
///
/// Like SQLx's I/O and protocol errors: a closed connection, a socket error,
/// or an error without a source, which on the statement path is an unexpected
/// server message such as a COPY response. A value conversion error has a source.
pub fn guest_connection_lost(error: &tokio_postgres::Error) -> bool {
    use std::error::Error as _;
    error.as_db_error().is_none()
        && (error.is_closed()
            || error
                .source()
                .is_none_or(<dyn std::error::Error>::is::<std::io::Error>))
}

fn database_error(code: &str, constraint: Option<&str>, message: &str) -> SqlError {
    let constraint = || constraint.unwrap_or_default().to_owned();
    match code {
        "40001" | "40P01" => SqlError::SerializationFailure,
        "57014" => SqlError::StatementTimeout,
        "23505" => SqlError::UniqueViolation(constraint()),
        "23503" => SqlError::ForeignKeyViolation(constraint()),
        "23514" => SqlError::CheckViolation(constraint()),
        "23P01" => SqlError::ExclusionViolation(constraint()),
        "42501" => SqlError::PermissionDenied,
        code => SqlError::QueryError((code.to_owned(), message.to_owned())),
    }
}

/// Check if the connection can no longer run SQL.
pub fn connection_lost(error: &sqlx::Error) -> bool {
    matches!(
        error,
        sqlx::Error::Io(_)
            | sqlx::Error::Tls(_)
            | sqlx::Error::Protocol(_)
            | sqlx::Error::PoolClosed
            | sqlx::Error::PoolTimedOut
            | sqlx::Error::WorkerCrashed
    )
}
