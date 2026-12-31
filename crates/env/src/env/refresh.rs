//! Apply active projects and the host, then pause readers of inactive projects.

use anyhow::Context as _;
use serde_json::{Value, json};
use std::{cell::Cell, collections::BTreeMap};
use wamn_kubernetes::deployment_components::PostgresSettings;
use wamn_platform_install::{
    env_install::record_applied_bundle,
    platform_event::{self, EventType, Outcome},
};
use wamn_postgres::{
    database::{capture_configuration, connection_for},
    provisioning_transaction::provisioning_transaction,
};
use wamn_registry::{
    AppName, EnvName, OrgId, ProjectId, Triple, instance_suffix::InstanceSuffix, name,
};

use super::{
    Platform, broker, chart_values, database,
    document::{Client, Database, EnvDocument},
    ensure as resources, lifecycle,
    release::ProjectRelease,
};
use crate::{
    env_sql_effects,
    platform_env::HostCapacity,
    registry::{
        configuration::{self, AppliedProjectSettings, StoredProject},
        lifecycle_lock::LifecycleLock,
    },
};

const FAILURE_SUMMARY: &str = "The environment refresh Job failed.";

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Refresh { inputs_digest: wamn_digest::Digest },
    Compute { stop: bool },
}

impl Mode {
    fn stops(self, active: bool) -> bool {
        !active || matches!(self, Self::Compute { stop: true })
    }
}

pub(super) async fn run(
    platform: &mut Platform,
    org: &OrgId,
    env: &EnvName,
    command_id: uuid::Uuid,
    mode: Mode,
) -> anyhow::Result<Value> {
    let job = platform.cluster.current_job().await?;
    let deadline = super::operation::job_deadline(&job)?;
    let job_name = job["metadata"]["name"]
        .as_str()
        .context("worker Job name is absent")?;
    let namespace = job["metadata"]["namespace"]
        .as_str()
        .context("worker Job namespace is absent")?;
    let mut connection = wamn_postgres::connect(&platform.system_transaction_url).await?;
    let command = platform_event::provisioning_command(
        &mut connection,
        EventType::EnvRefresh,
        Some(env.clone()),
        Some(command_id),
    )
    .await?;
    let job = (namespace, job_name);
    drop(connection);

    let record_failure = Cell::new(false);
    super::worker::run_environment_task(
        platform,
        org,
        env,
        deadline,
        matches!(mode, Mode::Compute { .. }),
        async |platform, lock, _| {
            let terminal = {
                let mut client = lock.client().await;
                let mut transaction = provisioning_transaction(&mut client).await?;
                // PostgreSQL can commit the start before the worker receives confirmation.
                record_failure.set(true);
                let inserted = platform_event::record_in(
                    &mut transaction,
                    org,
                    &command,
                    Outcome::Started,
                    Some(job),
                )
                .await?;
                let terminal = if inserted {
                    None
                } else {
                    sqlx::query_scalar::<_, String>(
                        "SELECT outcome FROM provisioning.platform_event
                         WHERE command_id=$1 AND outcome <> 'started'",
                    )
                    .bind(command.id)
                    .fetch_optional(&mut *transaction)
                    .await
                    .context("read the recorded refresh result")?
                };
                record_failure.set(terminal.is_none());
                transaction
                    .commit()
                    .await
                    .context("commit the refresh start")?;
                terminal
            };
            match terminal.as_deref() {
                Some("succeeded") => return Ok(json!({"refreshed":true})),
                Some("failed") => anyhow::bail!(FAILURE_SUMMARY),
                Some(outcome) => anyhow::bail!("unexpected refresh result: {outcome}"),
                None => {}
            }
            let stop = mode.stops(env_sql_effects::env_active(lock, org, env).await?);
            let applied = if stop {
                stop_compute(platform, lock, org, env).await?;
                None
            } else {
                super::restore::check_clusters(lock, org, env, &[], async |cluster| {
                    platform.cluster.database_cluster_exists(cluster).await
                })
                .await?;
                super::runtime::resolve_platform(platform).await?;
                let digests = match mode {
                    Mode::Refresh { inputs_digest } => Some((
                        platform
                            .selected_chart
                            .as_ref()
                            .and_then(super::SelectedChart::digest)
                            .context("environment refresh requires a chart selected by digest")?,
                        inputs_digest,
                    )),
                    Mode::Compute { .. } => None,
                };
                let settings = platform.cluster.postgres_settings().await?;
                configure_broker(platform, lock, org, env).await?;
                let capacity = env_sql_effects::host_capacity(lock, org, env).await?;
                let projects =
                    active_projects(lock, org, env, &settings, HostSizing::deployed(capacity))
                        .await?;
                let stopped = apply(platform, lock, org, env, None, projects).await?;
                Some((capacity, digests, stopped))
            };

            let mut connection = wamn_postgres::connect(&platform.system_transaction_url).await?;
            let mut transaction = provisioning_transaction(&mut connection).await?;
            if let Some((capacity, digests, stopped)) = applied {
                configuration::finish_project_applies(
                    &mut transaction,
                    org,
                    env,
                    capacity,
                    &stopped,
                )
                .await?;
                if digests.is_some() {
                    record_applied_bundle(&mut transaction, org, env, digests).await?;
                }
            }
            platform_event::record_in(
                &mut transaction,
                org,
                &command,
                Outcome::Succeeded,
                Some(job),
            )
            .await?;
            transaction
                .commit()
                .await
                .context("commit the environment refresh")?;
            Ok(json!({"refreshed":true}))
        },
        async |transaction_url, result| {
            if !record_failure.get() {
                return result;
            }
            let Err(error) = result else {
                return result;
            };
            let recorded = async {
                let mut connection = wamn_postgres::connect(transaction_url).await?;
                let mut transaction = provisioning_transaction(&mut connection).await?;
                platform_event::record_in(
                    &mut transaction,
                    org,
                    &command,
                    Outcome::Started,
                    Some(job),
                )
                .await?;
                platform_event::record_in(
                    &mut transaction,
                    org,
                    &command,
                    Outcome::Failed(FAILURE_SUMMARY),
                    Some(job),
                )
                .await?;
                transaction
                    .commit()
                    .await
                    .context("commit the refresh failure")
            }
            .await;
            match recorded {
                Ok(()) => Err(error),
                Err(journal) => {
                    Err(error.context(format!("record the failed refresh: {journal:#}")))
                }
            }
        },
    )
    .await
}

