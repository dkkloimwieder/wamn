//! Build the source dependency set selected by development.

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;

use crate::{
    BuildMode, BuildRequest, DescribeMode, PreparedSource, build_with_inputs, default_output_root,
    package_output,
};

#[derive(Debug)]
pub(crate) struct SourceInputs {
    pub source: PreparedSource,
    pub paths: BTreeSet<PathBuf>,
}

/// Build source with the caller's describe settings.
pub struct SourceBuilder<'a> {
    pub describe: anyhow::Result<DescribeMode<'a>>,
}

impl fmt::Debug for SourceBuilder<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SourceBuilder")
            .finish_non_exhaustive()
    }
}

impl SourceBuilder<'_> {
    pub(crate) async fn build(
        &self,
        inputs: &SourceInputs,
        mode: BuildMode,
    ) -> anyhow::Result<PathBuf> {
        let source = &inputs.source;
        let output = default_output_root(source.root());
        let describe = *self
            .describe
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        let request = BuildRequest::new(source.root(), &output, describe);
        let built = build_with_inputs(&request, source, &inputs.paths, mode).await?;
        Ok(package_output(&output, &built.package.id))
    }
}
