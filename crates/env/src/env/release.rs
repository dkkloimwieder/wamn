//! Apply and observe the environment releases in Kubernetes.

use anyhow::{Context as _, ensure};
use serde_json::Value;
use std::{cell::Cell, path::Path, time::Duration};
use tokio::time::{Instant, timeout_at};
use wamn_kubernetes::{
    Target,
    helm::{self, Install, Wait},
};
use wamn_postgres::{
    connection_readiness::connect_with_retry,
    database::{ConnectionConfig, capture_configuration, connection_for},
};
use wamn_registry::{AppName, EnvName, OrgId, Triple, instance_suffix::InstanceSuffix, name};

use super::{Platform, chart_values::project_values, drain};
use crate::{
    env_sql_effects,
    platform_env::{HostCapacity, max_connections},
    registry::{configuration::AppliedProjectSettings, lifecycle_lock::LifecycleLock},
};

/// Recover and upgrade the host release, then wait for readiness.
pub(super) async fn upgrade_host(
    platform: &Platform,
    org: &OrgId,
    env: &EnvName,
    values: &Value,
) -> anyhow::Result<()> {
    let target = &platform.cluster;
    let name = name::env_host_name(org, env);
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("values.yaml");
    std::fs::write(&path, serde_json::to_vec(values)?)?;
    let chart = platform.chart_directory()?.join("platform/env");
    let namespace = helm::org_release_namespace(&target.namespace);
    helm::recover_pending(target, &namespace, &name, Wait::Watcher).await?;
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
}

/// Upgrade one application after release recovery, SQL and workflow checks.
/// Helm reserves time for rollback within the deploy Job deadline.
pub(super) async fn apply_app(
    target: &Target,
    chart: &Path,
    name: &str,
    values: &Value,
    deadline: Instant,
    readiness: Duration,
) -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("app.yaml");
    std::fs::write(&path, serde_saphyr::to_string(values)?)?;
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
    platform: &Platform,
    namespace: &str,
    name: &str,
    values: &Value,
) -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("values.yaml");
    std::fs::write(&path, serde_json::to_vec(values)?)?;
    helm::upgrade(
        &platform.cluster,
        namespace,
        &platform.chart_directory()?.join("platform/project"),
        name,
        &[&path],
        Wait::None,
        Install::ExistingNamespace,
    )
    .await
}

pub(super) struct ProjectRelease<'a> {
    pub(super) platform: &'a Platform,
    pub(super) triple: &'a Triple,
    pub(super) connection: &'a ConnectionConfig,
    namespace: String,
    name: String,
    limits: ConnectionLimits,
    check_all_apps: Cell<bool>,
}

