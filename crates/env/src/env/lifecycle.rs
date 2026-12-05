//! Authenticated environment configuration through installer-owned resources.
use super::{
    Platform,
    document::{Database, EnvDocument, EnvFile},
    refresh::{self, ProjectApply},
};
use crate::env_sql_effects;
use crate::registry::{configuration, lifecycle_lock::LifecycleLock};
use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use wamn_kubernetes::deployment_components::PostgresSettings;
use wamn_platform_install::env_install::record_applied_bundle;
use wamn_postgres::database::{ConnectionConfig, connection_for};
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_registry::{AppName, Triple, instance_suffix::InstanceSuffix, name};

pub(super) async fn configure(
    platform: &mut Platform,
    lock: &LifecycleLock,
    document: EnvFile,
    app: Option<&AppName>,
) -> anyhow::Result<()> {
    {
        let mut connection = wamn_postgres::connect(&platform.system_transaction_url).await?;
        let mut transaction = provisioning_transaction(&mut connection).await?;
        record_applied_bundle(&mut transaction, &document.org, &document.env, None).await?;
        transaction
            .commit()
            .await
            .context("clear the applied bundle before environment configuration")?;
    }
    super::runtime::resolve_platform(platform).await?;
    let database = document.database.clone();
    let readiness_budget_seconds = document.readiness_budget_seconds;
    let drain_bound_seconds = document.drain_bound_seconds;
    let revocation_seconds = document.revocation_seconds;
    let prod = document.prod;
    let disposable = document.disposable;
    let settings = platform.cluster.postgres_settings().await?;
    let projects: Vec<_> = match app {
        Some(app) => vec![document.into_app(app)?],
        None => document.into_projects().collect(),
    };
    let first = projects
        .first()
        .context("environment has no selected projects")?;
    let (org, env) = (&first.settings.org, &first.settings.env);
    let reserved = env_sql_effects::reserve(lock, &projects, prod, disposable).await?;
    refresh::configure_broker(platform, lock, org, env).await?;
    if database.backup.is_some() {
        crate::platform_env::backup_fields(&settings)?;
    }
    for (project, instance) in projects.iter().zip(reserved) {
        configure_project(platform, project, app, &instance, &database, &settings, lock)
            .await
            .with_context(|| {
                format!(
                    "Configure project {} failed. Run env apply again to continue.",
                    project.settings.project
                )
            })?;
    }
    refresh::apply(platform, lock, org, env, &settings, Some(drain_bound_seconds)).await?;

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
    configuration::write_env(
        &mut transaction,
        org,
        env,
        readiness_budget_seconds,
        drain_bound_seconds,
        revocation_seconds,
    )
    .await
    .context("save the applied environment settings")?;
    transaction
        .commit()
        .await
        .context("commit the environment configuration")
}

async fn configure_project(
    platform: &Platform,
    document: &EnvDocument,
    app: Option<&AppName>,
    instance: &InstanceSuffix,
    database: &Database,
    settings: &PostgresSettings,
    lock: &LifecycleLock,
) -> anyhow::Result<()> {
    let triple = &document.triple();
    let configured = env_sql_effects::read_locked_configuration(lock, triple)
        .await?
        .is_some();
    if configured {
        let connection = connection_for(triple, instance, &platform.cluster.namespace);
        let owner = connection.to_json()?;
        platform.prepare_database(&connection).await?;
        let unfinished =
            env_sql_effects::unfinished_in_database(&owner, &connection.database, &triple.env, app)
                .await?;
        ensure!(
            unfinished.is_empty(),
            "{}",
            super::drain::describe(&unfinished)
        );
    }
    let (project, apps) =
        read_project(lock, document, triple, instance, database, settings, configured).await?;
    refresh::apply_project(
        platform,
        lock,
        triple,
        instance,
        project,
        apps,
        Some(document),
    )
    .await
}

pub(super) async fn read_project<'a>(
    lock: &LifecycleLock,
    document: &'a EnvDocument,
    triple: &Triple,
    instance: &InstanceSuffix,
    database: &Database,
    settings: &'a PostgresSettings,
    configured: bool,
) -> anyhow::Result<(ProjectApply<'a>, impl Iterator<Item = &'a AppName> + use<'a>)> {
    let schemas = env_sql_effects::read_project_applied(lock, triple)
        .await?
        .filter(|(recorded, _)| recorded == instance)
        .map_or_default(|(_, applied)| applied.schemas);
    Ok((
        ProjectApply {
            database: database.clone(),
            postgres: settings,
            schemas,
            credentials_ready: configured,
        },
        document.apps.keys(),
    ))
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
    env_sql_effects::save_deployment(system, triple, &document.configuration()).await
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
