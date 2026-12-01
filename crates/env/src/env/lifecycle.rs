//! Authenticated environment configuration through installer-owned resources.
use super::database::DatabaseConnection;
use super::{
    Platform,
    chart_values::project_values,
    document::{Database, EnvDocument, EnvFile},
    ensure as resources,
};
use crate::env_sql_effects;
use crate::provision_project_env::workload;
use crate::registry::configuration::{self, AppliedProjectSettings};
use crate::registry::lifecycle_lock::LifecycleLock;
use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use wamn_kubernetes::deployment_components::PostgresSettings;
use wamn_kubernetes::helm::{self, Wait};
use wamn_postgres::database::{ConnectionConfig, capture_configuration, connection_for};
use wamn_registry::{Triple, name};

pub async fn configure(
    platform: &mut Platform,
    document: EnvFile,
    app: Option<&wamn_registry::AppName>,
) -> anyhow::Result<()> {
    super::runtime::resolve_platform(platform).await?;
    let lock = LifecycleLock::open(
        DatabaseConnection::Direct(&platform.system_database_url),
        &document.org,
        &document.env,
    )
    .await?;
    let result = lock
        .protect(async {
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
            let project_names: Vec<_> = projects
                .iter()
                .map(|project| project.settings.project.as_str())
                .collect();
            let reserved = env_sql_effects::reserve(&lock, &projects, prod, disposable).await?;
            let count =
                env_sql_effects::project_count(&lock, &first.settings.org, &first.settings.env)
                    .await?;
            super::broker::configure(platform, &first.settings.org, &first.settings.env, count)
                .await?;
            let (org, env) = (&first.settings.org, &first.settings.env);
            let mut host_values =
                resources::read_host_values(platform, &lock, org, env, &project_names, None, None)
                    .await?;
            if database.backup.is_some() {
                crate::platform_env::backup_fields(&settings)?;
            }
            for (project, instance) in projects.iter().zip(reserved) {
                configure_project(
                    platform, project, app, &instance, &database, &settings, &lock,
                )
                .await
                .with_context(|| {
                    format!(
                        "Configure project {} failed. Run env apply again to continue.",
                        project.settings.project
                    )
                })?;
            }
            // Keep the lifecycle lock, but finish the Helm call before opening the SQL transaction.
            host_values["drainBoundSeconds"] = drain_bound_seconds.into();
            resources::upgrade_host(platform, org, env, &host_values).await?;
            let mut connection = wamn_postgres::connect(&platform.system_transaction_url).await?;
            let mut transaction =
                wamn_postgres::provisioning_transaction::provisioning_transaction(&mut connection)
                    .await?;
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
            transaction.commit().await?;
            Ok(())
        })
        .await;
    lock.release().await;
    result
}

async fn configure_project(
    platform: &Platform,
    document: &EnvDocument,
    app: Option<&wamn_registry::AppName>,
    instance: &wamn_registry::instance_suffix::InstanceSuffix,
    database: &Database,
    settings: &PostgresSettings,
    lock: &LifecycleLock,
) -> anyhow::Result<()> {
    let triple = &document.triple();
    let connection = &connection_for(triple, instance, &platform.cluster.namespace);
    let unconfigured = env_sql_effects::read_locked_configuration(lock, triple)
        .await?
        .is_none();
    let owner = connection.to_json()?;
    if !unconfigured {
        platform.prepare_database(connection).await?;
        let unfinished =
            env_sql_effects::unfinished_in_database(&owner, &connection.database, &triple.env, app)
                .await?;
        ensure!(
            unfinished.is_empty(),
            "{}",
            super::drain::describe(&unfinished)
        );
    }
    let schemas = env_sql_effects::read_project_applied(lock, triple)
        .await?
        .filter(|(recorded, _)| recorded == instance)
        .map_or_default(|(_, applied)| applied.schemas);
    let capture = capture_configuration(connection.clone())?;
    let publication =
        wamn_registry::name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
    let connections = workload::connections(connection)?;

    let applied = AppliedProjectSettings {
        database: database.clone(),
        postgres: settings.clone(),
        nats_public_key: super::broker::configure_project(platform, triple).await?,
        schemas,
    };
    let mut values = project_values(
        platform,
        triple,
        instance,
        connection,
        Some(&applied),
        document.apps.keys(),
    )?;
    let schemas = &applied.schemas;
    let paused = env_sql_effects::capture_gap_open(lock, triple).await?;
    values["cdcReader"]["pause"] = paused.into();
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let namespace = helm::org_release_namespace(&platform.cluster.namespace);
    helm::recover_pending(&platform.cluster, &namespace, &release, Wait::None).await?;
    env_sql_effects::save_project_applied(lock, triple, &applied).await?;
    super::release::submit_project(
        &platform.cluster,
        &platform.chart,
        &namespace,
        &release,
        &values,
    )
    .await?;
    // Wait for the database before preparing the replication slot.
    super::release::wait_database(&platform.cluster, connection, &capture).await?;
    if unconfigured {
        platform.prepare_database(connection).await?;
    }
    LifecycleLock::hold(
        DatabaseConnection::Wait {
            input: &owner,
            database: &connection.database,
        },
        triple,
        async |project_lock| {
            env_sql_effects::initialize_project(project_lock, &connection.database, unconfigured)
                .await?;
            env_sql_effects::fill(
                &platform.system_transaction_url,
                &owner,
                triple,
                &platform.identity_issuer,
            )
            .await?;
            env_sql_effects::grant_workload(project_lock, &connections).await?;
            if !schemas.is_empty() {
                platform.prepare_database(&capture).await?;
                env_sql_effects::prepare_cdc(
                    &owner,
                    &capture.to_json()?,
                    &connection.database,
                    &publication,
                    schemas,
                )
                .await?;
            }
            resources::ensure_stream(platform, triple).await?;
            if !schemas.is_empty() && !paused {
                platform.cluster.wait_reader_ready(triple).await?;
            }
            // Stop before save deactivates the apps, so apply can retry a failed stop.
            let removed: Vec<_> = super::analyse::app_releases(platform, lock, triple)
                .await?
                .into_iter()
                .filter(|(app, _)| !document.apps.contains_key(app))
                .collect();
            // Refuse before any uninstall, so no removed application stops alone.
            let mut unfinished = Vec::new();
            for (app, _) in &removed {
                unfinished.extend(
                    env_sql_effects::unfinished_runs(project_lock, &triple.env, Some(app)).await?,
                );
            }
            ensure!(
                unfinished.is_empty(),
                "{}",
                super::drain::describe(&unfinished)
            );
            for (removed, release) in removed {
                println!("stopping {removed} (release {release})");
                super::drain::stop(platform, project_lock, &triple.env, &removed, &release).await?;
            }
            env_sql_effects::save_deployment(lock, triple, &document.configuration()).await?;
            Ok(())
        },
    )
    .await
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
