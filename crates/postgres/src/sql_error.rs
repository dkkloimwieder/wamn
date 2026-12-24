//! Convert PostgreSQL errors to the application SQL contract.

use std::error::Error;
use std::fmt;

use crate::CheckoutError;

/// The host's code for an identity that it refuses before it opens a transaction.
pub const INVALID_IDENTITY: &str = "WAMN0";

/// The host's code for a transaction that has no usable connection.
const CLOSED_TRANSACTION: &str = "WAMN2";

const CONNECTION_LOST: &str = "connection lost";

/// Database refusals exposed to an application SQL caller.
#[derive(Debug)]
pub enum SqlError {
    SerializationFailure,
    /// The guest gets the same refusal as for a serialization failure.
    DeadlockDetected,
    ConnectionUnavailable,
    /// The pool gave no connection.
    Checkout(CheckoutError),
    StatementTimeout,
    /// The host stopped the statement at the deadline of the invocation.
    DeadlineElapsed,
    UniqueViolation(String),
    ForeignKeyViolation(String),
    CheckViolation(String),
    ExclusionViolation(String),
    PermissionDenied,
    QueryError((String, String)),
    /// An error of the database client: its type and its text.
    Client(&'static str, String),
}

impl SqlError {
    /// A transaction whose connection is already unavailable.
    pub fn closed_transaction() -> Self {
        Self::QueryError((
            CLOSED_TRANSACTION.into(),
            "transaction already finished or connection lost".into(),
        ))
    }
}

impl fmt::Display for SqlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl Error for SqlError {}

/// The cause of a database failure for a host log, without the text of the error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseFault {
    /// The code that PostgreSQL sent.
    SqlState(String),
    /// The type of an error that has no code from PostgreSQL.
    Type(&'static str),
}

impl DatabaseFault {
    /// Return the first typed database error in the source chain.
    pub fn find(error: &(dyn Error + 'static)) -> Option<Self> {
        let mut next = Some(error);
        while let Some(error) = next {
            if let Some(fault) = error.downcast_ref::<Self>() {
                return Some(fault.clone());
            }
            if let Some(error) = error.downcast_ref::<sqlx::Error>() {
                return Some(error.into());
            }
            if let Some(error) = error.downcast_ref::<SqlError>() {
                return Some(error.into());
            }
            if let Some(error) = error.downcast_ref::<CheckoutError>() {
                return Some(error.into());
            }
            next = error.source();
        }
        None
    }

    /// The code that PostgreSQL sent.
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::SqlState(code) => Some(code),
            Self::Type(_) => None,
        }
    }

    /// The type of an error that has no code from PostgreSQL.
    pub fn error_type(&self) -> Option<&'static str> {
        match self {
            Self::SqlState(_) => None,
            Self::Type(name) => Some(name),
        }
    }
}

impl fmt::Display for DatabaseFault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SqlState(code) => write!(formatter, "SQLSTATE {code}"),
            Self::Type(name) => formatter.write_str(name),
        }
    }
}

impl Error for DatabaseFault {}

/// The failed step of an attempt and its cause, for a host log.
#[derive(Debug)]
pub struct DatabaseCause {
    pub step: &'static str,
    pub fault: DatabaseFault,
}

impl DatabaseCause {
    pub fn new(step: &'static str, error: &(dyn Error + 'static)) -> Self {
        Self {
            step,
            fault: DatabaseFault::find(error).unwrap_or(DatabaseFault::Type("unknown")),
        }
    }
}

impl From<&sqlx::Error> for DatabaseFault {
    fn from(error: &sqlx::Error) -> Self {
        match error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
        {
            Some(code) => Self::SqlState(code.into_owned()),
            None => Self::Type(client_error_type(error)),
        }
    }
}

