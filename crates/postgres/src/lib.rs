//! Verified PostgreSQL connections from explicit component configuration.

mod acl_roles;
pub mod advisory_lock;
mod connection_guard;
mod connection_options;
pub mod connection_readiness;
pub mod database;
mod executor;
mod guest_connect;
mod guest_pool;
pub mod migration_scope;
pub mod migrations;
pub mod operation_grant_lock;
pub mod package_migrations;
pub mod platform_identity;
pub mod provisioning_transaction;

pub use acl_roles::{ROLE_BOOTSTRAP_LOCK_KEY, ensure_acl_roles_sql};
pub use platform_identity::{
    bind_platform_identity, bind_platform_principal, bind_platform_principal_sql,
};

pub use connection_guard::ConnectionGuard;
pub use connection_options::{
    ConnectionInput, connect, connect_options, database_configuration, identity, pool,
    read_connection_config,
};
pub use executor::{
    ExecutorOpenError, open_executor_read, open_executor_transaction, run_executor_transaction,
};

mod sql_error;
pub use sql_error::{
    SqlError, connection_lost, guest_connection_lost, map_guest_error, map_pg_error,
    postgres_error_detail,
};

mod transaction_identity;
pub use transaction_identity::{
    BeginAnswer, BoundIdentity, GuestBegin, SessionIdentity, TransactionIdentity,
    bind_transaction_identity, grant_identity_surface_sql, prepare_identity, record_history_sql,
    transaction_identity_sql, valid_runner, valid_schema,
};

mod checkout;
mod host_project;
mod pool;

pub use checkout::CheckoutError;
pub use guest_pool::{GuestConnection, GuestSession};
pub use host_project::{HostProject, default_guest_pool_size};
pub use pool::{
    ClassCredentials, CredentialProvider, HOST_PLATFORM_POOL_MAX_SIZE, Object, ProjectConfig,
    ProjectPool, ResolvedCredential, StaticCredentialProvider, WamnPostgres, destroy_connection,
};

mod registry;
pub use registry::decode_text;

/// Environment exclusion key shared by lifecycle operations and CDC publication.
/// Acquire this key before an application key or a database mutation lock.
pub const ENV_LOCK_SQL: &str =
    "SELECT pg_try_advisory_lock(hashtextextended('wamn-env/' || $1 || '/' || $2, 0))";

/// Transaction-scoped exclusion for integration mutations. Params: org, environment.
pub const ENV_TRANSACTION_LOCK_SQL: &str =
    "SELECT pg_try_advisory_xact_lock(hashtextextended('wamn-env/' || $1 || '/' || $2, 0))";

/// Take a transaction advisory lock for the text key in `$1`.
pub const TEXT_TRANSACTION_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))";

/// Text key for package and project schema changes in this database.
pub fn package_lock_key(database: &str) -> String {
    format!("wamn.package.data-access:{database}")
}
