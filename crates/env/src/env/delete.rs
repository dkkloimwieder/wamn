//! `env deactivate-project <coordinate> [--data]`
//! (docs/architecture/overview.md#environment-lifecycle).
//!
//! Each step accepts absent resources so interrupted deactivation can resume.
//! Under the lifecycle lock, test ownership and existing unfinished runs before
//! uninstalling application releases. Drain their hosts and test runs again.
//! Delete and drain the CDC reader before removing credentials or replication.
//! Retire the host when empty and remove the project stream before revoking the project users.
//! Then remove the replication slot, Publication CR, and Database CR.
//! With `--data`, remove the instance roles.
//! In a retained database, disable connection principals and delete their encrypted values.
//! The final transaction marks the deployment inactive and removes its
//! app bindings and memberships.
//! After commit, refresh the retained environment account and publish revocations.
//!
//! Helm preserves the Cluster, ObjectStore, and certificates unless deletion includes data.
//! With `--data`, remove kept generations after deactivation.
//! With `--data`, an unreachable database skips database-side cleanup.

use super::database::DatabaseConnection;
use crate::env_sql_effects;
use crate::registry::lifecycle_lock::LifecycleLock;

use std::collections::BTreeMap;

use anyhow::{Context as _, bail};
use tokio::time::{Instant, timeout_at};
use wamn_identity_protocol::nats::{UserPurpose, UserRefusal};
use wamn_kubernetes::helm::{self, Wait};

use wamn_postgres::database::ConnectionConfig;
use wamn_registry::name::{cdc_object_name, project_env_database_name};
use wamn_registry::{AppName, Triple, instance_suffix::InstanceSuffix, name};

use super::analyse::app_releases;
use super::{Platform, chart_values::project_values};

/// Deactivate the project in env. With `data`, the database and its roles are
/// dropped too, and an unfinished run or unreachable project database does
/// not stop deactivation. The caller confirms `data`. Returns one line per step.
///
/// # Errors
///
/// When the lock is held, pods are still live after the drain bound, a run is
/// unfinished and `data` is false, the replication slot is active, or a step fails.
pub(crate) async fn deactivate(
    platform: &mut Platform,
    triple: &Triple,
    data: bool,
) -> anyhow::Result<Vec<String>> {
    super::runtime::resolve_platform(platform).await?;
    LifecycleLock::hold(
        DatabaseConnection::Direct(&platform.system_database_url),
        triple,
        async |lock| Box::pin(deactivate_locked(platform, triple, data, lock)).await,
    )
    .await
}

/// The steps of [`deactivate`] under the lifecycle lock.
async fn deactivate_locked(
    platform: &Platform,
    triple: &Triple,
    data: bool,
    system: &LifecycleLock,
) -> anyhow::Result<Vec<String>> {
    let deadline = super::operation::operation_job_deadline(platform).await?;
    let (org, project, env) = (&triple.org, &triple.project, &triple.env);
    let release = name::project_env_resource_name(org, project, env);
    let mut lines = Vec::new();
    let active = env_sql_effects::deactivation_inputs(system, triple).await?;
    let release_present =
        (data || active.is_some()) && platform.cluster.project_release_exists(&release).await?;
    let Some((instance, drain_bound_seconds)) = active else {
        if data {
            lines.extend(
                remove_release(
                    platform,
                    system,
                    triple,
                    data,
                    release_present,
                    deadline,
                    None,
                )
                .await?,
            );
        } else {
            lines.push(format!("{triple} has no active deployment"));
        }
        let remaining = env_sql_effects::project_count(system, org, env).await?;
        super::broker::after_delete(platform, org, env, remaining).await?;
        return Ok(lines);
    };
    let reader_applied =
        if release_present && platform.cluster.has_reader_deployment(triple).await? {
            Some(env_sql_effects::require_project_applied(system, triple).await?)
        } else {
            None
        };
    let database = project_env_database_name(org, project, env, &instance);

    platform
        .cluster
        .require_ownership(triple, &database)
        .await?;
    let apps = app_releases(platform, system, triple).await?;
    let cr_present = platform.cluster.database_exists(&database).await?;
    let (project_connection, project_lock) = if data && (!cr_present || !release_present) {
        (None, None)
    } else {
        open_project_lock(
            platform, triple, &instance, &database, cr_present, data, &mut lines,
        )
        .await?
    };
    let deleting = async {
        lines.extend(
            drain_apps(
                platform,
                system,
                triple,
                &apps,
                project_lock.as_ref(),
                drain_bound_seconds,
                data,
            )
            .await?,
        );
        super::release::delete_reader(
            platform,
            system,
            triple,
            &instance,
            reader_applied
                .as_ref()
                .map(|applied| (release.as_str(), applied)),
        )
        .await?;
        remove_capture(
            platform,
            triple,
            &instance,
            project_connection,
            data,
            &mut lines,
        )
        .await?;
        if let Some(lock) = &project_lock
            && !data
        {
            env_sql_effects::revoke_project_connections(lock).await?;
        }
        Ok(())
    };
    if let Some(lock) = &project_lock {
        lock.protect(deleting).await?;
    } else {
        deleting.await?;
    }
    if let Some(lock) = project_lock {
        lock.release().await;
    }
    lines.extend(
        remove_release(
            platform,
            system,
            triple,
            data,
            release_present,
            deadline,
            Some(&database),
        )
        .await?,
    );
    let remaining = env_sql_effects::project_count(system, org, env)
        .await?
        .saturating_sub(1);
    if remaining == 0 {
        let host = name::env_host_name(org, env);
        platform.cluster.uninstall(&host).await?;
    }
    lines.extend(env_sql_effects::deactivate_registry_row(system, triple).await?);
    super::broker::after_delete(platform, org, env, remaining).await?;
    Ok(lines)
}

