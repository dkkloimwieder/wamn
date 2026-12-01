//! Tests of internal environment operations against PostgreSQL.

mod apply_package_live;
#[path = "../../tests/common/fixture_digest.rs"]
mod fixture_digest;
mod history_retention_live;
mod migrations_live;
mod operation_grants;
mod project_authority;
mod project_schema;
mod registry_deployment_live;