impl<'a> ProjectRelease<'a> {
    pub(super) fn new(
        platform: &'a Platform,
        triple: &'a Triple,
        connection: &'a ConnectionConfig,
        capacity: HostCapacity,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            platform,
            triple,
            connection,
            namespace: helm::org_release_namespace(&platform.cluster.namespace),
            name: name::project_env_resource_name(&triple.org, &triple.project, &triple.env),
            limits: ConnectionLimits {
                app: i32::try_from(crate::roles::app_connection_limit(capacity))?,
                server: i32::try_from(max_connections(capacity))?,
            },
            check_all_apps: Cell::new(false),
        })
    }

    pub(super) async fn recover(&self, selected: Option<Option<&AppName>>) -> anyhow::Result<()> {
        helm::recover_project_pending(
            &self.platform.cluster,
            &self.namespace,
            &self.name,
            async |deployed, pending| {
                self.require_runs_finished(deployed, pending, selected)
                    .await
            },
        )
        .await
    }

    async fn require_installed(&self) -> anyhow::Result<()> {
        ensure!(
            self.platform
                .cluster
                .project_release_exists(&self.name)
                .await?,
            "project release {}/{} is absent",
            self.namespace,
            self.name
        );
        Ok(())
    }

    pub(super) async fn require_current_runs_finished(
        &self,
        selected: Option<Option<&AppName>>,
    ) -> anyhow::Result<()> {
        let deployed = helm::has_deployed_project_revision(
            &self.platform.cluster,
            &self.namespace,
            &self.name,
        )
        .await?;
        self.require_runs_finished(deployed, None, selected).await
    }

    pub(super) async fn submit(&self, values: &Value) -> anyhow::Result<()> {
        submit_project(self.platform, &self.namespace, &self.name, values).await
    }

    pub(super) async fn wait_for_limits(&self, owner: &str) -> anyhow::Result<()> {
        self.limits.wait(owner).await
    }

    async fn require_runs_finished(
        &self,
        deployed: bool,
        recovery: Option<(&[u8], &[u8])>,
        selected: Option<Option<&AppName>>,
    ) -> anyhow::Result<()> {
        let database = &self.connection.database;
        let cluster = name::project_cluster(database);
        if !deployed
            || !self
                .platform
                .cluster
                .database_cluster_exists(&cluster)
                .await?
        {
            return Ok(());
        }
        self.platform.prepare_database(self.connection).await?;
        let mut connection = crate::platform_database::wait_project_connection(
            &self.connection.to_json()?,
            database,
        )
        .await?;
        let running = ConnectionLimits::running(&mut connection).await?;
        let recovery_changes_limits = if let Some((pending, previous)) = recovery {
            ConnectionLimits::manifest(pending, &cluster)? != running
                || ConnectionLimits::manifest(previous, &cluster)? != running
        } else {
            false
        };
        if running.as_ref() != Some(&self.limits) || recovery_changes_limits {
            self.check_all_apps.set(true);
        }
        let app = if self.check_all_apps.get() {
            None
        } else if let Some(app) = selected {
            app
        } else {
            return Ok(());
        };
        // A new cluster can accept connections before project setup creates the run table.
        let runs_exist: bool = sqlx::query_scalar("SELECT to_regclass('wamn_run.run') IS NOT NULL")
            .fetch_one(&mut connection)
            .await?;
        if runs_exist {
            let unfinished =
                env_sql_effects::unfinished(&mut connection, &self.triple.env, app).await?;
            ensure!(unfinished.is_empty(), "{}", drain::describe(&unfinished));
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ConnectionLimits {
    app: i32,
    server: i32,
}

impl ConnectionLimits {
    fn from_role_values(roles: &Value, maximum: Option<i32>) -> anyhow::Result<Self> {
        let app = roles
            .as_array()
            .context("project chart has no PostgreSQL roles")?
            .iter()
            .find(|role| role["name"] == wamn_role::APP_LOGIN)
            .and_then(|role| role["connectionLimit"].as_i64())
            .and_then(|limit| i32::try_from(limit).ok())
            .context("project chart has no app login connection limit")?;
        Ok(Self {
            app,
            server: maximum.context("project chart has no valid max_connections")?,
        })
    }

    fn manifest(mut manifest: &[u8], cluster: &str) -> anyhow::Result<Option<Self>> {
        for object in helm::manifest_documents(&mut manifest) {
            let object = object?;
            if object["apiVersion"] == "postgresql.cnpg.io/v1"
                && object["kind"] == "Cluster"
                && object["metadata"]["name"] == cluster
            {
                let spec = &object["spec"];
                let maximum = spec["postgresql"]["parameters"]["max_connections"]
                    .as_str()
                    .and_then(|limit| limit.parse().ok());
                return Self::from_role_values(&spec["managed"]["roles"], maximum).map(Some);
            }
        }
        Ok(None)
    }

    async fn running(connection: &mut sqlx::PgConnection) -> Result<Option<Self>, sqlx::Error> {
        let actual: Option<(i32, i32)> = sqlx::query_as(
            "SELECT rolconnlimit, current_setting('max_connections')::integer
             FROM pg_catalog.pg_roles WHERE rolname=$1 AND rolcanlogin",
        )
        .bind(wamn_role::APP_LOGIN)
        .fetch_optional(connection)
        .await?;
        Ok(actual.map(|(app, server)| Self { app, server }))
    }

    async fn wait(&self, input: &str) -> anyhow::Result<()> {
        let mut last_connection_error = None;
        let result = tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let mut connection = connect_with_retry(input, |error| {
                    last_connection_error = Some(error);
                    Ok(())
                })
                .await?;
                match Self::running(&mut connection).await {
                    Ok(Some(actual)) if actual == *self => return Ok(()),
                    Ok(_) => {}
                    Err(error @ sqlx::Error::Io(_)) => last_connection_error = Some(error.into()),
                    Err(sqlx::Error::Database(error))
                        if matches!(error.code().as_deref(), Some("57P01" | "57P02" | "57P03")) =>
                    {
                        last_connection_error = Some(sqlx::Error::Database(error).into());
                    }
                    Err(error) => return Err(error.into()),
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await;
        match result {
            Ok(result) => result,
            Err(elapsed) => Err(last_connection_error.unwrap_or_else(|| elapsed.into()))
                .with_context(|| {
                    format!(
                        "Timed out waiting for app connection limit {} and max_connections {}",
                        self.app, self.server
                    )
                }),
        }
    }
}

pub(super) async fn update_capture(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    instance: &InstanceSuffix,
    connection: &ConnectionConfig,
    publication: Option<&super::operation::PublicationSelection>,
    paused: bool,
) -> anyhow::Result<()> {
    let mut applied = env_sql_effects::require_project_applied(system, triple).await?;
    let apps = env_sql_effects::app_names(system, triple).await?;
    let capacity = env_sql_effects::host_capacity(system, &triple.org, &triple.env).await?;
    if let Some(selection) = publication {
        applied.schemas.clone_from(&selection.schemas);
        applied.tables = Some(selection.tables.clone());
    } else if applied.tables.is_none() && !applied.schemas.is_empty() {
        let owner = connection.to_json()?;
        let selection = super::operation::publication_selection(platform, &owner).await?;
        applied.schemas = selection.schemas;
        applied.tables = Some(selection.tables);
    }
    let mut values = project_values(
        platform,
        triple,
        instance,
        connection,
        &applied,
        capacity,
        apps.iter(),
    )?;
    values["cdcReader"]["pause"] = paused.into();
    let release = ProjectRelease::new(platform, triple, connection, capacity)?;
    release.recover(None).await?;
    release.require_installed().await?;
    release.require_current_runs_finished(None).await?;
    reconcile_publication(platform, system, triple, instance, connection, &applied).await?;
    if applied.tables.is_some() {
        env_sql_effects::save_project_applied(system, triple, &applied).await?;
    }
    release.submit(&values).await
}

/// Compare the real tables before submitting the chart. CloudNativePG skips an
/// unchanged Publication generation, even when a migration replaces a table.
pub(super) async fn reconcile_publication(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    instance: &InstanceSuffix,
    connection: &ConnectionConfig,
    applied: &AppliedProjectSettings,
) -> anyhow::Result<()> {
    if !platform
        .cluster
        .publication_exists(&connection.database)
        .await?
    {
        return Ok(());
    }
    let tables = applied.tables.as_deref().unwrap_or_default();
    if tables.is_empty() {
        delete_reader(platform, system, triple, instance, Some(applied)).await?;
        let capture = capture_configuration(connection.clone())?;
        let name = name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
        drop_capture_if_present(platform, connection, &capture, &name).await?;
        return platform
            .cluster
            .remove_publication(&connection.database, "delete")
            .await;
    }
    platform.prepare_database(connection).await?;
    let mut database = wamn_postgres::connect(&connection.to_json()?).await?;
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
    if !env_sql_effects::cdc_in_place(&mut database, &publication, tables).await? {
        // The chart recreates the controller object, which reconciles the
        // retained PostgreSQL publication even when the chart did not change.
        platform
            .cluster
            .remove_publication(&connection.database, "retain")
            .await?;
    }
    Ok(())
}

pub(super) async fn prepare_capture(
    platform: &Platform,
    triple: &Triple,
    instance: &InstanceSuffix,
    owner: &ConnectionConfig,
    schemas: &[wamn_package::canonical_name::CanonicalName],
    tables: &[wamn_package::package_schema::PublicationTable],
) -> anyhow::Result<()> {
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
    let capture = capture_configuration(owner.clone())?;
    if tables.is_empty() {
        platform.cluster.wait_reader_stopped(triple).await?;
        return drop_capture_if_present(platform, owner, &capture, &publication).await;
    }
    platform.prepare_database(&capture).await?;
    env_sql_effects::prepare_cdc(
        &owner.to_json()?,
        &capture.to_json()?,
        &owner.database,
        &publication,
        schemas,
        tables,
    )
    .await
}

async fn drop_capture_if_present(
    platform: &Platform,
    owner: &ConnectionConfig,
    capture: &ConnectionConfig,
    publication: &str,
) -> anyhow::Result<()> {
    if env_sql_effects::capture_exists(owner, publication, false).await? {
        platform.prepare_database(capture).await?;
        env_sql_effects::drop_capture(capture, publication, false).await?;
    }
    Ok(())
}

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
    applied: Option<&AppliedProjectSettings>,
) -> anyhow::Result<()> {
    let target = &platform.cluster;
    if let Some(applied) = applied {
        let configuration = env_sql_effects::read_locked_configuration(system, triple).await?;
        let connection = connection_for(triple, instance, &target.namespace);
        let capacity = env_sql_effects::host_capacity(system, &triple.org, &triple.env).await?;
        let mut values = project_values(
            platform,
            triple,
            instance,
            &connection,
            applied,
            capacity,
            configuration
                .iter()
                .flat_map(|configuration| configuration.apps.keys()),
        )?;
        values["cdcReader"]["pause"] = true.into();
        let release = ProjectRelease::new(platform, triple, &connection, capacity)?;
        release.recover(None).await?;
        release.require_installed().await?;
        release.require_current_runs_finished(None).await?;
        if let Some(previous) = target.publication_target(&connection.database).await? {
            set_publication_deletion(&mut values["publication"], previous);
        }
        release.submit(&values).await?;
    }
    target.wait_reader_stopped(triple).await
}

pub(super) fn set_publication_deletion(publication: &mut Value, previous: Value) {
    publication["previousTarget"] = previous;
    publication["reclaimPolicy"] = "delete".into();
}