async fn open_project_lock(
    platform: &Platform,
    triple: &Triple,
    instance: &InstanceSuffix,
    database: &str,
    cr_present: bool,
    data: bool,
    lines: &mut Vec<String>,
) -> anyhow::Result<(Option<ConnectionConfig>, Option<LifecycleLock>)> {
    // A missing Database object can leave its database on the recorded Cluster.
    if (data || !cr_present)
        && !platform
            .cluster
            .database_cluster_exists(&name::project_cluster(database))
            .await?
    {
        if data {
            lines.push(format!(
                "--data: project database {database} unreachable (Cluster is absent). Deleted without the database-side steps."
            ));
        }
        return Ok((None, None));
    }
    let connection =
        wamn_postgres::database::connection_for(triple, instance, &platform.cluster.namespace);
    platform.prepare_database(&connection).await?;
    let url = connection.to_json()?;
    let lock = match LifecycleLock::open(
        DatabaseConnection::Delete { input: &url, data },
        &triple.org,
        &triple.env,
    )
    .await
    {
        Ok(lock) => Some(lock),
        Err(error) if !cr_present && env_sql_effects::database_missing(&error) => {
            return Ok((None, None));
        }
        Err(error) if data && env_sql_effects::database_unreachable(&error) => {
            lines.push(format!(
                "--data: project database {database} unreachable ({error:#}). Deleted without the database-side steps."
            ));
            None
        }
        Err(error) => return Err(error),
    };
    Ok((Some(connection), lock))
}

async fn drain_apps(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    apps: &BTreeMap<AppName, String>,
    project_lock: Option<&LifecycleLock>,
    drain_bound_seconds: i32,
    data: bool,
) -> anyhow::Result<Vec<String>> {
    let mut lines = Vec::new();
    if let Some(lock) = project_lock
        && !data
    {
        let unfinished = env_sql_effects::unfinished_runs(lock, &triple.env, None).await?;
        anyhow::ensure!(
            unfinished.is_empty(),
            "{}; wait for the runs to finish or delete with --data",
            super::drain::describe(&unfinished)
        );
    }
    for name in apps.values() {
        platform.cluster.uninstall(name).await?;
        lines.push(format!("uninstalled {name}"));
    }
    super::ensure::suspend_project(platform, system, triple, Some(drain_bound_seconds)).await?;

    // Runtime state can change during the drain, outside lifecycle exclusion.
    if let Some(lock) = project_lock {
        let unfinished = env_sql_effects::unfinished_runs(lock, &triple.env, None).await;
        match unfinished {
            Ok(unfinished) if !unfinished.is_empty() && !data => bail!(
                "{}; shared resources were retained",
                super::drain::describe(&unfinished)
            ),
            Ok(unfinished) if !unfinished.is_empty() => {
                lines.push(format!("--data: {}", super::drain::describe(&unfinished)));
            }
            Ok(_) => {}
            // The CR may still exist while its database is already gone.
            Err(error) if data => lines.push(format!("--data: runs not read: {error:#}")),
            Err(error) => return Err(error),
        }
    }

    Ok(lines)
}