async fn stop_compute(
    platform: &mut Platform,
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
) -> anyhow::Result<()> {
    let saved = configuration::active_applied(&mut *lock.client().await, org, env).await?;
    if saved.is_empty() {
        return Ok(());
    }
    super::runtime::resolve_platform(platform).await?;
    let capacity = env_sql_effects::host_capacity(lock, org, env).await?;
    let (projects, drain) = resources::read_host_projects(lock, org, env, &[], None).await?;
    let values =
        resources::render_host_values(platform, org, env, &projects, drain, capacity, true).await?;
    super::release::upgrade_host(platform, org, env, &values).await?;
    resources::wait_for_hosts(platform, &name::env_host_name(org, env), |_| true).await?;

    for project in saved {
        let triple = Triple::new(org.clone(), env.clone(), project.project);
        pause_reader(
            platform,
            lock,
            &triple,
            &project.instance_suffix,
            project.applied,
            capacity,
        )
        .await?;
    }
    Ok(())
}

async fn pause_reader(
    platform: &Platform,
    lock: &LifecycleLock,
    triple: &Triple,
    instance: &InstanceSuffix,
    mut applied: AppliedProjectSettings,
    capacity: HostCapacity,
) -> anyhow::Result<()> {
    let connection = connection_for(triple, instance, &platform.cluster.namespace);
    let target = &platform.cluster;
    if !target
        .database_cluster_exists(&name::project_cluster(&connection.database))
        .await?
    {
        let reader = target
            .require_ownership(triple, &connection.database)
            .await?;
        return target.stop_reader(triple, reader).await;
    }
    super::operation::publication_selection(
        platform,
        &connection,
        &name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance),
        &mut applied.schemas,
        &mut applied.tables,
        false,
    )
    .await?;
    let apps = env_sql_effects::active_apps(lock, triple).await?;
    let mut values = chart_values::project_values(
        platform,
        triple,
        instance,
        &connection,
        &applied,
        capacity,
        apps.iter(),
    )?;
    values["cdcReader"]["pause"] = true.into();
    let release = ProjectRelease::new(platform, triple, &connection, capacity)?;
    super::release::reconcile_publication(platform, triple, instance, &connection, &applied)
        .await?;
    release.pause_reader(&values).await
}

