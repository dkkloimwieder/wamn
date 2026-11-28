//! The built-in role `admin` and the package-operation vocabulary.
//!
//! `admin` has no permission rows and holds every operation the current serving
//! release serves (docs/architecture/execution.md#host-run-routes).
//! `apply-package` only creates the `admin` row when it is absent. Every other
//! role is authored, and its permission rows are reconciled against the
//! candidate serving release before activation, not by `apply-package`. The
//! existing `platform` base grants are a precondition; this module never installs or
//! redesigns that authority schema.

/// Stable refusal when the project database has not installed its base authorization grants.
pub const PLATFORM_BASE_GRANTS_MISSING: &str = "wamn-operation-grants-platform-base-grants-missing";

/// Required statement inside the administrator-owned transaction.
///
/// A principal that cannot bypass forced RLS errors on the subsequent read or
/// write instead of observing a silently filtered role grant set.
pub const OPERATION_GRANT_TRANSACTION_PRELUDE_SQL: &str = "SET LOCAL row_security = off";

/// Refuse unless the existing application-authorization base grants are installed.
///
/// The effect owner executes this after acquiring `wamn_postgres::operation_grant_lock::lock_operation_grants`
/// and applying [`OPERATION_GRANT_TRANSACTION_PRELUDE_SQL`], and before
/// [`ENSURE_ADMIN_ROLE_SQL`], all in one transaction.
pub fn operation_base_grants_requirements_sql() -> String {
    format!(
        "DO $operation_base_grants$ BEGIN \
           IF pg_catalog.to_regclass('platform.role') IS NULL \
              OR pg_catalog.to_regclass('platform.permission') IS NULL THEN \
             RAISE EXCEPTION USING ERRCODE = '55000', \
               MESSAGE = '{PLATFORM_BASE_GRANTS_MISSING}'; \
           END IF; \
         END $operation_base_grants$;"
    )
}

/// Create the environment's `admin` role when it is absent.
///
/// The caller owns the surrounding transaction: it acquires
/// `wamn_postgres::operation_grant_lock::lock_operation_grants`, applies
/// [`OPERATION_GRANT_TRANSACTION_PRELUDE_SQL`] and
/// [`operation_base_grants_requirements_sql`], then executes this statement. It
/// changes one row or none.
pub const ENSURE_ADMIN_ROLE_SQL: &str = "INSERT INTO platform.role (name) \
     VALUES ('admin') ON CONFLICT (name) DO NOTHING";
