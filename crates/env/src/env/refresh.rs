//! Apply the pinned platform bundle to an environment's existing projects and host.

use anyhow::Context as _;
use serde_json::{Map, Value, json};
use std::{cell::Cell, collections::BTreeSet};
use wamn_kubernetes::{
    deployment_components::PostgresSettings,
    helm::{self, Wait},
};
use wamn_platform_install::{
    env_install::record_applied_bundle,
    platform_event::{self, EventType, Outcome},
};
use wamn_postgres::{
    database::{capture_configuration, connection_for},
    provisioning_transaction::provisioning_transaction,
};
use wamn_registry::{AppName, EnvName, OrgId, Triple, instance_suffix::InstanceSuffix, name};

use super::{
    Platform, broker, chart_values, database,
    document::{Database, EnvDocument},
    ensure as resources,
};
use crate::{
    env_sql_effects,
    registry::{
        configuration::{self, AppliedProjectSettings},
        lifecycle_lock::LifecycleLock,
    },
};

const FAILURE_SUMMARY: &str = "The environment refresh Job failed.";

pub(super) async fn run(
    platform: &mut Platform,
    org: &OrgId,
    env: &EnvName,
    command_id: uuid::Uuid,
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
        async |platform, lock| {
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
            super::runtime::resolve_platform(platform).await?;
            let digest = platform
                .selected_chart
                .as_ref()
                .and_then(|chart| chart.digest())
                .context("environment refresh requires a chart selected by digest")?;
            let settings = platform.cluster.postgres_settings().await?;
            configure_broker(platform, lock, org, env).await?;
            apply(platform, lock, org, env, &settings, None).await?;

            let mut connection = wamn_postgres::connect(&platform.system_transaction_url).await?;
            let mut transaction = provisioning_transaction(&mut connection).await?;
            record_applied_bundle(&mut transaction, org, env, Some(digest)).await?;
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
                Err(journal) => Err(error.context(format!("record the failed refresh: {journal:#}"))),
            }
        },
    )
    .await
}

pub(super) async fn configure_broker(
    platform: &Platform,
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
) -> anyhow::Result<()> {
    let count = env_sql_effects::project_count(lock, org, env).await?;
    broker::configure(platform, org, env, count).await
}

pub(super) async fn apply(
    platform: &Platform,
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    settings: &PostgresSettings,
    drain_bound_seconds: Option<i32>,
) -> anyhow::Result<()> {
    for project in read_projects(lock, org, env, settings).await? {
        apply_project(
            platform,
            lock,
            &project.triple,
            &project.instance,
            project.apply,
            project.apps.iter(),
            None,
        )
        .await
        .with_context(|| format!("refresh project {}", project.triple))?;
    }
    let (projects, drain_bound_seconds) =
        read_host_projects(lock, org, env, drain_bound_seconds).await?;
    let values =
        resources::render_host_values(platform, org, env, &projects, drain_bound_seconds).await?;
    super::release::upgrade_host(platform, org, env, &values).await
}

pub(super) async fn read_host_projects(
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    drain_bound_seconds: Option<i32>,
) -> anyhow::Result<(Map<String, Value>, i32)> {
    resources::read_host_projects(lock, org, env, None, drain_bound_seconds).await
}

pub(super) struct RefreshProject<'a> {
    pub triple: Triple,
    pub instance: InstanceSuffix,
    pub apply: ProjectApply<'a>,
    pub apps: BTreeSet<AppName>,
}

pub(super) async fn read_projects<'a>(
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    settings: &'a PostgresSettings,
) -> anyhow::Result<Vec<RefreshProject<'a>>> {
    let active = configuration::active_applied(&mut *lock.client().await, org, env).await?;
    let mut projects = Vec::with_capacity(active.len());
    for (project, instance, applied) in active {
        let triple = Triple::new(org.clone(), env.clone(), project);
        let apps = env_sql_effects::app_names(lock, &triple).await?;
        projects.push(RefreshProject {
            triple,
            instance,
            apply: ProjectApply {
                database: applied.database,
                postgres: settings,
                schemas: applied.schemas,
                credentials_ready: false,
            },
            apps,
        });
    }
    Ok(projects)
}

pub(super) struct ProjectApply<'a> {
    pub database: Database,
    pub postgres: &'a PostgresSettings,
    pub schemas: Vec<wamn_package::canonical_name::CanonicalName>,
    pub credentials_ready: bool,
}

impl ProjectApply<'_> {
    pub(super) fn with_reader_key(self, nats_public_key: String) -> AppliedProjectSettings {
        AppliedProjectSettings {
            database: self.database,
            postgres: self.postgres.clone(),
            nats_public_key,
            schemas: self.schemas,
        }
    }
}

pub(super) async fn apply_project<'a>(
    platform: &Platform,
    lock: &LifecycleLock,
    triple: &Triple,
    instance: &InstanceSuffix,
    project: ProjectApply<'_>,
    apps: impl Iterator<Item = &'a AppName>,
    configure: Option<&EnvDocument>,
) -> anyhow::Result<()> {
    let connection = &connection_for(triple, instance, &platform.cluster.namespace);
    let owner = connection.to_json()?;

    let credentials_ready = project.credentials_ready;
    let applied = project.with_reader_key(broker::configure_project(platform, triple).await?);
    let paused = env_sql_effects::capture_gap_open(lock, triple).await?;
    let mut values =
        chart_values::project_values(platform, triple, instance, connection, Some(&applied), apps)?;
    values["cdcReader"]["pause"] = paused.into();
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let namespace = helm::org_release_namespace(&platform.cluster.namespace);
    helm::recover_pending(&platform.cluster, &namespace, &release, Wait::None).await?;
    env_sql_effects::save_project_applied(lock, triple, &applied).await?;
    super::release::submit_project(platform, &namespace, &release, &values).await?;
    let capture = capture_configuration(connection.clone())?;
    super::release::wait_database(&platform.cluster, connection, &capture).await?;
    if !credentials_ready {
        platform.prepare_database(connection).await?;
    }

    LifecycleLock::hold(
        database::DatabaseConnection::Wait {
            input: &owner,
            database: &connection.database,
        },
        triple,
        async |project_lock| {
            database::configure_database(&mut *project_lock.client().await, connection).await?;
            env_sql_effects::fill(
                &platform.system_transaction_url,
                &owner,
                triple,
                &platform.identity_issuer,
            )
            .await?;
            if !applied.schemas.is_empty() {
                let publication =
                    name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
                platform.prepare_database(&capture).await?;
                env_sql_effects::prepare_cdc(
                    &owner,
                    &capture.to_json()?,
                    &connection.database,
                    &publication,
                    &applied.schemas,
                )
                .await?;
            }
            resources::ensure_stream(platform, triple).await?;
            if !applied.schemas.is_empty() && !paused {
                platform.cluster.wait_reader_ready(triple).await?;
            }
            if let Some(document) = configure {
                super::lifecycle::save_project_configuration(
                    platform,
                    lock,
                    triple,
                    project_lock,
                    document,
                )
                .await?;
            }
            Ok(())
        },
    )
    .await
}
