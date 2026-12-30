//! Configure selected active projects and pause inactive projects after the host upgrade.
use super::{
    Platform,
    document::{Backup, EnvDocument, EnvFile},
    refresh::{self, HostSizing, ProjectApply},
};
use crate::registry::{
    configuration::{self, StoredProject},
    lifecycle_lock::LifecycleLock,
};
use crate::{env_sql_effects, platform_env::HostCapacity};
use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use wamn_kubernetes::deployment_components::PostgresSettings;
use wamn_postgres::database::ConnectionConfig;
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_registry::{
    AppName, EnvName, OrgId, ProjectId, Triple, instance_suffix::InstanceSuffix, name,
};

pub(super) async fn configure(
    platform: &mut Platform,
    lock: &LifecycleLock,
    document: EnvFile,
    app: Option<&AppName>,
) -> anyhow::Result<()> {
    super::runtime::resolve_platform(platform).await?;
    let readiness_budget_seconds = document.readiness_budget_seconds;
    let drain_bound_seconds = document.drain_bound_seconds;
    let revocation_seconds = document.revocation_seconds;
    let requested = document.host_capacity();
    let prod = document.prod;
    let disposable = document.disposable;
    let settings = platform.cluster.postgres_settings().await?;
    let mut projects: Vec<_> = match app {
        Some(app) => vec![document.into_app(app)?],
        None => document.into_projects().collect(),
    };
    for project in &mut projects {
        let database = project
            .database
            .as_mut()
            .context("project database sizing is absent")?;
        resolve_backup(&mut database.backup, prod, &settings)?;
    }
    let first = projects
        .first()
        .context("environment has no selected projects")?;
    let (org, env) = (&first.settings.org, &first.settings.env);
    let selected: Vec<_> = projects
        .iter()
        .map(|p| p.settings.project.as_str())
        .collect();
    super::restore::check_clusters(lock, org, env, &selected, async |cluster| {
        platform.cluster.database_cluster_exists(cluster).await
    })
    .await?;
    let affected =
        reserve_projects(lock, &projects, &settings, requested, app, prod, disposable).await?;
    refresh::configure_broker(platform, lock, org, env).await?;
    let stopped = refresh::apply(
        platform,
        lock,
        org,
        env,
        Some(drain_bound_seconds),
        affected,
    )
    .await?;

    let mut connection = wamn_postgres::connect(&platform.system_transaction_url).await?;
    let mut transaction = provisioning_transaction(&mut connection).await?;
    if app.is_none() {
        let names: Vec<_> = first
            .settings
            .integrations
            .keys()
            .map(String::as_str)
            .collect();
        configuration::retain_integrations(&mut transaction, org, env, &names)
            .await
            .context("remove connection pins after project configuration")?;
    }
    configuration::finish_project_applies(&mut transaction, org, env, requested, &stopped).await?;
    configuration::write_env(
        &mut transaction,
        org,
        env,
        readiness_budget_seconds,
        drain_bound_seconds,
        revocation_seconds,
        requested,
    )
    .await
    .context("save the applied environment settings")?;
    transaction
        .commit()
        .await
        .context("commit the environment configuration")
}

fn resolve_backup(
    backup: &mut Option<Backup>,
    prod: bool,
    settings: &PostgresSettings,
) -> anyhow::Result<()> {
    let effective =
        backup.get_or_insert_with(|| Backup::for_environment(prod, settings.backup.is_some()));
    if effective.enabled {
        crate::platform_env::backup_fields(settings)?;
    }
    Ok(())
}

pub(super) async fn reserve_projects<'a>(
    lock: &LifecycleLock,
    projects: &'a [EnvDocument],
    settings: &'a PostgresSettings,
    requested: HostCapacity,
    app: Option<&'a AppName>,
    prod: bool,
    disposable: bool,
) -> anyhow::Result<refresh::Projects<'a>> {
    let first = projects
        .first()
        .context("environment has no selected projects")?;
    let (org, env) = (&first.settings.org, &first.settings.env);
    let sizing = HostSizing {
        requested,
        deployed: env_sql_effects::host_capacity(lock, org, env).await?,
    };
    let unselected = validate_project_sizing(lock, org, env, projects, sizing).await?;
    let reserved = env_sql_effects::reserve(lock, projects, prod, disposable).await?;
    let selected = projects
        .iter()
        .zip(reserved)
        .map(|(document, instance)| (document, instance, app));
    refresh::read_projects(lock, org, env, settings, sizing, selected, unselected).await
}

pub(super) async fn validate_project_sizing(
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    selected: &[EnvDocument],
    sizing: HostSizing,
) -> anyhow::Result<Vec<StoredProject>> {
    let selected_project =
        |project: &ProjectId| selected.iter().any(|doc| &doc.settings.project == project);
    let mut applied = configuration::active_applied(&mut *lock.client().await, org, env).await?;
    for saved in applied.iter().filter(|p| selected_project(&p.project)) {
        crate::env_registry::check_project_activity(&saved.project, saved.active)?;
    }
    applied.retain(|saved| !selected_project(&saved.project));
    let needs_sizing = |saved: &StoredProject| {
        sizing.changed() || saved.applied.pending_capacity.is_some()
    };
    check_project_memory(
        selected,
        applied.iter().filter(|saved| needs_sizing(saved)),
        sizing.requested,
    )?;
    applied.retain(|saved| !saved.active || needs_sizing(saved));
    if !sizing.changed() {
        return Ok(applied);
    }
    let (hosted, _) = env_sql_effects::host_projects(lock, org, env, &[], None).await?;
    for project in hosted.iter().filter(|project| !selected_project(project)) {
        ensure!(
            applied.iter().any(|saved| &saved.project == project),
            "project {org}/{env}/{project} has no saved database sizing. Include the project and its database sizing in env apply."
        );
    }
    Ok(applied)
}

