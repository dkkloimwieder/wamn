//! The environment apply login and its system database grants.

use wamn_postgres::grant_identity_surface_sql;

/// Exact privileges used by the apply phases on the system database.
pub(crate) fn apply_grants_sql() -> String {
    [
        include_str!("../../../deploy/sql/apply-grants.sql"),
        &grant_identity_surface_sql(wamn_role::APPLY_ROLE),
    ]
    .concat()
}
