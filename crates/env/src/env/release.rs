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
    database::{ConnectionConfig, connection_for},
};
use wamn_registry::{AppName, EnvName, OrgId, Triple, instance_suffix::InstanceSuffix, name};

use super::{Platform, chart_values::project_values, drain};
use crate::{
    env_sql_effects,
    platform_env::{HostCapacity, max_connections, parameters_changed},
    registry::{configuration::AppliedProjectSettings, lifecycle_lock::LifecycleLock},
};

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

/// What to restore if the database does not start with changed parameters.
pub(super) struct PreviousDatabase {
    revision: u32,
    settings: AppliedProjectSettings,
}

#[derive(Debug)]
struct DatabaseStartFailed {
    project: String,
    undo: anyhow::Result<Vec<String>>,
}

impl std::fmt::Display for DatabaseStartFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Project {}. The database did not start with the new parameters. ",
            self.project
        )?;
        match &self.undo {
            Ok(pods) => {
                // PostgreSQL reports a start error as plain text, so the log has no field to read.
                f.write_str("The earlier values are back. ")?;
                if !pods.is_empty() {
                    write!(
                        f,
                        "The PostgreSQL log went with the replaced pod {}. ",
                        pods.join(", ")
                    )?;
                }
                f.write_str(
                    "The cause shows in the database pod log during the wait of the next apply.",
                )
            }
            Err(_) => {
                f.write_str("The undo also failed. Follow docs/operations/database-recovery.md.")
            }
        }
    }
}

impl std::error::Error for DatabaseStartFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.undo.as_ref().err().map(|error| error.as_ref() as _)
    }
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

    /// Read the state to restore, if this apply changes the PostgreSQL parameters.
    pub(super) async fn before_submit(
        &self,
        lock: &LifecycleLock,
        applied: &AppliedProjectSettings,
        capacity: HostCapacity,
    ) -> anyhow::Result<Option<PreviousDatabase>> {
        let target = &self.platform.cluster;
        let settings = env_sql_effects::read_project_applied(lock, self.triple)
            .await?
            .map(|(_, settings)| settings);
        let before = settings.as_ref().map(|settings| &settings.database);
        if !parameters_changed(before, &applied.database, capacity)?
            || !target
                .database_cluster_exists(&name::project_cluster(&self.connection.database))
                .await?
        {
            return Ok(None);
        }
        let revision = helm::deployed_project_revision(target, &self.namespace, &self.name).await?;
        Ok(revision
            .zip(settings)
            .map(|(revision, settings)| PreviousDatabase { revision, settings }))
    }

    pub(super) async fn wait_cluster(
        &self,
        lock: &LifecycleLock,
        previous: Option<PreviousDatabase>,
    ) -> anyhow::Result<Instant> {
        let deadline = Instant::now() + DATABASE_TIMEOUT;
        let cluster = name::project_cluster(&self.connection.database);
        let result = self
            .platform
            .cluster
            .wait_database_cluster(&cluster, DATABASE_TIMEOUT)
            .await;
        match (result, previous) {
            (Err(error), Some(previous)) if error.is::<tokio::time::error::Elapsed>() => {
                Err(DatabaseStartFailed {
                    project: self.triple.to_string(),
                    undo: self.undo_database(lock, &cluster, &previous).await,
                }
                .into())
            }
            (result, _) => result.map(|()| deadline),
        }
    }

    async fn undo_database(
        &self,
        lock: &LifecycleLock,
        cluster: &str,
        previous: &PreviousDatabase,
    ) -> anyhow::Result<Vec<String>> {
        let target = &self.platform.cluster;
        let deadline = super::operation::operation_job_deadline(self.platform).await?
            - 2 * super::worker::ENV_RESULT_TIME;
        timeout_at(deadline, async {
            helm::rollback_project(target, &self.namespace, &self.name, previous.revision).await?;
            // The apply saved the new settings before Helm, and a rollout applies the saved ones.
            env_sql_effects::save_project_applied(lock, self.triple, &previous.settings).await?;
            let pods = target.delete_unready_database_pods(cluster).await?;
            target
                .wait_database_cluster(cluster, deadline.saturating_duration_since(Instant::now()))
                .await?;
            Ok(pods)
        })
        .await
        .context("timed out restoring the database")?
    }

    pub(super) async fn submit(&self, values: &Value) -> anyhow::Result<()> {
        submit_project(self.platform, &self.namespace, &self.name, values).await
    }

    /// Registered readers leave a missing replication slot for gap recovery.
    pub(super) async fn apply_empty_publication(
        &self,
        publication: &str,
        applied: &AppliedProjectSettings,
    ) -> anyhow::Result<()> {
        if !applied.tables.as_deref().unwrap_or_default().is_empty() {
            return Ok(());
        }
        let capture = wamn_postgres::database::capture_configuration(self.connection.clone())?;
        self.platform.prepare_database(self.connection).await?;
        self.platform.prepare_database(&capture).await?;
        let mut owner = wamn_postgres::connect(&self.connection.to_json()?).await?;
        let mut capture = wamn_postgres::connect(&capture.to_json()?).await?;
        crate::capture_sql::apply_empty_publication(
            &mut owner,
            &mut capture,
            &self.connection.database,
            publication,
        )
        .await
    }

    pub(super) async fn pause_reader(&self, values: &Value) -> anyhow::Result<()> {
        // Stopping compute keeps unfinished runs and their application releases.
        let cluster = &self.platform.cluster;
        helm::recover_project_pending(cluster, &self.namespace, &self.name, async |_, recovery| {
            self.require_runs_finished(false, recovery, None).await
        })
        .await?;
        self.submit(values).await?;
        cluster.wait_reader_stopped(self.triple).await
    }

    pub(super) async fn wait_for_limits(
        &self,
        owner: &str,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        self.limits.wait(owner, deadline).await
    }

    async fn require_runs_finished(
        &self,
        check_runs: bool,
        recovery: Option<(&[u8], &[u8])>,
        selected: Option<Option<&AppName>>,
    ) -> anyhow::Result<()> {
        let database = &self.connection.database;
        let cluster = name::project_cluster(database);
        if (!check_runs && recovery.is_none())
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
        if let Some((_, previous)) = recovery {
            prepare_capture(&mut connection, self.connection).await?;
            require_rollback_mappings(&mut connection, previous).await?;
        }
        if !check_runs {
            return Ok(());
        }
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

#[derive(Debug)]
pub(crate) struct UnmappedRollbackTable {
    relation: String,
}

impl std::fmt::Display for UnmappedRollbackTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Rollback would publish {} without a committed mapping. Apply a corrected release first.",
            self.relation
        )
    }
}

