//! Read application configuration from a stored rollback workload.

use anyhow::Context as _;
use wamn_app::app_config::{APP_CONFIG, AppConfig};
use wamn_kubernetes::web_release::PACKAGE_DIGEST_ANNOTATION;

use crate::env::document::WorkloadRelease;

pub(super) fn read_app(
    mut manifest: &[u8],
    namespace: &str,
    name: &str,
    revision: u32,
) -> anyhow::Result<(WorkloadRelease, AppConfig)> {
    for workload in wamn_kubernetes::helm::manifest_documents(&mut manifest) {
        let workload = workload?;
        if workload["kind"] != wamn_kubernetes_client::client::WORKLOAD_KIND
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
            serde_json::from_str(app)
                .map_err(|_| anyhow::anyhow!("decode rollback application configuration"))?,
        ));
    }
    anyhow::bail!("rollback revision has no application workload")
}
