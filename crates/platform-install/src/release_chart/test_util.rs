//! Prepared chart fixtures shared by platform command and render tests.

use std::path::Path;

use crate::release_chart;
use crate::release_chart::ImageSet;
use tempfile::TempDir;

pub fn prepared_chart(repository: &Path) -> anyhow::Result<TempDir> {
    let chart = tempfile::tempdir()?;
    let digest = "a".repeat(64);
    release_chart::stamp(
        &repository.join("deploy/charts/app"),
        &ImageSet {
            host: format!("localhost:5001/host:host-build@sha256:{digest}"),
            ingress: format!("registry.example/components/ingress@sha256:{digest}"),
            workflow: format!("registry.example/components/workflow@sha256:{digest}"),
        },
        chart.path(),
    )?;
    release_chart::bundle::prepare_payload(repository, chart.path())?;
    Ok(chart)
}
