//! SQL for platform database roles and grants.

mod database_grants;

#[doc(inline)]
pub use database_grants::{
    non_template_databases_sql, public_connect_databases_sql,
    public_temporary_on_current_database_sql, revoke_public_connect_base_grants_sql,
    role_database_grants_sql,
};

/// Create shared system roles before selecting the database owner.
pub fn ensure_system_roles_sql() -> &'static str {
    include_str!("../../../deploy/sql/system-roles.sql")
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
