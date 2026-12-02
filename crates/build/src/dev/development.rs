//! Source preparation and repeatable development deployment.

use std::collections::BTreeSet;
use std::path::Path;
use wamn_env::env::document::{EnvDocument, EnvFile};

use super::WatchInputs;
use crate::source_build::SourceInputs;
use crate::source_deploy;

/// The application and source inputs for one development pass.
#[derive(Debug)]
pub struct Pass {
    pub(crate) document: EnvDocument,
    pub(crate) sources: Vec<SourceInputs>,
}

/// Read the selected application and prepare its source dependencies.
pub async fn prepare(configuration: &Path, root: &Path) -> anyhow::Result<Pass> {
    let file = EnvFile::compile(configuration)?;
    let app = file.only_app()?.clone();
    let document = file.into_app(&app)?;
    let sources = source_deploy::sources(root).await?;
    Ok(Pass { document, sources })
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
