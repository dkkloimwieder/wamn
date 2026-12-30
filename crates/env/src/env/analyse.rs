//! Application selection and workload lookups.

use crate::env_sql_effects;
use crate::registry::lifecycle_lock::LifecycleLock;

use std::collections::BTreeMap;

use anyhow::{Context as _, ensure};

use super::Platform;
use super::document::EnvDocument;

/// Select one application's inputs while preserving shared configuration.
pub fn select_app(
    document: &EnvDocument,
    app: Option<&wamn_registry::AppName>,
) -> anyhow::Result<EnvDocument> {
    let name = if let Some(name) = app {
        name
    } else {
        ensure!(document.apps.len() == 1, "name the application to analyse");
        document.apps.keys().next().expect("one application")
    };
    let selection = document
        .apps
        .get(name)
        .with_context(|| format!("application {name} is not declared"))?;
    Ok(EnvDocument {
        readiness_budget_seconds: document.readiness_budget_seconds,
        drain_bound_seconds: document.drain_bound_seconds,
        revocation_seconds: document.revocation_seconds,
        guest_pool_size: document.guest_pool_size,
        event_retention: document.event_retention,
        database: document.database.clone(),
        apps: BTreeMap::from([(name.to_owned(), selection.clone())]),
        settings: crate::registry::configuration::EnvSettings {
            org: document.settings.org.clone(),
            project: document.settings.project.clone(),
            env: document.settings.env.clone(),
            target: document.settings.target.clone(),
            schema: document.settings.schema,
            integrations: document
                .settings
                .integrations
                .iter()
                .filter(|(name, _)| {
                    selection
                        .connections
                        .values()
                        .any(|selected| selected.as_str() == *name)
                })
                .map(|(name, integration)| (name.clone(), integration.clone()))
                .collect(),
        },
    })
}

/// Derive app release names from active declarations and observed workloads.
pub(crate) async fn app_releases(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &wamn_registry::Triple,
) -> anyhow::Result<BTreeMap<wamn_registry::AppName, String>> {
    let mut apps: std::collections::BTreeSet<_> = env_sql_effects::active_apps(system, triple)
        .await?
        .into_keys()
        .collect();
    apps.extend(platform.cluster.apps(triple).await?);
    if !apps.is_empty() {
        wamn_registry::name::validate_project_env(&triple.org, &triple.project, &triple.env)?;
    }
    Ok(apps
        .into_iter()
        .map(|app| {
            let release = wamn_registry::resource_names::app_release_name(
                &triple.org,
                &triple.project,
                &triple.env,
                &app,
            );
            (app, release)
        })
        .collect())
}