impl From<&SqlError> for DatabaseFault {
    fn from(error: &SqlError) -> Self {
        Self::SqlState(String::from(match error {
            SqlError::SerializationFailure => "40001",
            SqlError::DeadlockDetected => "40P01",
            SqlError::StatementTimeout => "57014",
            SqlError::UniqueViolation(_) => "23505",
            SqlError::ForeignKeyViolation(_) => "23503",
            SqlError::CheckViolation(_) => "23514",
            SqlError::ExclusionViolation(_) => "23P01",
            SqlError::PermissionDenied => "42501",
            SqlError::QueryError((code, _)) => match code.as_str() {
                INVALID_IDENTITY => return Self::Type("invalid identity"),
                CLOSED_TRANSACTION => return Self::Type("transaction closed"),
                code => code,
            },
            SqlError::ConnectionUnavailable => return Self::Type(CONNECTION_LOST),
            SqlError::DeadlineElapsed => return Self::Type("deadline elapsed"),
            SqlError::Checkout(error) => return error.into(),
            SqlError::Client(name, _) => return Self::Type(name),
        }))
    }
}

impl From<&CheckoutError> for DatabaseFault {
    fn from(error: &CheckoutError) -> Self {
        error
            .source()
            .and_then(Self::find)
            .unwrap_or_else(|| Self::Type(error.error_type()))
    }
}

fn client_error_type(error: &sqlx::Error) -> &'static str {
    match error {
        sqlx::Error::PoolTimedOut => "pool timeout",
        sqlx::Error::PoolClosed => "pool closed",
        error if connection_lost(error) => CONNECTION_LOST,
        sqlx::Error::RowNotFound => "row not found",
        sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_) => "decode failed",
        sqlx::Error::Encode(_) => "encode failed",
        _ => "database client error",
    }
}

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
        let constraint = || database.constraint().unwrap_or_default().to_owned();
        return match database.code().as_deref().unwrap_or("XX000") {
            "40001" => SqlError::SerializationFailure,
            "40P01" => SqlError::DeadlockDetected,
            "57014" => SqlError::StatementTimeout,
            "23505" => SqlError::UniqueViolation(constraint()),
            "23503" => SqlError::ForeignKeyViolation(constraint()),
            "23514" => SqlError::CheckViolation(constraint()),
            "23P01" => SqlError::ExclusionViolation(constraint()),
            "42501" => SqlError::PermissionDenied,
            code => SqlError::QueryError((code.to_owned(), database.message().to_owned())),
        };
    }
    if connection_lost(error) {
        return SqlError::ConnectionUnavailable;
    }
    SqlError::Client(client_error_type(error), error.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StaticCredentialProvider, WamnPostgres};
    use std::sync::Arc;

    /// These failures never reach a server, so PostgreSQL sends no code for them.
    #[tokio::test]
    async fn a_checkout_failure_keeps_its_type_through_the_sql_contract() -> anyhow::Result<()> {
        let project = "billing".parse()?;
        let fault = async |provider: StaticCredentialProvider| {
            let postgres = WamnPostgres::with_provider(Arc::new(provider));
            let error = postgres
                .checkout_platform(&project)
                .await
                .expect_err("no server accepts the checkout");
            DatabaseFault::find(anyhow::Error::from(SqlError::Checkout(error)).as_ref())
        };
        assert_eq!(
            fault(StaticCredentialProvider::default()).await,
            Some(DatabaseFault::Type("missing credentials"))
        );
        // SQLx retries a refused connection until the pool timeout.
        let config = crate::ProjectConfig {
            credentials: crate::ClassCredentials::default().with_class(
                wamn_identity_protocol::AuthorityClass::Platform,
                "postgres://nobody@127.0.0.1:1/none",
            ),
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            wait_timeout_ms: 100,
            statement_timeout_ms: 100,
        };
        let refused = StaticCredentialProvider::new([(project.clone(), config)].into());
        assert_eq!(
            fault(refused).await,
            Some(DatabaseFault::Type("pool timeout"))
        );
        Ok(())
    }
}
