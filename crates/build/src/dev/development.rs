//! Source preparation and repeatable development deployment.

use std::collections::BTreeSet;
use std::path::Path;
use wamn_env::env::document::EnvFile;
use wamn_registry::AppName;

use super::WatchInputs;
use crate::source_deploy;
use crate::{PreparedSource, build_inputs};

/// Read the selected application and prepare its source dependencies.
pub async fn prepare(
    configuration: &Path,
    root: &Path,
) -> anyhow::Result<(AppName, Vec<PreparedSource>)> {
    let document = EnvFile::compile(configuration)?;
    let app = document.only_app()?.clone();
    let project = document.into_app(&app)?;
    source_deploy::sources(&project, root).await
}

/// Collect source and configuration paths for the next pass.
pub fn watch_inputs(
    sources: &[PreparedSource],
    configuration: &Path,
) -> anyhow::Result<WatchInputs> {
    let mut inputs = BTreeSet::new();
    for source in sources {
        inputs.extend(build_inputs(source)?);
    }
    inputs.insert(configuration.canonicalize()?);
    let (shared, files) = inputs.into_iter().partition(|path| path.is_dir());
    Ok(WatchInputs {
        roots: sources
            .iter()
            .map(|source| source.root().to_owned())
            .collect(),
        shared,
        files,
    })
}
