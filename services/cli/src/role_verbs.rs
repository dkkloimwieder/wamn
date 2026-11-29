//! Authored application roles and permissions through authenticated HTTP routes.

use clap::{Args, Subcommand};
use serde_json::json;
use wamn_role::RoleName;

/// The application host and the caller's session.
#[derive(Debug, Args)]
pub struct EnvArgs {
    /// Application API base URL, including /<project>/<app>/api.
    #[arg(long)]
    pub app_url: String,
    /// The caller's session token.
    #[arg(long, env = "WAMN_TOKEN", hide_env_values = true)]
    pub token: String,
}

/// An authored role assignment for one user.
#[derive(Debug, Args)]
pub struct UserRoleArgs {
    #[command(flatten)]
    pub env: EnvArgs,
    /// The user principal UUID.
    #[arg(long)]
    pub user_id: wamn_identity_protocol::PrincipalId,
    /// The authored role.
    #[arg(long)]
    pub role: RoleName,
}

/// One authored role.
#[derive(Debug, Args)]
pub struct RoleArgs {
    #[command(flatten)]
    pub env: EnvArgs,
    #[arg(long)]
    pub role: RoleName,
}

/// One operation permission of an authored role.
#[derive(Debug, Args)]
pub struct PermissionArgs {
    #[command(flatten)]
    pub env: EnvArgs,
    #[arg(long)]
    pub role: RoleName,
    #[arg(long)]
    pub operation: String,
}

#[derive(Debug, Subcommand)]
pub enum RoleCommand {
    GrantRole(UserRoleArgs),
    RevokeRole(UserRoleArgs),
    CreateRole(RoleArgs),
    DeactivateRole(RoleArgs),
    ActivateRole(RoleArgs),
    GrantPermission(PermissionArgs),
    RevokePermission(PermissionArgs),
}

pub async fn run(command: RoleCommand) -> anyhow::Result<()> {
    let (operation, env, value) = match command {
        RoleCommand::GrantRole(args) => (
            "user_role.grant",
            args.env,
            json!({"user_id": args.user_id, "role": args.role}),
        ),
        RoleCommand::RevokeRole(args) => (
            "user_role.revoke",
            args.env,
            json!({"user_id": args.user_id, "role": args.role}),
        ),
        RoleCommand::CreateRole(args) => ("role.create", args.env, json!({"role": args.role})),
        RoleCommand::DeactivateRole(args) => {
            ("role.deactivate", args.env, json!({"role": args.role}))
        }
        RoleCommand::ActivateRole(args) => ("role.activate", args.env, json!({"role": args.role})),
        RoleCommand::GrantPermission(args) => (
            "permission.grant",
            args.env,
            json!({"role": args.role, "operation": args.operation}),
        ),
        RoleCommand::RevokePermission(args) => (
            "permission.revoke",
            args.env,
            json!({"role": args.role, "operation": args.operation}),
        ),
    };
    crate::component_verbs::call(&env.app_url, &env.token, operation, &value).await
}
