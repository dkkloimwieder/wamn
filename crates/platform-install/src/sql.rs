//! SQL for platform database roles and grants.

use std::sync::LazyLock;

mod database_grants;

#[doc(inline)]
pub use database_grants::revoke_public_connect_base_grants_sql;

/// Create shared system roles before selecting the database owner.
pub fn ensure_system_roles_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        wamn_postgres::ensure_acl_roles_sql(&[
            wamn_role::SYSTEM_READER_ROLE,
            wamn_role::IDENTITY_ISSUER_ROLE,
            wamn_role::CONTROL_ROLE,
        ])
    });
    &SQL
}

/// System identity relations read by the environment reader.
pub const IDENTITY_READER_RELATIONS: [&str; 4] = [
    "principal",
    "project_env_membership",
    "project_role",
    "password_login",
];

/// Session admission tests the active org membership (`wamn-ms1sn.2`).
pub const IDENTITY_READER_COLUMNS: [(&str, &[&str]); 1] =
    [("org_membership", &["principal_id", "org", "active"])];
