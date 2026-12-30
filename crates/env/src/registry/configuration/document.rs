//! Read the environment and its applied projects in one database snapshot.

use std::{collections::BTreeMap, fmt};

use anyhow::Context as _;
use serde::Deserialize;
use sqlx::types::Json;
use wamn_registry::{AppName, EnvName, OrgId, ProjectId, instance_suffix::InstanceSuffix};

use super::{AppliedProjectSettings, Integration, Schema, SchemaMode};
use crate::env::document::{AppSelection, EnvFile, Project};

/// An unassigned environment cannot select a single active target.
#[derive(Debug)]
pub struct ActiveTargetError {
    env: EnvName,
}

impl fmt::Display for ActiveTargetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Environment {} has no assigned target and requires exactly one active target.",
            self.env
        )
    }
}

impl std::error::Error for ActiveTargetError {}

#[derive(sqlx::FromRow)]
struct StoredEnvironment {
    target: Option<String>,
    active_targets: Vec<String>,
    prod: bool,
    disposable: bool,
    readiness_budget_seconds: i32,
    drain_bound_seconds: i32,
    revocation_seconds: i32,
    host_pods: Option<i32>,
    guest_pool_size: Option<i32>,
    connections: Json<BTreeMap<String, Integration>>,
    projects: Json<Vec<StoredProject>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct StoredProject {
    pub project: ProjectId,
    pub active: bool,
    pub instance_suffix: InstanceSuffix,
    pub applied: AppliedProjectSettings,
    schema_mode: Option<SchemaMode>,
    apps: BTreeMap<AppName, AppSelection>,
}

async fn read_applied_environment(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    env: &EnvName,
    include_document: bool,
) -> Result<Option<StoredEnvironment>, sqlx::Error> {
    sqlx::query_as::<_, StoredEnvironment>(
        "SELECT t.name AS target,
                ARRAY(SELECT name FROM registry.target WHERE $3 AND e.target_id IS NULL AND active LIMIT 2) AS active_targets,
                e.prod, e.disposable, e.readiness_budget_seconds, e.drain_bound_seconds, e.revocation_seconds, e.host_pods, e.guest_pool_size,
                COALESCE((SELECT jsonb_object_agg(name, jsonb_build_object('version', version))
                    FROM registry.env_integration WHERE $3 AND org=e.org AND env=e.env), '{}') AS connections,
                COALESCE((SELECT jsonb_agg(jsonb_build_object(
                    'project', p.project, 'instance_suffix', p.instance_suffix, 'applied', p.applied,
                    'active', project.active, 'schema_mode', p.schema_mode,
                    'apps', COALESCE((SELECT jsonb_object_agg(a.app, jsonb_build_object(
                        'client', CASE WHEN a.client_package IS NOT NULL
                            THEN jsonb_build_object('package', a.client_package, 'web', a.client_web) END,
                        'connections', COALESCE((SELECT jsonb_object_agg(c.alias, c.connection_name)
                            FROM registry.env_app_connection c
                            WHERE (c.org,c.env,c.project,c.app)=(a.org,a.env,a.project,a.app)), '{}')))
                        FROM registry.env_app a
                        WHERE $3 AND (a.org,a.env,a.project)=(p.org,p.env,p.project) AND a.active), '{}')
                    ) ORDER BY p.project)
                    FROM registry.project_env p
                    JOIN registry.project project ON (project.org,project.id)=(p.org,p.project)
                    WHERE (p.org,p.env)=(e.org,e.env) AND p.active AND p.applied IS NOT NULL
                      AND ($3 OR p.applied->>'restoring' IS NULL)), '[]') AS projects
         FROM registry.env e LEFT JOIN registry.target t ON t.id=e.target_id
         WHERE e.org=$1 AND e.env=$2",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(include_document)
    .fetch_optional(connection)
    .await
}

/// Read all active deployments with saved settings, including inactive projects.
pub(crate) async fn active_applied(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    env: &EnvName,
) -> Result<Vec<StoredProject>, sqlx::Error> {
    Ok(read_applied_environment(connection, org, env, false)
        .await?
        .map_or_default(|row| row.projects.0))
}

/// Rebuild the environment document from the registry, if the environment exists.
pub async fn read_document(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    env: &EnvName,
) -> anyhow::Result<Option<EnvFile>> {
    let Some(row) = read_applied_environment(connection, org, env, true)
        .await
        .with_context(|| format!("read environment settings for {org}/{env}"))?
    else {
        return Ok(None);
    };
    let target = document_target(row.target, row.active_targets)
        .ok_or_else(|| ActiveTargetError { env: env.clone() })?;
    let projects = row
        .projects
        .0
        .into_iter()
        .map(|project| Project {
            name: project.project,
            database: project.applied.database,
            event_retention: project.applied.event_retention,
            schema: Schema { mode: project.schema_mode },
            apps: project.apps,
        })
        .collect();
    Ok(Some(EnvFile {
        org: org.clone(),
        env: env.clone(),
        target,
        prod: row.prod,
        disposable: row.disposable,
        readiness_budget_seconds: row.readiness_budget_seconds,
        drain_bound_seconds: row.drain_bound_seconds,
        revocation_seconds: row
            .revocation_seconds
            .try_into()
            .context("read revocation_seconds")?,
        host_pods: row
            .host_pods
            .unwrap_or_else(crate::platform_env::default_host_pods),
        guest_pool_size: row
            .guest_pool_size
            .unwrap_or_else(wamn_postgres::default_guest_pool_size),
        connections: row.connections.0,
        projects,
    }))
}

fn document_target(target: Option<String>, active_targets: Vec<String>) -> Option<String> {
    target.or_else(|| <[String; 1]>::try_from(active_targets).ok().map(|[name]| name))
}

#[cfg(test)]
mod tests {
    use super::document_target;

    #[test]
    fn document_uses_the_assigned_target() {
        assert_eq!(
            document_target(Some("assigned".into()), vec![]).as_deref(),
            Some("assigned")
        );
    }

    #[test]
    fn unassigned_environment_requires_one_active_target() {
        assert_eq!(
            document_target(None, vec!["cloud".into()]).as_deref(),
            Some("cloud")
        );
        assert_eq!(document_target(None, vec![]), None);
        assert_eq!(
            document_target(None, vec!["cloud".into(), "local".into()]),
            None
        );
    }
}
