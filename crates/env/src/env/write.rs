//! Prepare chart inputs, then apply one application's Helm release.
//! Helm handles pending operations and reports rollout failures.

use std::collections::{BTreeMap, BTreeSet};

use crate::app_chart::{
    binding::Binding,
    plan::{self as chart, Publication, PublishedOperation, ValuesInput},
};
use anyhow::Context as _;
use serde_yaml::Value;
use wamn_platform_install::release_chart::bundle::SelectedChart;
use wamn_release::publish_release::{deploy_runtime_schema, deployment_routes, route_contracts};

use super::document::EnvDocument;

/// Build release values from the application selection and artifact repositories.
#[expect(
    clippy::too_many_arguments,
    reason = "release rendering needs separate target, artifact, and repository inputs"
)]
pub fn release_values(
    document: &EnvDocument,
    namespace: &str,
    app: &wamn_registry::AppName,
    package_manifests: &BTreeMap<wamn_package::PackageName, wamn_component_policy::PackageManifest>,
    package_digest: &wamn_digest::Digest,
    bindings: &[Binding],
    integration_repository: &str,
    component_repository: &str,
) -> anyhow::Result<Value> {
    let contracts = route_contracts(package_manifests)?;
    let routes = deployment_routes(
        package_manifests,
        &contracts,
        app,
        package_digest,
        wamn_app::MAX_HOST_CALL_MS,
    )?;
    let schemas = package_manifests
        .iter()
        .map(|(id, package)| Ok((id, deploy_runtime_schema(package, package_manifests)?)))
        .collect::<anyhow::Result<_>>()?;
    let mut operations = BTreeMap::new();
    for ((package, operation), contract) in contracts {
        operations
            .entry(package)
            .or_insert_with(BTreeMap::new)
            .insert(
                operation,
                PublishedOperation {
                    type_: contract.type_,
                    idempotency: contract.idempotency,
                },
            );
    }
    let publication = Publication {
        routes,
        operations,
        schemas,
    };
    let route = chart::roles(
        package_manifests,
        &publication,
        &document.settings.org,
        &document.settings.project,
        &document.settings.env,
        app,
        document.revocation_seconds,
        bindings,
        integration_repository,
    )?;
    let selection = &document.apps[app];
    let apps = BTreeMap::from([(
        app.to_owned(),
        wamn_registry::AppDefinition {
            packages: package_manifests.keys().cloned().collect(),
            connections: BTreeMap::new(),
        },
    )]);
    let mut rendered = chart::values(&ValuesInput {
        namespace,
        org: document.settings.org.clone(),
        project: document.settings.project.clone(),
        env: document.settings.env.clone(),
        manifest_digest: *package_digest,
        client: selection.client.as_ref(),
        apps,
        route,
    })?;
    let repository = wamn_oci_reference::parse_component_artifact_base(component_repository)?;
    let components = chart::published_components(package_manifests)
        .map(|(package, component)| {
            let name = chart::component_name(package, &component.descriptor.component);
            let image = format!(
                "{}/{}@{}",
                repository.registry(),
                repository.repository(),
                component.image_digest
            );
            serde_yaml::to_value(serde_json::json!({"name": name, "image": image}))
        })
        .collect::<Result<Vec<_>, _>>()?;
    rendered["components"]
        .as_sequence_mut()
        .expect("release values contain a component list")
        .extend(components);
    Ok(rendered)
}

/// Read the distinct images that the application workload will pull.
pub(super) fn workload_images<'a>(
    values: &'a Value,
    chart: &'a SelectedChart,
) -> anyhow::Result<BTreeSet<&'a str>> {
    let platform = &values["platform"];
    let ingress = platform["roles"]["ingress"]["image"]
        .as_str()
        .unwrap_or(chart.image("ingress")?);
    let workflow = platform["workflow"]["image"]
        .as_str()
        .unwrap_or(chart.image("workflow")?);
    let mut images = BTreeSet::from([ingress, workflow]);
    for component in values["components"].as_sequence().context("components")? {
        images.insert(component["image"].as_str().context("component image")?);
    }
    Ok(images)
}

#[cfg(test)]
mod tests;
