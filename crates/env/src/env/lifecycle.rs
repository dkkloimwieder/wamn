//! Authenticated environment configuration through installer-owned resources.
use super::{
    Platform,
    document::{EnvDocument, EnvFile},
    refresh::{self, GuestPoolSize, ProjectApply},
    release::ProjectRelease,
};
use crate::env_sql_effects;
use crate::registry::{configuration, lifecycle_lock::LifecycleLock};
use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use wamn_kubernetes::deployment_components::PostgresSettings;
use wamn_postgres::database::{ConnectionConfig, connection_for};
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
    let requested_pool_size = document.guest_pool_size;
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
    let pool = GuestPoolSize {
        requested: requested_pool_size,
        deployed: env_sql_effects::guest_pool_size(lock, org, env).await?,
    };
    validate_project_sizing(lock, org, env, &projects, pool).await?;
    let reserved = env_sql_effects::reserve(lock, &projects, prod, disposable).await?;
    refresh::configure_broker(platform, lock, org, env).await?;
    if projects.iter().any(|project| {
        project
            .database
            .as_ref()
            .is_some_and(|database| database.backup.is_some())
    }) {
        crate::platform_env::backup_fields(&settings)?;
    }
    let targets: Vec<_> = projects
        .iter()
        .zip(reserved)
        .map(|(project, instance)| {
            let triple = project.triple();
            let connection = connection_for(&triple, &instance, &platform.cluster.namespace);
            (triple, instance, connection)
        })
        .collect();
    let mut releases = Vec::with_capacity(targets.len());
    for (project, (triple, instance, connection)) in projects.iter().zip(&targets) {
        let release = ProjectRelease::new(platform, triple, connection, pool.requested)?;
        configure_project(&release, project, app, instance, &settings, lock, pool)
            .await
            .with_context(|| {
                format!(
                    "Configure project {} failed. Run env apply again to continue.",
                    project.settings.project
                )
            })?;
        releases.push(release);
    }
    refresh::apply(
        platform,
        lock,
        org,
        env,
        &settings,
        Some(drain_bound_seconds),
        Some((pool, &releases)),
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
    configuration::write_env(
        &mut transaction,
        org,
        env,
        readiness_budget_seconds,
        drain_bound_seconds,
        revocation_seconds,
        pool.requested,
    )
    .await
    .context("save the applied environment settings")?;
    transaction
        .commit()
        .await
        .context("commit the environment configuration")
}

pub(super) async fn validate_project_sizing(
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    selected: &[EnvDocument],
    pool: GuestPoolSize,
) -> anyhow::Result<()> {
    if !pool.changed() {
        return Ok(());
    }
    let check = |project: &ProjectId, memory: &str| {
        crate::platform_env::require_guest_capacity(
            project,
            memory,
            crate::platform_env::HOST_REPLICAS,
            pool.requested,
        )
    };
    for document in selected {
        let database = document
            .database
            .as_ref()
            .context("project database sizing is absent")?;
        check(&document.settings.project, &database.memory)?;
    }
    let selected =
        |project: &ProjectId| selected.iter().any(|doc| &doc.settings.project == project);
    let (hosted, _) = env_sql_effects::host_projects(lock, org, env, None, None).await?;
    let applied = configuration::active_applied(&mut *lock.client().await, org, env).await?;
    for project in hosted.iter().filter(|project| !selected(project)) {
        ensure!(
            applied.iter().any(|(sized, _, _)| sized == project),
            "project {org}/{env}/{project} has no saved database sizing. Include the project and its database sizing in env apply."
        );
    }
    for (project, _, applied) in applied.iter().filter(|(project, _, _)| !selected(project)) {
        check(project, &applied.database.memory)?;
    }
    Ok(())
}

async fn configure_project(
    release: &ProjectRelease<'_>,
    document: &EnvDocument,
    app: Option<&AppName>,
    instance: &InstanceSuffix,
    settings: &PostgresSettings,
    lock: &LifecycleLock,
    pool: GuestPoolSize,
) -> anyhow::Result<()> {
    let (project, apps) =
        read_project(lock, document, release.triple, instance, settings, pool).await?;
    refresh::apply_project(
        release,
        lock,
        instance,
        project,
        apps,
        Some((document, app)),
    )
    .await
}

pub(super) async fn read_project<'a>(
    lock: &LifecycleLock,
    document: &'a EnvDocument,
    triple: &Triple,
    instance: &InstanceSuffix,
    settings: &'a PostgresSettings,
    pool: GuestPoolSize,
) -> anyhow::Result<(
    ProjectApply<'a>,
    impl Iterator<Item = &'a AppName> + use<'a>,
)> {
    let schemas = env_sql_effects::read_project_applied(lock, triple)
        .await?
        .filter(|(recorded, _)| recorded == instance)
        .map_or_default(|(_, applied)| applied.schemas);
    Ok((
        ProjectApply {
            database: document
                .database
                .clone()
                .context("project database sizing is absent")?,
            postgres: settings,
            schemas,
            pool,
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
