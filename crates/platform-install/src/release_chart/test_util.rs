//! Prepared chart fixtures shared by platform command and render tests.

use std::path::Path;

use crate::release_chart;
use crate::release_chart::ImageSet;
use serde_json::{Value, json};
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
    let path = chart.path().join("values.yaml");
    let mut values: Value = serde_yaml::from_slice(&std::fs::read(&path)?)?;
    values["platform"]["ctl"] =
        json!({"image":format!("ctl.example/wamn-ctl:ctl-build@sha256:{digest}")});
    values["platform"]["control"]["image"] =
        json!(format!("control.example/control@sha256:{digest}"));
    values["platform"]["identity"]["image"] =
        json!(format!("identity.example/identity@sha256:{digest}"));
    values["platform"]["edge"]["image"] = json!(format!("edge.example/edge@sha256:{digest}"));
    std::fs::write(path, serde_yaml::to_string(&values)?)?;
    Ok(chart)
}
