//! Compare a project's capture across deploys, even if the reader reconnects.

use super::{Env, inject_project_fault};
use anyhow::{Context as _, ensure};
use k8s_openapi::api::{apps::v1::Deployment, core::v1::Pod};
use kube::{Api, api::ListParams, core::Selector};
use wamn_registry::name;

#[derive(PartialEq, serde::Serialize)]
pub struct Capture {
    #[serde(rename = "slot_name")]
    pub name: String,
    publication_oid: i64,
    stats_reset: String,
    reader_created_at: String,
    #[serde(skip)]
    reader: String,
}

pub async fn mark(env: &Env) -> anyhow::Result<Capture> {
    inject_project_fault(
        env,
        "SELECT pg_stat_reset_replication_slot(slot_name) FROM pg_replication_slots
         WHERE database = current_database() AND slot_type = 'logical'
           AND slot_name IN (SELECT pubname FROM pg_publication)",
    )
    .await
    .map_err(|_| anyhow::anyhow!("reset replication statistics failed"))?;
    observe(env).await
}

pub async fn observe(env: &Env) -> anyhow::Result<Capture> {
    let triple = &env.triple;
    let mut system = env.org.cluster.observe_system().await?;
    let instance = wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
        .await?
        .context("active project instance")?;
    let name = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    let mut project = env.observe().await?;
    read(
        env,
        &mut system.connection,
        &mut project.connection,
        &name,
        true,
    )
    .await
}

/// The inactive deployment no longer resolves through the active project lookup.
pub async fn paused(
    env: &Env,
    project: &mut sqlx::PgConnection,
    name: &str,
) -> anyhow::Result<Capture> {
    let mut system = env.org.cluster.observe_system().await?;
    read(env, &mut system.connection, project, name, false).await
}

async fn read(
    env: &Env,
    system: &mut sqlx::PgConnection,
    project: &mut sqlx::PgConnection,
    expected_name: &str,
    active: bool,
) -> anyhow::Result<Capture> {
    let triple = &env.triple;
    let registration = sqlx::query_scalar(
        "SELECT r.created_at::text FROM registry.event_reader r
         WHERE org=$1 AND project=$2 AND env=$3 AND NOT EXISTS
         (SELECT FROM registry.capture_gap g WHERE (g.org,g.project,g.env) = (r.org,r.project,r.env))",
    )
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .bind(triple.env.as_str())
    .fetch_optional(system)
    .await?
    .context("missing reader registration or recorded capture gap")?;
    let (name, publication, reset) = sqlx::query_as(
        "SELECT s.slot_name::text, p.oid::bigint, stats.stats_reset::text
         FROM pg_publication p JOIN pg_replication_slots s ON s.slot_name=p.pubname
         JOIN pg_stat_replication_slots stats USING (slot_name)
         WHERE p.pubname=$1 AND NOT p.puballtables AND NOT p.pubtruncate
           AND s.database=current_database() AND s.active=$2 AND s.invalidation_reason IS NULL
           AND s.confirmed_flush_lsn IS NOT NULL",
    )
    .bind(expected_name)
    .bind(active)
    .fetch_one(project)
    .await?;
    let readers = Api::<Deployment>::namespaced(env.org.cluster.client.clone(), &env.namespace());
    let reader = readers
        .get(&name::cdc_reader_name(
            &triple.org,
            &triple.project,
            &triple.env,
        ))
        .await?;
    if active {
        ensure!(
            reader.status.and_then(|s| s.ready_replicas) == Some(1),
            "capture reader is not ready"
        );
    } else {
        let spec = reader.spec.context("reader Deployment spec")?;
        ensure!(spec.replicas == Some(0), "reader is not paused");
        let selector = Selector::try_from(spec.selector)?;
        let pods = Api::<Pod>::namespaced(env.org.cluster.client.clone(), &env.namespace());
        ensure!(
            pods.list(&ListParams::default().labels_from(&selector))
                .await?
                .items
                .is_empty(),
            "reader pods remain after deletion"
        );
    }
    let reader = reader.metadata.uid.context("reader UID")?;
    Ok(Capture {
        name,
        publication_oid: publication,
        stats_reset: reset,
        reader_created_at: registration,
        reader,
    })
}