async fn remove_capture(
    platform: &Platform,
    triple: &Triple,
    instance: &InstanceSuffix,
    project_connection: Option<ConnectionConfig>,
    data: bool,
    lines: &mut Vec<String>,
) -> anyhow::Result<()> {
    let (org, project, env) = (&triple.org, &triple.project, &triple.env);
    lines.push(format!(
        "deleted the CDC reader of {triple} (or it was gone)"
    ));

    match super::broker::job_user(platform, org, env, UserPurpose::StreamAdmin).await {
        Ok(broker) => {
            let stream = name::stream_name(org, project, env);
            if wamn_broker::deployment::remove(&platform.nats_url, &broker, &stream).await? {
                lines.push(format!("deleted stream {stream}"));
            }
        }
        Err(error) if error.downcast_ref::<UserRefusal>() == Some(&UserRefusal::AccountMissing) => {
        }
        Err(error) => return Err(error),
    }

    // Slot administration belongs to the capture login on the recorded cluster.
    if let Some(project_connection) = project_connection {
        let database = name::project_env_database_name(org, project, env, instance);
        let replication_name = cdc_object_name(org, project, env, instance);
        let drop_capture = async {
            if env_sql_effects::capture_exists(&project_connection, &replication_name, data).await?
            {
                let mut capture =
                    wamn_postgres::database::capture_configuration(project_connection)?;
                capture.database = "postgres".into();
                platform.prepare_database(&capture).await?;
                env_sql_effects::drop_capture(&capture, &replication_name, data).await?;
            }
            Ok(())
        };
        match drop_capture.await {
            Ok(()) => {}
            Err(error) if data && env_sql_effects::database_unreachable(&error) => lines.push(format!(
                "--data: project database {database} unreachable ({error:#}). Deleted without replication slot cleanup."
            )),
            Err(error) => return Err(error),
        }
    }

    Ok(())
}

async fn remove_release(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    data: bool,
    release_present: bool,
    deadline: Instant,
    active_database: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    let target = &platform.cluster;
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let namespace = helm::org_release_namespace(&target.namespace);
    let wait = if data {
        Wait::DeleteUntil(deadline)
    } else {
        Wait::None
    };
    let remove = async {
        let mut lines = Vec::new();
        if release_present {
            helm::uninstall(target, &namespace, &release, wait).await?;
            lines.push("uninstalled the project release".into());
        }
        if data {
            let mut pairs = target.kept_project_clusters(triple, &release).await?;
            if let Some(database) = active_database {
                let pair = (name::project_cluster(database), database.to_owned());
                if !pairs.contains(&pair) {
                    pairs.push(pair);
                }
            }
            let (configuration, applied) = if pairs.is_empty() {
                (None, None)
            } else {
                (
                    env_sql_effects::read_locked_configuration(system, triple).await?,
                    env_sql_effects::read_project_applied(system, triple).await?,
                )
            };
            for (cluster, database) in pairs {
                let (_, instance) = database
                    .rsplit_once(name::INSTANCE_SUFFIX_SEPARATOR)
                    .context("retained project database has no instance suffix")?;
                let instance = instance.parse()?;
                let mut connection =
                    wamn_postgres::database::connection_for(triple, &instance, &target.namespace);
                connection.host = format!("{cluster}-rw.{}.svc.cluster.local", target.namespace);
                let settings = applied
                    .as_ref()
                    .filter(|(suffix, _)| suffix == &instance)
                    .map(|(_, settings)| settings);
                let mut values = project_values(
                    platform,
                    triple,
                    &instance,
                    &connection,
                    settings,
                    configuration
                        .iter()
                        .flat_map(|configuration| configuration.apps.keys()),
                )?;
                values["deleteData"] = serde_json::json!({
                    "database": database, "cluster": cluster,
                });
                super::release::submit_project(
                    target,
                    &platform.chart,
                    &namespace,
                    &release,
                    &values,
                )
                .await?;
                helm::uninstall(target, &namespace, &release, wait).await?;
            }
            lines.push(format!("removed retained project resources for {triple}"));
        }
        Ok(lines)
    };
    if data {
        timeout_at(deadline, remove)
            .await
            .context("operation Job deadline reached removing project data")?
    } else {
        remove.await
    }
}
