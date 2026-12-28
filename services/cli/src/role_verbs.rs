//! Authored application roles and permissions through authenticated HTTP routes.

use clap::{Args, Subcommand};
use serde_json::json;
use wamn_role::RoleName;

use crate::identity_verbs::ProjectEnvArgs;

/// An authored role assignment for one user.
#[derive(Debug, Args)]
pub struct UserRoleArgs {
    #[command(flatten)]
    pub target: ProjectEnvArgs,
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
    pub target: ProjectEnvArgs,
    #[arg(long)]
    pub role: RoleName,
}

/// One operation permission of an authored role.
#[derive(Debug, Args)]
pub struct PermissionArgs {
    #[command(flatten)]
    pub target: ProjectEnvArgs,
    #[arg(long)]
    pub role: RoleName,
    #[arg(long)]
    pub operation: String,
}

#[derive(Debug, Subcommand)]
pub enum RoleCommand {
    ListRoles(ProjectEnvArgs),
    ListRoleUsers(ProjectEnvArgs),
    ListPermissions(RoleArgs),
    GrantRole(UserRoleArgs),
    RevokeRole(UserRoleArgs),
    CreateRole(RoleArgs),
    DeactivateRole(RoleArgs),
    ActivateRole(RoleArgs),
    GrantPermission(PermissionArgs),
    RevokePermission(PermissionArgs),
}

pub async fn run(command: RoleCommand) -> anyhow::Result<()> {
    let (operation, target, value) = match command {
        RoleCommand::ListRoles(target) => ("role.list", target, json!({})),
        RoleCommand::ListRoleUsers(target) => ("user_role.list", target, json!({})),
        RoleCommand::ListPermissions(args) => {
            ("permission.list", args.target, json!({"role": args.role}))
        }
        RoleCommand::GrantRole(args) => (
            "user_role.grant",
            args.target,
            json!({"user_id": args.user_id, "role": args.role}),
        ),
        RoleCommand::RevokeRole(args) => (
            "user_role.revoke",
            args.target,
            json!({"user_id": args.user_id, "role": args.role}),
        ),
        RoleCommand::CreateRole(args) => ("role.create", args.target, json!({"role": args.role})),
        RoleCommand::DeactivateRole(args) => {
            ("role.deactivate", args.target, json!({"role": args.role}))
        }
        RoleCommand::ActivateRole(args) => {
            ("role.activate", args.target, json!({"role": args.role}))
        }
        RoleCommand::GrantPermission(args) => (
            "permission.grant",
            args.target,
            json!({"role": args.role, "operation": args.operation}),
        ),
        RoleCommand::RevokePermission(args) => (
            "permission.revoke",
            args.target,
            json!({"role": args.role, "operation": args.operation}),
        ),
    };
    target.run(operation, value).await
}
