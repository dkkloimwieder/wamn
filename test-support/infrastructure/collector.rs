//! Render the collector for interface tests.

use serde_json::Value;
use std::path::Path;

use crate::containers::{PLATFORM_CHART, render_platform_with};

/// Render the platform collector chart with GCP configuration and test environment values.
pub fn deployed_collector() -> anyhow::Result<Vec<Value>> {
    let chart = Path::new(PLATFORM_CHART);
    let values: Value = serde_yaml::from_slice(&std::fs::read(chart.join("values-gcp.yaml"))?)?;
    render_platform_with(&values, &[])
}
