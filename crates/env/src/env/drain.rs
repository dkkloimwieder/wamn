//! Protect unfinished runs during application lifecycle changes.

use super::Platform;
use crate::env_sql_effects;
use crate::registry::lifecycle_lock::LifecycleLock;
use wamn_registry::AppName;
use wamn_registry::EnvName;

/// One application run that still needs a host.
#[derive(Debug)]
pub struct UnfinishedRun {
    pub package_id: String,
    pub run_id: String,
}

pub(super) fn describe(unfinished: &[UnfinishedRun]) -> String {
    use std::fmt::Write as _;
    let mut text = String::from("unfinished workflow runs:");
    for run in unfinished {
        write!(text, " {}/{}", run.package_id, run.run_id).expect("writing to a String succeeds");
    }
    text
}

/// Uninstall an application's release, and refuse while the application has unfinished runs.
pub(super) async fn stop(
    platform: &Platform,
    project: &LifecycleLock,
    env: &EnvName,
    app: &AppName,
    release: &str,
) -> anyhow::Result<()> {
    let unfinished = env_sql_effects::unfinished_runs(project, env, Some(app)).await?;
    anyhow::ensure!(unfinished.is_empty(), "{}", describe(&unfinished));
    platform.cluster.uninstall(release).await
}