pub(super) async fn configure_broker(
    platform: &Platform,
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
) -> anyhow::Result<()> {
    let count = env_sql_effects::project_count(lock, org, env, true).await?;
    broker::configure(platform, org, env, count).await
}

pub(super) struct Projects<'a> {
    pub apply: Vec<Project<'a>>,
    pub stop: Vec<StoredProject>,
    pub sizing: HostSizing,
}

pub(super) struct Project<'a> {
    pub triple: Triple,
    pub instance: InstanceSuffix,
    pub apply: ProjectApply<'a>,
    pub source: Source<'a>,
}

pub(super) enum Source<'a> {
    Selected(&'a EnvDocument, Option<&'a AppName>),
    Saved(BTreeMap<AppName, Option<Client>>),
}

pub(super) async fn active_projects<'a>(
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    settings: &'a PostgresSettings,
    sizing: HostSizing,
) -> anyhow::Result<Projects<'a>> {
    let saved = configuration::active_applied(&mut *lock.client().await, org, env).await?;
    lifecycle::check_project_memory(&[], saved.iter().filter(|p| p.active), sizing.requested)?;
    read_projects(lock, org, env, settings, sizing, std::iter::empty(), saved).await
}

pub(super) async fn read_projects<'a>(
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    settings: &'a PostgresSettings,
    sizing: HostSizing,
    selected: impl ExactSizeIterator<Item = (&'a EnvDocument, InstanceSuffix, Option<&'a AppName>)>,
    unselected: Vec<StoredProject>,
) -> anyhow::Result<Projects<'a>> {
    let mut projects = Vec::with_capacity(selected.len() + unselected.len());
    for (document, instance, app) in selected {
        let triple = document.triple();
        let apply =
            lifecycle::read_project(lock, document, &triple, &instance, settings, sizing).await?;
        projects.push(Project {
            triple,
            instance,
            apply,
            source: Source::Selected(document, app),
        });
    }
    let mut stop = Vec::new();
    for saved in unselected {
        if !saved.active {
            stop.push(saved);
            continue;
        }
        let StoredProject {
            project,
            instance_suffix: instance,
            applied,
            ..
        } = saved;
        let triple = Triple::new(org.clone(), env.clone(), project);
        let apps = env_sql_effects::active_apps(lock, &triple).await?;
        projects.push(Project {
            triple,
            instance,
            apply: ProjectApply {
                event_retention: applied.event_retention,
                pending_capacity: applied.pending_capacity,
                archive: applied.archive,
                recovered_from: applied.recovered_from,
                database: applied.database,
                postgres: settings,
                schemas: applied.schemas,
                tables: applied.tables,
                sizing,
            },
            source: Source::Saved(apps),
        });
    }
    Ok(Projects {
        apply: projects,
        stop,
        sizing,
    })
}

pub(super) async fn apply(
    platform: &Platform,
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    drain_bound_seconds: Option<i32>,
    projects: Projects<'_>,
) -> anyhow::Result<Vec<ProjectId>> {
    let capacity = projects.sizing.requested;
    for Project {
        triple,
        instance,
        apply,
        source,
    } in projects.apply
    {
        let connection = connection_for(&triple, &instance, &platform.cluster.namespace);
        let release = ProjectRelease::new(platform, &triple, &connection, capacity)?;
        match source {
            Source::Selected(document, app) => {
                prepare_project(
                    &release,
                    lock,
                    &instance,
                    apply,
                    document.app_clients(),
                    Some((document, app)),
                )
                .await
                .with_context(|| {
                    format!(
                        "Configure project {} failed. Run env apply again to continue.",
                        triple.project
                    )
                })?;
            }
            Source::Saved(apps) => {
                prepare_project(&release, lock, &instance, apply, apps.iter(), None)
                    .await
                    .with_context(|| format!("refresh project {triple}"))?;
            }
        }
    }
    // A later activation cannot restore host access while this Job pauses the reader.
    let excluded: Vec<_> = projects.stop.iter().map(|p| p.project.as_str()).collect();
    let (hosted, drain_bound_seconds) =
        resources::read_host_projects(lock, org, env, &excluded, drain_bound_seconds).await?;
    let values = resources::render_host_values(
        platform,
        org,
        env,
        &hosted,
        drain_bound_seconds,
        capacity,
        false,
    )
    .await?;
    super::release::upgrade_host(platform, org, env, &values).await?;
    let mut stopped = Vec::with_capacity(projects.stop.len());
    for mut saved in projects.stop {
        let triple = Triple::new(org.clone(), env.clone(), saved.project);
        resources::wait_for_unmount(platform, lock, &triple).await?;
        save_pending_capacity(lock, &triple, &mut saved.applied, projects.sizing).await?;
        pause_reader(
            platform,
            lock,
            &triple,
            &saved.instance_suffix,
            saved.applied,
            capacity,
        )
        .await?;
        stopped.push(triple.project);
    }
    Ok(stopped)
}

