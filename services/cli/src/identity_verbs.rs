//! Arguments and output for `create-api-service`, `grant-project-env-membership`,
//! and `revoke-project-env-membership`.

pub mod edge_device;
mod output;

use std::{fmt, path::PathBuf};

use clap::Args;
use serde_json::json;

use crate::env_requests::project_coordinate;
use crate::operation_verbs::ControlHost;

/// Create one API service with authored application roles and a private PAT output.
#[derive(Args)]
pub struct ApiServiceArgs {
    #[command(flatten)]
    service: ServiceArgs,
    #[arg(long)]
    pub emit_secret: PathBuf,
}

#[derive(Args, Debug)]
struct ServiceArgs {
    #[arg(long)]
    pub project: wamn_registry::ProjectId,
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
    #[arg(long)]
    pub name: String,
    #[arg(long)]
    pub display_name: String,
    #[arg(long, required = true)]
    pub role: Vec<wamn_role::RoleName>,
    #[arg(long)]
    pub lifetime_seconds: u64,
}
impl ServiceArgs {
    fn request(self) -> anyhow::Result<(ControlHost, serde_json::Value)> {
        let target = project_coordinate(&self.env, self.project)?;
        let host = ControlHost::for_org_from_env(&target.org)?;
        Ok((
            host,
            json!({
                "project": target.project, "env": target.env, "name": self.name,
                "display_name": self.display_name, "roles": self.role,
                "lifetime_seconds": self.lifetime_seconds,
            }),
        ))
    }
}

impl fmt::Debug for ApiServiceArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiServiceArgs").finish_non_exhaustive()
    }
}

pub async fn create_api_service(args: ApiServiceArgs) -> anyhow::Result<()> {
    output::ensure_secret_path(&args.emit_secret, "API service PAT")?;
    let (host, request) = args.service.request()?;
    let token = host.call("api_service.create", &request).await?;
    output::write_secret_json(&args.emit_secret, &token)?;
    println!("created API service principal_id={}", token["principal_id"]);
    Ok(())
}

/// Arguments that name one existing user and one existing project environment.
#[derive(Debug, Args)]
pub struct ProjectEnvMembershipArgs {
    /// Project within the organization.
    #[arg(long)]
    pub project: wamn_registry::ProjectId,

    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,

    /// Existing user principal UUID from the system database.
    #[arg(long)]
    pub principal_id: wamn_identity_protocol::PrincipalId,
}

/// Grant one user's project environment membership and print the new state.
pub async fn grant(args: ProjectEnvMembershipArgs) -> anyhow::Result<()> {
    membership(args, "member.grant").await
}

/// Revoke one user's project environment membership and print the new state.
pub async fn revoke(args: ProjectEnvMembershipArgs) -> anyhow::Result<()> {
    membership(args, "member.revoke").await
}

async fn membership(args: ProjectEnvMembershipArgs, operation: &str) -> anyhow::Result<()> {
    let target = project_coordinate(&args.env, args.project)?;
    let host = ControlHost::for_org_from_env(&target.org)?;
    let result = host
        .call(
            operation,
            &json!({"project": target.project, "env": target.env, "principal_id": args.principal_id}),
        )
        .await?;
    println!("{result}");
    Ok(())
}
