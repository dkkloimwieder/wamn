//! Compare a project's capture across deploys, even if the reader reconnects.

use super::{Env, inject_project_fault};
use anyhow::{Context as _, ensure};
use k8s_openapi::api::apps::v1::Deployment;
use kube::Api;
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
    let registration = sqlx::query_scalar(
        "SELECT r.created_at::text FROM registry.event_reader r
         WHERE org=$1 AND project=$2 AND env=$3 AND NOT EXISTS
         (SELECT FROM registry.capture_gap g WHERE (g.org,g.project,g.env) = (r.org,r.project,r.env))",
    )
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .bind(triple.env.as_str())
    .fetch_optional(&mut system.connection)
    .await?
    .context("missing reader registration or recorded capture gap")?;
    let mut project = env.observe().await?;
    let (publication, reset) = sqlx::query_as(
        "SELECT p.oid::bigint, stats.stats_reset::text
         FROM pg_publication p JOIN pg_replication_slots s ON s.slot_name=p.pubname
         JOIN pg_stat_replication_slots stats USING (slot_name)
         WHERE p.pubname=$1 AND NOT p.puballtables AND NOT p.pubtruncate
           AND s.database=current_database() AND s.active AND s.invalidation_reason IS NULL",
    )
    .bind(&name)
    .fetch_one(&mut project.connection)
    .await?;
    let readers = Api::<Deployment>::namespaced(env.org.cluster.client.clone(), &env.namespace());
    let reader = readers
        .get(&name::cdc_reader_name(
            &triple.org,
            &triple.project,
            &triple.env,
        ))
        .await?;
    ensure!(
        reader.status.and_then(|s| s.ready_replicas) == Some(1),
        "capture reader is not ready"
    );
    let reader = reader.metadata.uid.context("reader UID")?;
    Ok(Capture {
        name,
        publication_oid: publication,
        stats_reset: reset,
        reader_created_at: registration,
        reader,
    })
}
