//! Platform, org, and env installation workflows.

pub mod env_install;
mod google;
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
pub mod rollout;
pub(crate) mod sql;
pub mod worker_job;
pub mod worker_mounts;