pub(super) fn check_project_memory<'a>(
    selected: &[EnvDocument],
    saved: impl IntoIterator<Item = &'a StoredProject>,
    capacity: HostCapacity,
) -> anyhow::Result<()> {
    for document in selected {
        let database = document
            .database
            .as_ref()
            .context("project database sizing is absent")?;
        crate::platform_env::require_guest_capacity(
            &document.settings.project,
            &database.memory,
            capacity,
        )?;
    }
    for saved in saved {
        crate::platform_env::require_guest_capacity(
            &saved.project,
            &saved.applied.database.memory,
            capacity,
        )?;
    }
    Ok(())
}

pub(super) async fn read_project<'a>(
    lock: &LifecycleLock,
    document: &'a EnvDocument,
    triple: &Triple,
    instance: &InstanceSuffix,
    settings: &'a PostgresSettings,
    sizing: HostSizing,
) -> anyhow::Result<ProjectApply<'a>> {
    let (schemas, tables, pending_capacity, archive, recovered_from) =
        env_sql_effects::read_project_applied(lock, triple)
            .await?
            .filter(|(recorded, _)| recorded == instance)
            .map_or_else(
                || {
                    let database = name::project_env_database_name(
                        &triple.org,
                        &triple.project,
                        &triple.env,
                        instance,
                    );
                    (
                        Vec::new(),
                        Some(Vec::new()),
                        None,
                        name::project_cluster(&database),
                        None,
                    )
                },
                |(_, applied)| {
                    (
                        applied.schemas,
                        applied.tables,
                        applied.pending_capacity,
                        applied.archive,
                        applied.recovered_from,
                    )
                },
            );
    Ok(ProjectApply {
        archive,
        recovered_from,
        event_retention: document.event_retention,
        pending_capacity,
        database: document
            .database
            .clone()
            .context("project database sizing is absent")?,
        postgres: settings,
        schemas,
        tables,
        sizing,
    })
}

pub(super) async fn save_project_configuration(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    project: &LifecycleLock,
    document: &EnvDocument,
) -> anyhow::Result<()> {
    // Stop before save deactivates the apps, so apply can retry a failed stop.
    let removed: Vec<_> = super::analyse::app_releases(platform, system, triple)
        .await?
        .into_iter()
        .filter(|(app, _)| !document.apps.contains_key(app))
        .collect();
    // Refuse before any uninstall, so no removed application stops alone.
    let mut unfinished = Vec::new();
    for (app, _) in &removed {
        unfinished.extend(env_sql_effects::unfinished_runs(project, &triple.env, Some(app)).await?);
    }
    ensure!(
        unfinished.is_empty(),
        "{}",
        super::drain::describe(&unfinished)
    );
    for (removed, release) in removed {
        println!("stopping {removed} (release {release})");
        super::drain::stop(platform, project, &triple.env, &removed, &release).await?;
    }
    env_sql_effects::save_deployment(system, triple, Some(&document.configuration())).await
}

/// Build CDC reader chart values from resolved connection and image settings.
pub fn reader_values(
    triple: &Triple,
    capture: &ConnectionConfig,
    image: &str,
    nats_url: &str,
    registry_token_metadata: bool,
) -> Value {
    let (org, project, env) = (&triple.org, &triple.project, &triple.env);
    let capture_name = wamn_registry::name::cdc_reader_name(org, project, env);
    let (nats_secret, nats_credential_key) = super::broker::cdc_secret_entry(triple);
    json!({
        "name":capture_name,
        "key": name::project_env_key(org, project, env),
        "coordinate": triple.to_string(),
        "image": image,
        "registrySecret": (!registry_token_metadata).then_some(name::REGISTRY_PULL),
        "natsSecret": nats_secret,
        "natsCredentialKey": nats_credential_key,
        "database": capture,
        "natsUrl": nats_url,
    })
}

#[cfg(test)]
mod tests {
    use super::{Backup, PostgresSettings, resolve_backup};
    use wamn_kubernetes::deployment_components::{BackupStorage, PostgresBackupSettings};

    #[test]
    fn project_backup_resolution() -> anyhow::Result<()> {
        for (prod, destination, default_enabled) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            let settings = PostgresSettings {
                image: "example.invalid/postgres:test".into(),
                backup: destination.then(|| PostgresBackupSettings {
                    bucket: "example".into(),
                    storage: BackupStorage::Gcs {},
                }),
            };
            let mut omitted = None;
            resolve_backup(&mut omitted, prod, &settings)?;
            assert_eq!(
                omitted,
                Some(Backup {
                    enabled: default_enabled,
                    ..Backup::default()
                })
            );

            for enabled in [false, true] {
                let mut explicit = Some(Backup {
                    enabled,
                    cadence: "0 0 3 * * *".into(),
                    retention: "2w".into(),
                });
                let result = resolve_backup(&mut explicit, prod, &settings);
                if enabled && !destination {
                    assert!(result.is_err());
                } else {
                    result?;
                    let saved = explicit.unwrap();
                    assert_eq!(saved.enabled, enabled);
                    assert_eq!(saved.cadence, "0 0 3 * * *");
                    assert_eq!(saved.retention, "2w");
                }
            }
        }
        Ok(())
    }
}
