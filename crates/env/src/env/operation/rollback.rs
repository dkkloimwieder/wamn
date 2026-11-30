//! Read application configuration from a stored rollback workload.

use anyhow::Context as _;
use serde::Deserialize as _;
use serde_json::Value;
use wamn_app::app_config::{APP_CONFIG, AppConfig};
use wamn_kubernetes::web_release::PACKAGE_DIGEST_ANNOTATION;

use crate::env::document::WorkloadRelease;

pub(super) fn read_app(
    manifest: &[u8],
    namespace: &str,
    name: &str,
    revision: u32,
) -> anyhow::Result<(WorkloadRelease, AppConfig)> {
    for document in serde_yaml::Deserializer::from_slice(manifest) {
        let workload = Value::deserialize(document)?;
        if workload["kind"] != "WorkloadDeployment"
            || workload["metadata"]["namespace"] != namespace
            || workload["metadata"]["name"] != name
        {
            continue;
        }
        let package_digest = workload["metadata"]["annotations"][PACKAGE_DIGEST_ANNOTATION]
            .as_str()
            .context("rollback revision has no package digest")?
            .parse()?;
        let app = workload["spec"]["template"]["spec"]["components"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|component| component["localResources"]["config"][APP_CONFIG].as_str())
            .context("rollback revision has no wamn.app configuration")?;
        return Ok((
            WorkloadRelease {
                package_digest,
                revision,
            },
            serde_json::from_str(app)?,
        ));
    }
    anyhow::bail!("rollback revision has no application workload")
}
