//! Authenticated capture-gap clients.

use clap::Args;
use std::path::PathBuf;

use crate::env_requests::project_coordinate;
use crate::operation_verbs::ControlHost;

#[derive(Debug, Args)]
pub struct RecoverCaptureGapArgs {
    #[arg(long)]
    pub project: wamn_registry::ProjectId,
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
}

#[derive(Debug, Args)]
pub struct CloseCaptureGapArgs {
    #[arg(long)]
    pub project: wamn_registry::ProjectId,
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
}

/// Recover one capture gap and print the row it wrote.
pub async fn recover_capture_gap(args: RecoverCaptureGapArgs) -> anyhow::Result<()> {
    let target = project_coordinate(&args.env, args.project)?;
    ControlHost::for_org_from_env(None, &target.org)?
        .project(
            "capture_gap.recover",
            &target.project,
            &target.env,
            serde_json::json!({}),
        )
        .await
}

/// Close the newest recorded gap through authenticated control.
pub async fn close_capture_gap(args: CloseCaptureGapArgs) -> anyhow::Result<()> {
    let target = project_coordinate(&args.env, args.project)?;
    ControlHost::for_org_from_env(None, &target.org)?
        .project(
            "capture_gap.close",
            &target.project,
            &target.env,
            serde_json::json!({}),
        )
        .await
}
