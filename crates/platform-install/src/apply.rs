//! The environment apply login and its system database grants.

use wamn_postgres::grant_identity_surface_sql;

pub(crate) const APPLY_AUTHORIZATION_GRANTS_SQL: &str =
    include_str!("../../../deploy/sql/apply-authorization-grants.sql");

/// Exact privileges used by the apply phases on the system database.
pub(crate) fn apply_grants_sql() -> String {
    // Apply the authorization grants even if the role was absent at bootstrap.
    [
        APPLY_AUTHORIZATION_GRANTS_SQL,
        include_str!("../../../deploy/sql/apply-grants.sql"),
        &grant_identity_surface_sql(wamn_role::APPLY_ROLE),
    ]
    .concat()
}
