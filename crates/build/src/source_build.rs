//! Build the source dependency set selected by development.

use std::collections::BTreeSet;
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
#[derive(Debug)]
pub struct SourceBuilder<'a> {
    pub describe: DescribeMode<'a>,
}

impl SourceBuilder<'_> {
    pub(crate) async fn build(
        &self,
        inputs: &SourceInputs,
        mode: BuildMode,
    ) -> anyhow::Result<PathBuf> {
        let source = &inputs.source;
        let output = default_output_root(source.root());
        let request = BuildRequest::new(source.root(), &output, self.describe);
        let built = build_with_inputs(&request, source, &inputs.paths, mode).await?;
        Ok(package_output(&output, &built.package.id))
    }
}
