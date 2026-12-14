//! Apply and observe the environment releases in Kubernetes.

use anyhow::{Context as _, ensure};
use serde_json::Value;
use std::{cell::Cell, collections::BTreeSet, path::Path, time::Duration};
use tokio::time::{Instant, timeout_at};
use wamn_kubernetes::{
    Target,
    helm::{self, Install, Wait},
};
use wamn_postgres::{
    connection_readiness::connect_with_retry,
    database::{ConnectionConfig, connection_for},
};
use wamn_registry::{AppName, EnvName, OrgId, Triple, instance_suffix::InstanceSuffix, name};

use super::{Platform, chart_values::project_values, drain};
use crate::{
    env_sql_effects,
    platform_env::{HostCapacity, max_connections},
    registry::{configuration::AppliedProjectSettings, lifecycle_lock::LifecycleLock},
};

mod settings;

// Hosts can hold connections through a 180 s smart shutdown on each instance.
const DATABASE_TIMEOUT: Duration = Duration::from_secs(600);

fn host_recovery_wait(values: &Value) -> Wait {
    // A rollback can restore hosts with revoked NATS credentials. An empty release
    // has no placement and removes the host Deployment altogether.
    if values["placement"]["replicas"].as_u64().unwrap_or(0) == 0 {
        Wait::None
    } else {
        Wait::Watcher
    }
}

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
    helm::recover_pending(target, &namespace, &name, host_recovery_wait(values)).await?;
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

    pub(super) async fn pause_reader(&self, values: &Value) -> anyhow::Result<()> {
        // Stopping compute keeps unfinished runs and their application releases.
        let cluster = &self.platform.cluster;
        helm::recover_pending(cluster, &self.namespace, &self.name, Wait::None).await?;
        self.submit(values).await?;
        cluster.wait_reader_stopped(self.triple).await
    }

    pub(super) async fn wait_for_settings(
        &self,
        owner: &str,
        parameters: &Value,
        check_limits: bool,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        self.limits
            .wait(
                owner,
                parameters
                    .as_object()
                    .context("missing project database parameters")?,
                check_limits,
                deadline,
            )
            .await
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

    async fn wait(
        &self,
        input: &str,
        parameters: &serde_json::Map<String, Value>,
        check_limits: bool,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let mut last_connection_error = None;
        let mut differences = Vec::new();
        let mut skipped = BTreeSet::new();
        let names: Vec<_> = parameters.keys().map(String::as_str).collect();
        let result = timeout_at(deadline, async {
            loop {
                let mut connection = connect_with_retry(input, |error| {
                    last_connection_error = Some(error);
                    Ok(())
                })
                .await?;
                let probe = async {
                    let running = settings::running(&mut connection, &names).await?;
                    let mut mismatches = settings::differences(parameters, &running, &mut skipped);
                    if check_limits && Self::running(&mut connection).await?.as_ref() != Some(self)
                    {
                        mismatches.push(format!(
                            "waiting for app connection limit {} and max_connections {}",
                            self.app, self.server
                        ));
                    }
                    Ok::<_, sqlx::Error>(mismatches)
                }
                .await;
                match probe {
                    Ok(actual) if actual.is_empty() => return Ok(()),
                    Ok(actual) => {
                        differences = actual;
                        last_connection_error = None;
                    }
                    Err(error)
                        if wamn_postgres::connection_lost(&error)
                            || matches!(
                                error
                                    .as_database_error()
                                    .and_then(sqlx::error::DatabaseError::code)
                                    .as_deref(),
                                Some("57P01" | "57P02" | "57P03")
                            ) =>
                    {
                        last_connection_error = Some(error.into());
                    }
                    Err(error) => return Err(error.into()),
                }
                drop(connection);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await;
        match result {
            Ok(result) => result,
            Err(elapsed) => Err(last_connection_error.unwrap_or_else(|| elapsed.into()))
                .with_context(|| {
                    format!(
                        "Timed out waiting for PostgreSQL settings: {}",
                        differences.join(", ")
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
    publication: Option<super::operation::PublicationSelection>,
    paused: bool,
) -> anyhow::Result<()> {
    let mut applied = env_sql_effects::require_project_applied(system, triple).await?;
    let apps = env_sql_effects::app_names(system, triple).await?;
    let capacity = env_sql_effects::host_capacity(system, &triple.org, &triple.env).await?;
    let deploying = publication.is_some();
    if let Some(selection) = publication {
        applied.schemas = selection.schemas;
        applied.tables = Some(selection.tables);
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
    reconcile_publication(platform, triple, instance, connection, &applied).await?;
    if applied.tables.is_some() {
        env_sql_effects::save_project_applied(system, triple, &applied).await?;
    }
    release.submit(&values).await?;
    if deploying {
        let publication =
            name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
        env_sql_effects::wait_publication(
            &connection.to_json()?,
            &publication,
            applied.tables.as_deref().unwrap_or_default(),
        )
        .await?;
        if !paused {
            platform.cluster.wait_reader_ready(triple).await?;
        }
    }
    Ok(())
}

/// Compare the real tables before submitting the chart. CloudNativePG skips an
/// unchanged Publication generation, even when a migration replaces a table.
pub(super) async fn reconcile_publication(
    platform: &Platform,
    triple: &Triple,
    instance: &InstanceSuffix,
    connection: &ConnectionConfig,
    applied: &AppliedProjectSettings,
) -> anyhow::Result<()> {
    let tables = applied.tables.as_deref().unwrap_or_default();
    if tables.is_empty() {
        return Ok(());
    }
    platform.prepare_database(connection).await?;
    let mut database = wamn_postgres::connect(&connection.to_json()?).await?;
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
    let Some(target) = platform
        .cluster
        .publication_target(&connection.database)
        .await?
    else {
        return Ok(());
    };
    // A changed target already triggers the operator. Only repair drift when
    // Helm would leave the current generation unchanged.
    let expected = tables
        .iter()
        .map(|table| {
            serde_json::json!({"table": {
                "schema": table.schema, "name": table.name, "only": true
            }})
        })
        .collect::<Vec<_>>();
    if target["objects"] == Value::Array(expected)
        && !env_sql_effects::cdc_in_place(&mut database, &publication, tables).await?
    {
        // The chart recreates the controller object, which reconciles the
        // retained PostgreSQL publication even when the chart did not change.
        platform
            .cluster
            .remove_publication(&connection.database, "retain")
            .await?;
    }
    Ok(())
}

pub(super) async fn wait_database(
    platform: &Platform,
    owner: &ConnectionConfig,
    capture: &ConnectionConfig,
) -> anyhow::Result<Instant> {
    let deadline = Instant::now() + DATABASE_TIMEOUT;
    let target = &platform.cluster;
    let cluster = name::project_cluster(&owner.database);
    target
        .wait_database_cluster(&cluster, deadline.saturating_duration_since(Instant::now()))
        .await?;
    wamn_kubernetes::platform_env::wait_database_applied(
        target,
        &owner.database,
        deadline.saturating_duration_since(Instant::now()),
    )
    .await?;
    timeout_at(deadline, async {
        target
            .wait_database_certificates(&owner.credentials.name, &capture.credentials.name)
            .await?;
        platform.prepare_database(owner).await
    })
    .await
    .context("timed out preparing project database credentials")??;
    Ok(deadline)
}

pub(super) async fn retain_capture(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    instance: &InstanceSuffix,
) -> anyhow::Result<()> {
    let applied = env_sql_effects::require_project_applied(system, triple).await?;
    let connection = connection_for(triple, instance, &platform.cluster.namespace);
    let capacity = env_sql_effects::host_capacity(system, &triple.org, &triple.env).await?;
    let mut values = project_values(
        platform,
        triple,
        instance,
        &connection,
        &applied,
        capacity,
        std::iter::empty(),
    )?;
    values["cdcReader"]["pause"] = true.into();
    // Remove the application database configuration and host access.
    values["databaseConfig"] = Value::Null;
    values["controlLogin"] = Value::Null;
    let release = ProjectRelease::new(platform, triple, &connection, capacity)?;
    release.recover(None).await?;
    release.require_installed().await?;
    release.require_current_runs_finished(None).await?;
    release.submit(&values).await?;
    platform.cluster.wait_reader_stopped(triple).await
}

#[test]
fn only_recovery_to_a_running_host_waits_for_readiness() {
    let mut values = serde_json::json!({});
    assert!(matches!(host_recovery_wait(&values), Wait::None));
    values["placement"]["replicas"] = 0.into();
    assert!(matches!(host_recovery_wait(&values), Wait::None));
    values["placement"]["replicas"] = 1.into();
    assert!(matches!(host_recovery_wait(&values), Wait::Watcher));
}
