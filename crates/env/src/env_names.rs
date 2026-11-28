//! Resource names derived from registry coordinates.
use crate::{error::ProvisionError, name::validate_project_env};

pub fn project_env_resource_name(
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
) -> Result<String, ProvisionError> {
    validate_project_env(org, project, env)?;
    Ok(wamn_registry::name::project_env_resource_name(
        org, project, env,
    ))
}