// A later activation must wait for the limits even if this upgrade is interrupted.
pub(super) async fn save_pending_capacity(
    lock: &LifecycleLock,
    triple: &Triple,
    applied: &mut AppliedProjectSettings,
    sizing: HostSizing,
) -> anyhow::Result<()> {
    if sizing.changed() {
        applied.pending_capacity = Some(sizing.requested);
        env_sql_effects::save_project_applied(lock, triple, applied).await?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct HostSizing {
    pub requested: HostCapacity,
    pub deployed: HostCapacity,
}

impl HostSizing {
    pub(super) fn deployed(capacity: HostCapacity) -> Self {
        Self {
            requested: capacity,
            deployed: capacity,
        }
    }

    pub(super) fn changed(self) -> bool {
        self.requested != self.deployed
    }

    /// More host pods or a larger guest pool raise the project connection limits.
    fn raises_limits(self) -> bool {
        self.requested.host_pods > self.deployed.host_pods
            || self.requested.guest_pool_size > self.deployed.guest_pool_size
    }
}

pub(super) struct ProjectApply<'a> {
    pub event_retention: super::document::EventRetention,
    pub pending_capacity: Option<HostCapacity>,
    pub database: Database,
    pub archive: String,
    pub recovered_from: Option<configuration::Recovery>,
    pub postgres: &'a PostgresSettings,
    pub schemas: Vec<wamn_package::canonical_name::CanonicalName>,
    pub tables: Option<Vec<wamn_package::package_schema::PublicationTable>>,
    pub sizing: HostSizing,
}

impl ProjectApply<'_> {
    pub(super) fn with_reader_key(self, nats_public_key: String) -> AppliedProjectSettings {
        AppliedProjectSettings {
            event_retention: self.event_retention,
            pending_capacity: Some(self.sizing.requested),
            archive: self.archive,
            recovered_from: self.recovered_from,
            restoring: None,
            database: self.database,
            postgres: self.postgres.clone(),
            nats_public_key,
            schemas: self.schemas,
            tables: self.tables,
        }
    }
}

async fn prepare_project<'a>(
    release: &ProjectRelease<'_>,
    lock: &LifecycleLock,
    instance: &InstanceSuffix,
    mut project: ProjectApply<'_>,
    apps: impl Iterator<Item = (&'a AppName, &'a Option<Client>)>,
    configure: Option<(&EnvDocument, Option<&AppName>)>,
) -> anyhow::Result<()> {
    let platform = release.platform;
    let triple = release.triple;
    let connection = release.connection;
    let registered = env_sql_effects::capture_registration(lock, triple)
        .await?
        .is_some();
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
    // An interrupted data delete can leave the Cluster and its database
    // after Helm removes the Database object and capture registration is gone.
    if registered
        || (!project.schemas.is_empty()
            && platform
                .cluster
                .database_cluster_exists(&name::project_cluster(&connection.database))
                .await?)
    {
        super::operation::publication_selection(
            platform,
            connection,
            &publication,
            &mut project.schemas,
            &mut project.tables,
            registered,
        )
        .await?;
    } else {
        project.schemas.clear();
        project.tables = Some(Vec::new());
    }

    let sizing = project.sizing;
    // A failed decrease can leave limits below the last successful host capacity.
    let wait_for_limits = sizing.raises_limits() || project.pending_capacity.is_some();
    let selected = configure.map(|(_, app)| app);
    release.recover(selected).await?;
    release.require_current_runs_finished(selected).await?;
    let applied = project.with_reader_key(broker::configure_project(platform, triple).await?);
    apply_project(
        release,
        lock,
        instance,
        applied,
        apps,
        ProjectMode::Normal {
            configure,
            capacity: sizing.requested,
            wait_for_limits,
            registered,
        },
    )
    .await
}

