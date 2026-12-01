//! Apply and observe the environment releases in Kubernetes.

use anyhow::{Context as _, ensure};
use serde_json::Value;
use std::{path::Path, pin::Pin, time::Duration};
use tokio::time::{Instant, timeout_at};
use wamn_kubernetes::{
    Target,
    helm::{self, Install, Wait},
};
use wamn_package::canonical_name::CanonicalName;
use wamn_postgres::database::{ConnectionConfig, connection_for};
use wamn_registry::{Triple, instance_suffix::InstanceSuffix, name};

use super::{Platform, chart_values::project_values};
use crate::{
    env_sql_effects,
    registry::{configuration::AppliedProjectSettings, lifecycle_lock::LifecycleLock},
};

/// Recover the host release and prepare one upgrade that waits for readiness.
pub(super) async fn prepare_host_upgrade<'a>(
    target: &'a Target,
    chart: &Path,
    name: String,
    values: &Value,
) -> anyhow::Result<Upgrade<'a>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("values.yaml");
    std::fs::write(&path, serde_json::to_vec(values)?)?;
    let chart = chart.join("platform/env");
    let namespace = helm::org_release_namespace(&target.namespace);
    helm::recover_pending(target, &namespace, &name, Wait::Watcher).await?;
    Ok(Box::pin(async move {
        let _directory = directory;
        helm::upgrade(
            target,
            &namespace,
            &chart,
            &name,
            &[&path],
            Wait::Watcher,
            Install::SkipCrds,
        )
        .await
        .with_context(|| format!("upgrade environment host {name}"))
    }))
}

/// Upgrade one application after release recovery, SQL and workflow checks.
/// Helm reserves time for rollback within the deploy Job deadline.
pub(super) async fn apply_app(
    target: &Target,
    chart: &Path,
    name: &str,
    values: &serde_yaml::Value,
    deadline: Instant,
    readiness: Duration,
) -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("app.yaml");
    std::fs::write(&path, serde_yaml::to_string(values)?)?;
    let namespace = helm::org_release_namespace(&target.namespace);
    timeout_at(deadline, async {
        let wait = Wait::WatcherUntil {
            deadline,
            readiness,
        };
        helm::upgrade(
            target,
            &namespace,
            &chart.join("platform/app"),
            name,
            &[&path],
            wait,
            Install::SkipCrds,
        )
        .await
    })
    .await
    .with_context(|| {
        format!("deploy Job deadline reached applying Helm release {namespace}/{name}")
    })?
}

pub(super) async fn submit_project(
    target: &Target,
    chart: &Path,
    namespace: &str,
    name: &str,
    values: &Value,
) -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("values.yaml");
    std::fs::write(&path, serde_json::to_vec(values)?)?;
    helm::upgrade(
        target,
        namespace,
        &chart.join("platform/project"),
        name,
        &[&path],
        Wait::None,
        Install::ExistingNamespace,
    )
    .await
}

/// Recover an installed project before reading its resources.
async fn recover_project(target: &Target, name: &str) -> anyhow::Result<String> {
    let namespace = helm::org_release_namespace(&target.namespace);
    helm::recover_pending(target, &namespace, name, Wait::None).await?;
    ensure!(
        target.project_release_exists(name).await?,
        "project release {namespace}/{name} is absent"
    );
    Ok(namespace)
}

pub(super) async fn update_capture(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    instance: &InstanceSuffix,
    connection: &ConnectionConfig,
    publication: Option<&[CanonicalName]>,
    paused: bool,
) -> anyhow::Result<()> {
    let target = &platform.cluster;
    let mut applied = env_sql_effects::require_project_applied(system, triple).await?;
    let apps = env_sql_effects::app_names(system, triple).await?;
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let namespace = recover_project(target, &release).await?;
    if let Some(schemas) = publication {
        applied.schemas = schemas.to_vec();
        env_sql_effects::save_project_applied(system, triple, &applied).await?;
    }
    let mut values = project_values(
        platform,
        triple,
        instance,
        connection,
        Some(&applied),
        apps.iter(),
    )?;
    values["cdcReader"]["pause"] = paused.into();
    submit_project(target, &platform.chart, &namespace, &release, &values).await
}

/// The pending host upgrade after preparation completes.
pub(super) type Upgrade<'a> = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>>;

pub(super) async fn wait_database(
    target: &Target,
    owner: &ConnectionConfig,
    capture: &ConnectionConfig,
) -> anyhow::Result<()> {
    let cluster = name::project_cluster(&owner.database);
    target.wait_database_cluster(&cluster).await?;
    wamn_kubernetes::platform_env::wait_database_applied(
        target,
        &owner.database,
        Duration::from_secs(120),
    )
    .await?;

    target
        .wait_database_certificates(&owner.credentials.name, &capture.credentials.name)
        .await
}

pub(super) async fn delete_reader(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    instance: &InstanceSuffix,
    release: Option<(&str, &AppliedProjectSettings)>,
) -> anyhow::Result<()> {
    let target = &platform.cluster;
    if let Some((release, applied)) = release {
        let namespace = recover_project(target, release).await?;
        let configuration = env_sql_effects::read_locked_configuration(system, triple).await?;
        let connection = connection_for(triple, instance, &target.namespace);
        let mut values = project_values(
            platform,
            triple,
            instance,
            &connection,
            Some(applied),
            configuration
                .iter()
                .flat_map(|configuration| configuration.apps.keys()),
        )?;
        values["cdcReader"]["pause"] = true.into();
        values["publication"]["reclaimPolicy"] = "delete".into();
        submit_project(target, &platform.chart, &namespace, release, &values).await?;
    }
    target.wait_reader_stopped(triple).await
}