impl std::error::Error for UnmappedRollbackTable {}

pub(crate) async fn require_rollback_mappings(
    connection: &mut sqlx::PgConnection,
    mut previous: &[u8],
) -> anyhow::Result<()> {
    let mut tables = Vec::new();
    for object in helm::manifest_documents(&mut previous) {
        let object = object?;
        if object["apiVersion"] != "postgresql.cnpg.io/v1" || object["kind"] != "Publication" {
            continue;
        }
        let targets = object["spec"]["target"]["objects"]
            .as_array()
            .context("rollback Publication has no table list")?;
        for target in targets {
            let table = &target["table"];
            let schema = table["schema"]
                .as_str()
                .context("missing publication schema")?;
            let name = table["name"]
                .as_str()
                .context("missing publication table")?;
            tables.push(wamn_package::package_schema::PublicationTable {
                schema: schema.parse()?,
                name: name.parse()?,
            });
        }
    }
    if tables.is_empty() {
        return Ok(());
    }

    let maps = crate::apply_package::entity_maps::relation_maps_sql(connection).await?;
    let maps = if maps.is_empty() {
        "SELECT NULL::text AS map_schema, NULL::text AS map_table, NULL::oid AS relation_oid WHERE false"
    } else {
        &maps
    };
    let unmapped: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT format('%I.%I', n.nspname, c.relname)
         FROM jsonb_to_recordset($1) AS t(schema text, name text)
         JOIN pg_catalog.pg_namespace n ON n.nspname = t.schema
         JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid AND c.relname = t.name
         WHERE NOT EXISTS (SELECT FROM ({maps}) m
                           WHERE m.map_schema = t.schema AND m.map_table = $2
                             AND m.relation_oid = c.oid)
         LIMIT 1"
    )))
    .bind(sqlx::types::Json(&tables))
    .bind(wamn_package::manifest::ENTITY_TABLE)
    .fetch_optional(&mut *connection)
    .await?;
    if let Some(relation) = unmapped {
        return Err(UnmappedRollbackTable { relation }.into());
    }
    crate::capture_sql::install_event_triggers(connection, &tables).await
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

    async fn wait(&self, input: &str, deadline: Instant) -> anyhow::Result<()> {
        let mut last_connection_error = None;
        let result = timeout_at(deadline, async {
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
    publication: Option<super::operation::PublicationSelection>,
    paused: bool,
) -> anyhow::Result<()> {
    let mut applied = env_sql_effects::require_project_applied(system, triple).await?;
    let apps = env_sql_effects::active_apps(system, triple).await?;
    let capacity = env_sql_effects::host_capacity(system, &triple.org, &triple.env).await?;
    let paused = paused || applied.restoring.is_some();
    let deploying = publication.is_some();
    if let Some(selection) = publication {
        applied.schemas = selection.schemas;
        applied.tables = Some(selection.tables);
    } else {
        super::operation::publication_selection(
            platform,
            connection,
            &name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance),
            &mut applied.schemas,
            &mut applied.tables,
            false,
        )
        .await?;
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
        release
            .apply_empty_publication(&publication, &applied)
            .await?;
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

// Suspension and rollback can submit a publication before the first refresh.
async fn prepare_capture(
    db: &mut sqlx::PgConnection,
    connection: &ConnectionConfig,
) -> anyhow::Result<()> {
    if !crate::capture_sql::event_function_exists(db).await? {
        super::database::configure_database(db, connection).await?;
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
    prepare_capture(&mut database, connection).await?;
    crate::capture_sql::install_event_triggers(&mut database, tables).await?;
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
    deadline: Instant,
) -> anyhow::Result<()> {
    let target = &platform.cluster;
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
    Ok(())
}

pub(super) async fn retain_capture(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    instance: &InstanceSuffix,
) -> anyhow::Result<()> {
    let mut applied = env_sql_effects::require_project_applied(system, triple).await?;
    let connection = connection_for(triple, instance, &platform.cluster.namespace);
    super::operation::publication_selection(
        platform,
        &connection,
        &name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance),
        &mut applied.schemas,
        &mut applied.tables,
        false,
    )
    .await?;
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
    reconcile_publication(platform, triple, instance, &connection, &applied).await?;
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
