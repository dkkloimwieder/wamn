//! Platform, org, and env installation workflows.

use std::sync::LazyLock;

mod apply;
pub mod env_install;
pub mod install;
pub mod org;
pub mod org_install;
mod platform_database;
pub mod platform_event;
pub mod platform_install;
mod platform_registry;
mod platform_sql;
pub mod provision_org;
pub mod provision_system;
pub mod release_chart;
pub mod sql;
pub mod worker_mounts;

#[cfg(test)]
#[path = "../tests/common/database.rs"]
mod test_database;

pub use apply::apply_grants_sql;

/// Core control-database schema, applied first by a fresh bootstrap.
///
/// It installs record history before identity and registry storage.
pub fn system_schema_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let immutable_trigger = include_str!("../../../deploy/sql/reject-immutable-row-change.sql")
            .replace("__SCHEMA__", "provisioning");
        let system_schema = include_str!("../../../deploy/sql/system-schema.sql").replace(
            "-- Include reject-immutable-row-change.sql for provisioning.",
            &immutable_trigger,
        );
        [
            &wamn_postgres::record_history_sql(),
            &system_schema,
            include_str!("../../../deploy/sql/definer-privileges.sql"),
        ]
        .concat()
    });
    &SQL
}

/// Targeted connection-reader authority for control database logins.
pub const CONTROL_PORTABLE_STORE_SQL: &str =
    include_str!("../../../deploy/sql/control-portable-store.sql");
