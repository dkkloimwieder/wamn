//! Source preparation and repeatable development deployment.

use std::collections::BTreeSet;
use std::path::Path;

use super::WatchInputs;
use crate::source_build::SourceInputs;
use crate::source_deploy;

/// The source inputs for one development pass.
#[derive(Debug)]
pub struct Pass {
    pub(crate) sources: Vec<SourceInputs>,
}

/// Prepare the source package and its dependencies.
pub async fn prepare(root: &Path) -> anyhow::Result<Pass> {
    let sources = source_deploy::sources(root).await?;
    Ok(Pass { sources })
}

/// Collect source and configuration paths for the next pass.
pub fn watch_inputs(pass: &Pass, configuration: &Path) -> anyhow::Result<WatchInputs> {
    let configuration = configuration.canonicalize()?;
    let mut inputs: BTreeSet<_> = pass
        .sources
        .iter()
        .flat_map(|source| &source.paths)
        .collect();
    inputs.insert(&configuration);
    let (shared, files) = inputs.into_iter().cloned().partition(|path| path.is_dir());
    Ok(WatchInputs {
        roots: pass
            .sources
            .iter()
            .map(|inputs| inputs.source.root().to_owned())
            .collect(),
        shared,
        files,
    })
}