pub(super) enum ProjectMode<'a> {
    Normal {
        configure: Option<(&'a EnvDocument, Option<&'a AppName>)>,
        capacity: HostCapacity,
        wait_for_limits: bool,
        registered: bool,
    },
    Restore {
        capacity: HostCapacity,
        deadline: tokio::time::Instant,
    },
}

pub(super) async fn apply_project<'a>(
    release: &ProjectRelease<'_>,
    lock: &LifecycleLock,
    instance: &InstanceSuffix,
    applied: AppliedProjectSettings,
    apps: impl Iterator<Item = (&'a AppName, &'a Option<Client>)>,
    mode: ProjectMode<'_>,
) -> anyhow::Result<()> {
    let platform = release.platform;
    let triple = release.triple;
    let connection = release.connection;
    let owner = connection.to_json()?;
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
    let (capacity, registered, wait_for_limits, configure, restore) = match mode {
        ProjectMode::Normal {
            capacity,
            registered,
            wait_for_limits,
            configure,
        } => (capacity, registered, wait_for_limits, configure, None),
        ProjectMode::Restore { capacity, deadline } => (capacity, true, true, None, Some(deadline)),
    };
    let paused = restore.is_some() || env_sql_effects::capture_gap_open(lock, triple).await?;
    let mut values = chart_values::project_values(
        platform, triple, instance, connection, &applied, capacity, apps,
    )?;
    values["cdcReader"]["pause"] = paused.into();
    let deadline = if let Some(deadline) = restore {
        release.submit(&values).await?;
        platform
            .cluster
            .wait_for_recovery(&name::project_cluster(&connection.database), deadline)
            .await?;
        deadline
    } else {
        release.require_current_runs_finished(None).await?;
        super::release::reconcile_publication(platform, triple, instance, connection, &applied)
            .await?;
        let previous = release.before_submit(lock, &applied, capacity).await?;
        env_sql_effects::save_project_applied(lock, triple, &applied).await?;
        release.submit(&values).await?;
        release.wait_cluster(lock, previous).await?
    };
    let capture = capture_configuration(connection.clone())?;
    super::release::wait_database(platform, connection, &capture, deadline).await?;
    // A restart can close the probe connection while waiting for the new limits.
    if wait_for_limits {
        release
            .wait_for_limits(&owner, deadline)
            .await
            .with_context(|| format!("wait for PostgreSQL connection limits in {triple}"))?;
    }

    LifecycleLock::hold(
        database::DatabaseConnection::Wait {
            input: &owner,
            database: &connection.database,
        },
        triple,
        async |project_lock| {
            database::configure_database(&mut *project_lock.client().await, connection).await?;
            if restore.is_some() {
                return super::restore::initialize(
                    platform,
                    lock,
                    triple,
                    instance,
                    connection,
                    &owner,
                    applied.event_retention,
                )
                .await;
            }
            env_sql_effects::fill(
                &platform.system_transaction_url,
                &owner,
                triple,
                &platform.identity_issuer,
            )
            .await?;
            let tables = applied.tables.as_deref().unwrap_or_default();
            if registered {
                release
                    .apply_empty_publication(&publication, &applied)
                    .await?;
                env_sql_effects::wait_publication(&owner, &publication, tables).await?;
            } else {
                platform.prepare_database(&capture).await?;
                crate::capture_sql::apply_cdc_sql(
                    &owner,
                    &capture.to_json()?,
                    &applied.schemas,
                    &publication,
                    &connection.database,
                    tables,
                )
                .await?;
            }
            resources::ensure_stream(platform, triple, applied.event_retention).await?;
            if !paused {
                platform.cluster.wait_reader_ready(triple).await?;
            }
            if let Some((document, _)) = configure {
                lifecycle::save_project_configuration(
                    platform,
                    lock,
                    triple,
                    project_lock,
                    document,
                )
                .await?;
            } else if !registered {
                env_sql_effects::save_deployment(lock, triple, None).await?;
            }
            Ok(())
        },
    )
    .await
}

#[test]
fn compute_and_refresh_follow_current_activity_unless_forced_to_stop() {
    for mode in [
        Mode::Refresh {
            inputs_digest: [0; 32].into(),
        },
        Mode::Compute { stop: false },
    ] {
        assert!(mode.stops(false));
        assert!(!mode.stops(true));
    }
    assert!(Mode::Compute { stop: true }.stops(true));
}
