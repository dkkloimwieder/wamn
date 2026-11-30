//! Resolve an explicit Helm rollback target under the worker's lifecycle lock.

use std::{num::NonZeroU32, time::Duration};

use anyhow::{Context as _, ensure};
use serde::Deserialize as _;
use serde_json::Value;
use tokio::time::Instant;
use wamn_app::app_config::{APP_CONFIG, AppConfig};
use wamn_digest::Digest;
use wamn_kubernetes::helm::require_app_service_route;
use wamn_kubernetes::web_release::{PACKAGE_DIGEST_ANNOTATION, RELEASE_REVISION_ANNOTATION};
use wamn_registry::AppName;
use wamn_registry::Triple;

use super::Platform;
use crate::env::document::WorkloadRelease;

pub(super) async fn target(
    platform: &Platform,
    triple: &Triple,
    app: &AppName,
    release: &str,
    revision: Option<NonZeroU32>,
) -> anyhow::Result<(WorkloadRelease, AppConfig)> {
    let name = crate::app_chart::plan::workload_name(release);
    if let Some(revision) = revision {
        let revision = revision.get();
        let manifest = platform
            .cluster
            .release_manifest(release, revision)
            .await?
            .with_context(|| format!("Helm revision {revision} is absent"))?;
        require_app_service_route(&manifest, &platform.cluster.namespace, release)?;
        let workload = workload(&manifest, &platform.cluster.namespace, &name)?
            .context("rollback revision has no application workload")?;
        return read_app(&workload, revision);
    }
    let live = crate::env::document::workload_release(&platform.cluster, triple, app)
        .await?
        .context("application has no deployed release")?
        .revision;
    for candidate in (1..live).rev() {
        let Some(manifest) = platform
            .cluster
            .release_manifest(release, candidate)
            .await?
        else {
            continue;
        };
        let Some(workload) = workload(&manifest, &platform.cluster.namespace, &name)? else {
            continue;
        };
        let revision = workload["metadata"]["annotations"][RELEASE_REVISION_ANNOTATION]
            .as_str()
            .context("rollback candidate has no content revision")?
            .parse::<u32>()?;
        if revision == candidate {
            require_app_service_route(&manifest, &platform.cluster.namespace, release)?;
            return read_app(&workload, candidate);
        }
    }
    anyhow::bail!("live content revision {live} has nothing older to roll back to")
}

fn workload(manifest: &[u8], namespace: &str, name: &str) -> anyhow::Result<Option<Value>> {
    for document in serde_yaml::Deserializer::from_slice(manifest) {
        let object = Value::deserialize(document)?;
        if object["kind"] == "WorkloadDeployment"
            && object["metadata"]["namespace"] == namespace
            && object["metadata"]["name"] == name
        {
            return Ok(Some(object));
        }
    }
    Ok(None)
}

/// Read the package pin and the application configuration Helm will restore.
fn read_app(workload: &Value, revision: u32) -> anyhow::Result<(WorkloadRelease, AppConfig)> {
    let package_digest: Digest = workload["metadata"]["annotations"][PACKAGE_DIGEST_ANNOTATION]
        .as_str()
        .context("rollback revision has no package digest")?
        .parse()?;
    let app = workload["spec"]["template"]["spec"]["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|component| component["localResources"]["config"][APP_CONFIG].as_str())
        .context("rollback revision has no wamn.app configuration")?;
    Ok((
        WorkloadRelease {
            package_digest,
            revision,
        },
        serde_json::from_str(app)?,
    ))
}

pub(super) fn verify_package_components(
    app: &AppConfig,
    packages: &std::collections::BTreeMap<
        wamn_package::PackageName,
        wamn_component_policy::PackageManifest,
    >,
) -> anyhow::Result<()> {
    let expected = crate::app_chart::plan::published_components(packages).count();
    ensure!(
        app.components.len() == expected,
        "rollback application has a different package component set"
    );
    for component in &app.components {
        let manifest = packages
            .get(&component.package)
            .context("rollback application component names an absent package")?;
        ensure!(
            manifest
                .deploy
                .as_ref()
                .is_some_and(|deploy| deploy.components.values().any(|declared| {
                    crate::app_chart::plan::component_name(
                        &component.package,
                        &declared.descriptor.component,
                    ) == component.name
                        && declared.descriptor.component_digest == component.digest
                })),
            "rollback application component {} differs from its package",
            component.name
        );
    }
    Ok(())
}

pub(super) async fn run(
    platform: &Platform,
    release: &str,
    revision: u32,
    deadline: Instant,
    readiness: Duration,
) -> anyhow::Result<()> {
    platform
        .cluster
        .rollback(release, revision, deadline, readiness)
        .await
}
