//! Arguments and output for `create-api-service`, `grant-project-env-membership`,
//! and `revoke-project-env-membership`.

mod output;

use std::{fmt, path::PathBuf};

use clap::Args;
use serde_json::json;

use crate::env_requests::project_coordinate;
use crate::operation_verbs::ControlHost;

/// Create one API service with authored application roles and a private PAT output.
#[derive(Args)]
pub struct ApiServiceArgs {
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
    #[arg(long)]
    pub emit_secret: PathBuf,
}
impl fmt::Debug for ApiServiceArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiServiceArgs").finish_non_exhaustive()
    }
}

pub async fn create_api_service(args: ApiServiceArgs) -> anyhow::Result<()> {
    output::ensure_secret_path(&args.emit_secret, "API service PAT")?;
    let target = project_coordinate(&args.env, args.project)?;
    let token = ControlHost::for_org_from_env(None, &target.org)?.call("api_service.create", &json!({
        "project":target.project,"env":target.env,"name":args.name,"display_name":args.display_name,
        "roles":args.role,"lifetime_seconds":args.lifetime_seconds,
    })).await?;
    output::write_secret_json(&args.emit_secret, &token)?;
    println!("created API service principal_id={}", token["principal_id"]);
    Ok(())
}

/// Arguments that name one existing user and one existing project environment.
#[derive(Debug, Args)]
pub struct ProjectEnvMembershipArgs {
    /// The caller's session token.
    #[arg(long, env = "WAMN_TOKEN", hide_env_values = true)]
    pub token: String,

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
    let host = ControlHost::for_org_from_env(Some(args.token), &target.org)?;
    let result = host
        .call(
            operation,
            &json!({"project": target.project, "env": target.env, "principal_id": args.principal_id}),
        )
        .await?;
    println!("{result}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser};

    use super::ProjectEnvMembershipArgs;

    #[derive(Parser)]
    struct MembershipCli {
        #[command(flatten)]
        args: ProjectEnvMembershipArgs,
    }

    fn membership_arguments() -> [&'static str; 9] {
        [
            "membership",
            "--project",
            "billing",
            "--env",
            "env.yaml",
            "--principal-id",
            "00112233-4455-6677-8899-aabbccddeeff",
            "--token",
            "session",
        ]
    }

    #[test]
    fn exact_membership_arguments_parse() {
        let args = MembershipCli::try_parse_from(membership_arguments())
            .unwrap()
            .args;
        assert_eq!(args.token, "session");
        assert_eq!(args.project, "billing");
        assert_eq!(args.env, std::path::Path::new("env.yaml"));
        assert_eq!(
            args.principal_id,
            "00112233-4455-6677-8899-aabbccddeeff".parse().unwrap()
        );
    }

    #[test]
    fn every_membership_argument_is_required() {
        let command = MembershipCli::command();
        for argument in command.get_arguments() {
            assert!(
                argument.is_required_set(),
                "{} must be required",
                argument.get_id()
            );
        }
        let token = command
            .get_arguments()
            .find(|argument| argument.get_id() == "token")
            .unwrap();
        assert_eq!(token.get_env().unwrap(), "WAMN_TOKEN");
    }
}
