//! Statements and transaction scopes for environment deployment.

#[cfg(test)]
mod lock_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use crate::env_sql::{
    close_capture_gap_sql, insert_capture_gap_sql, lock_newest_capture_gap_sql,
    select_event_reader_origin_sql, upsert_event_reader_sql,
};
use crate::registry::{
    configuration::{AppliedProjectSettings, EnvConfiguration},
    lifecycle_lock::LifecycleLock,
};
use anyhow::{Context as _, bail, ensure};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{Connection as _, FromRow as _, PgConnection as Client, Row as _};
use wamn_app::app_config::AppConfig;
use wamn_component_policy::PackageManifest;
use wamn_digest::Digest;
use wamn_package::{
    PackageName,
    package_schema::{AppliedPackage, PublicationTable},
};
use wamn_postgres::connect;
use wamn_postgres::database::ConnectionConfig;
use wamn_postgres::provisioning_transaction as provision_project_env;
use wamn_registry::{
    AppName, EnvName, OrgId, ProjectEnvKey, ProjectId, Triple, instance_suffix::InstanceSuffix,
    platform_domain::PlatformDomain,
};
use wamn_routes::HostOperation;
use wamn_workflow_graph::WorkflowGraph;

#[cfg(test)]
mod capture_tests;
#[cfg(test)]
mod event_transaction;

use crate::{
    configuration::SequenceDefault,
    env::{
        capture_gap::ClosedCaptureGap,
        database::{
            CaptureStatus, ConnectionBinding, IntegrationBinding, MISSING_CAPTURE_REASON,
            PendingCaptureGap,
        },
        document::EnvDocument,
        drain::UnfinishedRun,
    },
    migrations::SchemaReport,
};

pub(crate) async fn connect_project(url: &str) -> anyhow::Result<Client> {
    let mut client = connect(url).await?;
    let owner: String = sqlx::query(
        "SELECT pg_get_userbyid(datdba) FROM pg_database WHERE datname=current_database()",
    )
    .fetch_one(&mut client)
    .await?
    .get(0);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "SET ROLE {}",
        postgres_protocol::escape::escape_identifier(&owner)
    )))
    .execute(&mut client)
    .await
    .map(drop)?;
    Ok(client)
}

pub(crate) async fn app_names(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<BTreeSet<AppName>> {
    let mut client = system.client().await;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut client).await?;
    let apps: BTreeSet<wamn_registry::AppName> = sqlx::query_scalar::<_, String>(
        "SELECT app FROM registry.env_app WHERE org=$1 AND env=$2 AND project=$3 AND active",
    )
    .bind(triple.org.as_str())
    .bind(triple.env.as_str())
    .bind(triple.project.as_str())
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|name| wamn_postgres::decode_text(name, 0))
    .collect::<Result<_, _>>()?;
    tx.commit().await?;
    drop(client);
    Ok(apps)
}

#[derive(sqlx::FromRow)]
struct UnfinishedRunRow {
    package_id: String,
    run_id: String,
}

impl From<UnfinishedRunRow> for UnfinishedRun {
    fn from(row: UnfinishedRunRow) -> Self {
        Self {
            package_id: row.package_id,
            run_id: row.run_id,
        }
    }
}

pub(crate) async fn unfinished(
    client: &mut sqlx::PgConnection,
    env: &EnvName,
    app: Option<&AppName>,
) -> anyhow::Result<Vec<UnfinishedRun>> {
    let mut transaction =
        wamn_postgres::provisioning_transaction::provisioning_transaction(client).await?;
    let runs = sqlx::query(
        "SELECT package_id, run_id FROM wamn_run.run
          WHERE env = $1 AND ($2::text IS NULL OR package_id = $2)
            AND status = 'running'
          ORDER BY package_id, run_id",
    )
    .bind(env.as_str())
    .bind(app.map(AppName::as_str))
    .try_map(|row| UnfinishedRunRow::from_row(&row).map(UnfinishedRun::from))
    .fetch_all(&mut *transaction)
    .await
    .context("read unfinished application runs")?;
    transaction.commit().await?;
    Ok(runs)
}

pub(crate) async fn project_count(
    system: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    include_retained: bool,
) -> anyhow::Result<u32> {
    let db = &mut *system.client().await;
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(db).await?;
    let count =
        wamn_identity::identity::nats::project_count(&mut tx, org, env, include_retained).await?;
    tx.commit().await?;
    Ok(u32::try_from(count)?)
}

/// Read protected configuration as the provisioning component.
async fn read_configuration(
    connection: &mut sqlx::PgConnection,
    triple: &Triple,
) -> Result<Option<EnvConfiguration>, sqlx::Error> {
    let mut transaction = wamn_identity::identity::transaction::read_platform_connection(
        connection,
        wamn_principal::PlatformComponent::Provisioning,
    )
    .await?;
    let configuration = crate::registry::configuration::read(&mut transaction, triple).await?;
    transaction.commit().await?;
    Ok(configuration)
}

pub(crate) async fn host_projects(
    system: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    excluded: Option<&ProjectId>,
    drain_bound_seconds: Option<i32>,
) -> anyhow::Result<(Vec<ProjectId>, i32)> {
    let mut client = system.client().await;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut client).await?;
    let projects: Vec<ProjectId> = sqlx::query_scalar::<_, String>(
        "SELECT project FROM registry.project_env WHERE org=$1 AND env=$2 AND active
         AND ($3::text IS NULL OR project<>$3)
         AND schema_mode IS NOT NULL ORDER BY project",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(excluded.map(wamn_registry::ProjectId::as_str))
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|project| wamn_postgres::decode_text(project, 0))
    .collect::<Result<_, _>>()?;
    let drain_bound_seconds = match drain_bound_seconds {
        Some(seconds) => seconds,
        None => crate::registry::deployment::drain_bound_seconds(&mut tx, org, env)
            .await
            .with_context(|| format!("read the host drain bound for {org}/{env}"))?,
    };
    tx.commit().await?;
    drop(client);
    Ok((projects, drain_bound_seconds))
}

pub(crate) async fn env_active(
    system: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
) -> anyhow::Result<bool> {
    crate::registry::deployment::env_active(&mut *system.client().await, org, env)
        .await?
        .context("environment is not registered")
}

pub(crate) async fn host_capacity(
    system: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
) -> anyhow::Result<crate::platform_env::HostCapacity> {
    let mut client = system.client().await;
    let mut transaction =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut client).await?;
    let capacity = crate::registry::deployment::host_capacity(&mut transaction, org, env)
        .await
        .with_context(|| format!("read host_pods and guest_pool_size for {org}/{env}"))?;
    transaction.commit().await?;
    Ok(capacity)
}

pub(crate) async fn require_published_capture(
    project: &mut sqlx::PgConnection,
    publication: &str,
    manifests: &BTreeMap<PackageName, PackageManifest>,
) -> anyhow::Result<()> {
    let published = publication_members(project, publication).await?;
    for (package, manifest) in manifests {
        for (id, model) in &manifest.models {
            if &model.owner == package && model.cdc.is_some() {
                ensure!(
                    !published
                        .iter()
                        .any(|table| table.schema == model.schema && table.name == model.table),
                    "Package {package} cannot change capture for model {id} after creation"
                );
            }
        }
    }
    if !published.is_empty()
        || manifests.values().any(|manifest| {
            wamn_package::package_schema::captured_models(manifest)
                .next()
                .is_some()
        })
    {
        ensure!(
            crate::capture_sql::event_function_exists(project).await?,
            "missing event transaction migration, refresh the environment first"
        );
    }
    Ok(())
}

#[cfg(test)]
pub(crate) async fn published_tables(
    owner: &str,
    publication: &str,
) -> anyhow::Result<Vec<PublicationTable>> {
    publication_members(&mut connect(owner).await?, publication).await
}

/// Read the actual membership, including tables with no committed mapping.
async fn publication_members(
    project: &mut sqlx::PgConnection,
    publication: &str,
) -> anyhow::Result<Vec<PublicationTable>> {
    let retained: Vec<(String, String)> = sqlx::query_as(
        "SELECT n.nspname::text, c.relname::text
         FROM pg_publication p JOIN pg_publication_rel r ON r.prpubid=p.oid
         JOIN pg_class c ON c.oid=r.prrelid JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE p.pubname=$1",
    )
    .bind(publication)
    .fetch_all(project)
    .await?;
    let mut tables = Vec::with_capacity(retained.len());
    for (schema, name) in retained {
        tables.push(PublicationTable {
            schema: schema.parse()?,
            name: name.parse()?,
        });
    }
    tables.sort_unstable();
    Ok(tables)
}

pub(crate) const CAPTURE_REQUIREMENT: &str = "Capture requires a permanent table that is not a partition or an inherited table, with a primary key without generated columns and REPLICA IDENTITY DEFAULT or FULL";

/// PostgreSQL must identify old rows for UPDATE and DELETE on every member.
pub(crate) async fn require_replica_identity(
    project: &mut sqlx::PgConnection,
    tables: &[PublicationTable],
) -> anyhow::Result<()> {
    if let Some((schema, table)) = unpublishable_tables(project, tables).await?.first() {
        bail!("Cannot publish {schema}.{table}. {CAPTURE_REQUIREMENT}");
    }
    Ok(())
}

/// Skip invalid additions but report existing members that need repair.
pub(crate) async fn retain_publishable_tables(
    owner: &str,
    published: &[PublicationTable],
    tables: &mut Vec<PublicationTable>,
) -> anyhow::Result<Vec<String>> {
    let invalid = unpublishable_tables(&mut connect(owner).await?, tables).await?;
    let is_invalid = |table: &PublicationTable| {
        invalid
            .iter()
            .any(|(schema, name)| table.schema.as_str() == schema && table.name.as_str() == name)
    };
    tables.retain(|table| !is_invalid(table) || published.contains(table));
    Ok(tables
        .iter()
        .filter(|table| is_invalid(table))
        .map(|table| format!("{}.{}", table.schema, table.name))
        .collect())
}

async fn unpublishable_tables(
    project: &mut sqlx::PgConnection,
    tables: &[PublicationTable],
) -> Result<Vec<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "WITH candidates AS (
             SELECT * FROM jsonb_to_recordset($1) AS t(schema text, name text)
             UNION
             SELECT n.nspname::text, c.relname::text
             FROM pg_publication_rel r JOIN pg_publication p ON p.oid=r.prpubid
             JOIN pg_class c ON c.oid=r.prrelid JOIN pg_namespace n ON n.oid=c.relnamespace
             WHERE p.pubupdate OR p.pubdelete
         )
         SELECT t.schema, t.name FROM candidates t
         WHERE NOT EXISTS (
             SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
             WHERE n.nspname=t.schema AND c.relname=t.name AND c.relkind='r'
               AND c.relpersistence='p'
               AND NOT EXISTS (SELECT FROM pg_inherits h WHERE h.inhrelid=c.oid)
               AND EXISTS (
                   SELECT FROM pg_index i WHERE i.indrelid=c.oid AND i.indisvalid
                     AND i.indisready AND i.indislive AND i.indisprimary
                     AND NOT EXISTS (
                         SELECT FROM pg_attribute a
                         WHERE a.attrelid=c.oid AND a.attgenerated <> ''
                           AND a.attnum = ANY(i.indkey[0:i.indnkeyatts-1])
                     )
                     AND (c.relreplident='f' OR (c.relreplident='d' AND i.indimmediate))
               ))",
    )
    .bind(sqlx::types::Json(tables))
    .fetch_all(project)
    .await
}

/// Whether the environment's CDC is in place, judged by what it observes: the
/// publication `cdc_name` captures exactly `tables` in database `project`, the
/// connection the probe runs on.
///
/// # Errors
///
/// When the probe fails.
pub(crate) async fn cdc_in_place(
    project: &mut sqlx::PgConnection,
    cdc_name: &str,
    tables: &[PublicationTable],
) -> anyhow::Result<bool> {
    sqlx::query_scalar(
        "WITH expected AS (SELECT schema, name FROM jsonb_to_recordset($2) AS t(schema text, name text)),
              published AS (SELECT schemaname::text, tablename::text FROM pg_publication_tables WHERE pubname = $1)
         SELECT EXISTS (
             SELECT FROM pg_publication p WHERE p.pubname = $1 AND NOT p.puballtables AND p.pubinsert AND p.pubupdate AND p.pubdelete AND NOT p.pubtruncate
             AND NOT EXISTS (SELECT FROM pg_publication_namespace n WHERE n.pnpubid = p.oid)
             AND NOT EXISTS (
                 (SELECT * FROM published EXCEPT SELECT * FROM expected)
                 UNION ALL
                 (SELECT * FROM expected EXCEPT SELECT * FROM published)
             )
         )",
    )
    .bind(cdc_name)
    .bind(sqlx::types::Json(tables))
    .fetch_one(&mut *project)
    .await
    .context("probe the CDC publication tables")
}

/// Wait for the operator to apply the explicit table list.
pub(crate) async fn wait_publication(
    owner: &str,
    publication: &str,
    tables: &[PublicationTable],
) -> anyhow::Result<()> {
    let mut project = connect(owner).await?;
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        while !cdc_in_place(&mut project, publication, tables).await? {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .with_context(|| format!("wait for publication {publication}"))??;
    crate::capture_sql::remove_unpublished_triggers(&mut project, publication).await
}

/// Create each integration application principal and its declared dependency role.
/// An identical apply writes no rows.
///
/// # Errors
///
/// Returns an error if an identity is disabled or a database write fails.
pub(crate) async fn materialize_app_principals(
    domain: &PlatformDomain,
    project_url: &str,
    project_env_key: &wamn_registry::ProjectEnvKey,
    packages: &BTreeMap<wamn_package::PackageName, PackageManifest>,
) -> anyhow::Result<()> {
    use wamn_principal::PlatformComponent;

    let apps = packages
        .values()
        .filter(|package| wamn_release::publish_release::composes_integration(package))
        .collect::<Vec<_>>();
    if apps.is_empty() {
        return Ok(());
    }
    let mut project = connect_project(project_url).await?;
    let mut transaction = project.begin().await?;
    wamn_postgres::operation_grant_lock::lock_operation_grants(&mut transaction, project_env_key)
        .await?;
    wamn_postgres::bind_platform_principal(&mut transaction, PlatformComponent::Provisioning)
        .await?;
    for package in &apps {
        let subject =
            wamn_registry::resource_names::app_subject(project_env_key, &package.package.id);
        wamn_identity::identity::app::service::write_service(
            &mut transaction,
            domain,
            &subject,
            &subject,
        )
        .await?;
        let role = format!("app-{}", package.package.id.as_str().replace('_', "-"));
        wamn_authentication::administration::create_role(&mut transaction, &role).await?;
    }
    write_runtime_grants(&mut transaction, project_env_key, &apps, packages).await?;
    transaction.commit().await?;
    Ok(())
}

/// Add the selected application's permissions while retaining grants needed by running code.
/// Principals and generated roles must be active. Shared or authored roles refuse.
async fn write_runtime_grants(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project_env_key: &wamn_registry::ProjectEnvKey,
    apps: &[&PackageManifest],
    packages: &BTreeMap<wamn_package::PackageName, PackageManifest>,
) -> anyhow::Result<()> {
    let dependency_manifests = packages
        .values()
        .map(|package| (&package.package.id, package))
        .collect();
    for package in apps {
        let subject =
            wamn_registry::resource_names::app_subject(project_env_key, &package.package.id);
        let principal =
            wamn_identity::identity::app::service::active_service(transaction, &subject)
                .await?
                .with_context(|| {
                    format!("application principal {subject} is absent or inactive")
                })?;
        let role = format!("app-{}", package.package.id.as_str().replace('_', "-"));
        let owned: bool = sqlx::query(
            "SELECT EXISTS (SELECT FROM platform.role WHERE name=$1 AND created_by=wamn_authority.platform_principal($3)) \
             AND NOT EXISTS (SELECT FROM platform.user_role WHERE role_name=$1 AND user_id<>$2)",
        )
        .bind(&role)
        .bind(sqlx::types::Uuid::from(principal))
        .bind(wamn_principal::PlatformComponent::Provisioning.principal_name())
        .fetch_one(&mut **transaction)
        .await?
        .get(0);
        ensure!(
            owned,
            "application role {role} is missing, authored, or shared or resolve its ownership"
        );
        for permission in wamn_release::publish_release::app_dependency_permissions(
            package,
            &dependency_manifests,
        )? {
            wamn_authentication::administration::mutate_grant(
                transaction,
                project_env_key,
                wamn_authentication::administration::GrantAuthority::Provisioning,
                wamn_authentication::administration::GrantChange::Permission {
                    role: &role,
                    reference: &permission,
                    grant: true,
                },
            )
            .await?;
        }
        wamn_authentication::administration::mutate_grant(
            transaction,
            project_env_key,
            wamn_authentication::administration::GrantAuthority::Provisioning,
            wamn_authentication::administration::GrantChange::UserRole {
                user_id: &principal,
                role: &role,
                grant: true,
            },
        )
        .await?;
    }
    Ok(())
}

/// Create the `platform.number_sequence` row of each sequence default that has none.
/// A row that exists keeps its pattern (`docs/architecture/data-access.md#numbering`).
pub(crate) async fn create_number_sequences(
    project: &LifecycleLock,
    sequences: &[SequenceDefault],
) -> anyhow::Result<()> {
    let mut project = project.client().await;
    let mut transaction = sqlx::Connection::begin(&mut *project).await?;
    wamn_postgres::bind_platform_principal(
        &mut transaction,
        wamn_principal::PlatformComponent::Provisioning,
    )
    .await?;
    for sequence in sequences {
        let pattern = parse_number_pattern(&sequence.pattern)?;
        let inserted: Option<uuid::Uuid> = sqlx::query_scalar(
            "INSERT INTO platform.number_sequence (app, name, pattern, pattern_parts) \
             VALUES ($1, $2, $3, $4) ON CONFLICT (app, name) DO NOTHING RETURNING id",
        )
        .bind(sequence.app.as_str())
        .bind(&sequence.name)
        .bind(&sequence.pattern)
        .bind(wamn_number_pattern::postgres_parts(&pattern))
        .fetch_optional(&mut *transaction)
        .await
        .context("create number sequence")?;
        if let Some(id) = inserted {
            let counters: Vec<_> = pattern.sequence_counters().collect();
            create_counter_objects(&mut transaction, id, &counters, false).await?;
        }
    }
    transaction.commit().await?;
    Ok(())
}

/// Fill parsed parts under the exclusive lock held by project setup.
pub(crate) async fn backfill_number_patterns(
    project: &mut sqlx::PgConnection,
) -> anyhow::Result<()> {
    let patterns: Vec<(uuid::Uuid, String)> =
        sqlx::query_as("SELECT id, pattern FROM platform.number_sequence")
            .fetch_all(&mut *project)
            .await?;
    // This derived column does not change the pattern or its audit history.
    sqlx::raw_sql(
        "ALTER TABLE platform.number_sequence
           DISABLE TRIGGER wamn_record_history_stamp,
           DISABLE TRIGGER wamn_record_history_log",
    )
    .execute(&mut *project)
    .await?;
    for (id, source) in patterns {
        let pattern = parse_number_pattern(&source)?;
        sqlx::query("UPDATE platform.number_sequence SET pattern_parts = $2 WHERE id = $1")
            .bind(id)
            .bind(wamn_number_pattern::postgres_parts(&pattern))
            .execute(&mut *project)
            .await?;
    }
    sqlx::raw_sql(
        "ALTER TABLE platform.number_sequence
           ALTER COLUMN pattern_parts SET NOT NULL,
           ENABLE TRIGGER wamn_record_history_stamp,
           ENABLE TRIGGER wamn_record_history_log",
    )
    .execute(project)
    .await?;
    Ok(())
}

/// Move counters while project setup holds the old table's exclusive lock.
pub(crate) async fn move_number_counters(
    project: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> anyhow::Result<()> {
    let patterns: Vec<(uuid::Uuid, String, Vec<String>)> = sqlx::query_as(
        "SELECT s.id, s.pattern, ARRAY(
             SELECT c.counter FROM platform.number_counter_state AS c
             WHERE c.sequence_id = s.id AND c.key_value = ''
         )
         FROM platform.number_sequence AS s",
    )
    .fetch_all(&mut **project)
    .await?;
    if patterns.is_empty() {
        return Ok(());
    }
    wamn_postgres::bind_platform_principal(
        project,
        wamn_principal::PlatformComponent::Provisioning,
    )
    .await?;
    for (id, source, existing) in patterns {
        let pattern = parse_number_pattern(&source)?;
        let mut retired: BTreeSet<_> = existing.into_iter().collect();
        for counter in pattern.counters() {
            retired.remove(counter.name());
        }
        if !retired.is_empty() {
            // A retired name can be a former unkeyed counter or a per= allocator.
            // Use its latest pattern to distinguish them.
            let prior_patterns: Vec<String> = sqlx::query_scalar(
                "SELECT after->>'pattern' FROM platform.number_sequence_history
                 WHERE row_key = jsonb_build_object('id', $1::uuid) AND after ? 'pattern'
                 ORDER BY position DESC",
            )
            .bind(id)
            .fetch_all(&mut **project)
            .await?;
            let mut counters = Vec::new();
            for source in &prior_patterns {
                for counter in parse_number_pattern(source)?.counters() {
                    if let Some(name) = retired.take(counter.name())
                        && counter.uses_postgres_sequence()
                    {
                        counters.push(name);
                    }
                }
                if retired.is_empty() {
                    break;
                }
            }
            let counters: Vec<_> = counters.iter().map(String::as_str).collect();
            create_counter_objects(project, id, &counters, true).await?;
        }
        let counters: Vec<_> = pattern.sequence_counters().collect();
        create_counter_objects(project, id, &counters, true).await?;
    }
    Ok(())
}

fn parse_number_pattern(source: &str) -> anyhow::Result<wamn_number_pattern::Pattern> {
    wamn_number_pattern::parse(source)
        .map_err(|_| anyhow::anyhow!("stored number pattern is invalid"))
}

async fn create_counter_objects(
    project: &mut sqlx::PgConnection,
    id: uuid::Uuid,
    counters: &[&str],
    move_existing: bool,
) -> anyhow::Result<()> {
    if !counters.is_empty() {
        sqlx::query("SELECT platform.ensure_number_counter_sequences($1, $2, $3)")
            .bind(id)
            .bind(counters)
            .bind(move_existing)
            .execute(project)
            .await
            .context("create PostgreSQL counter sequences")?;
    }
    Ok(())
}

pub(crate) async fn check_workflows(
    project: &LifecycleLock,
    app: &AppConfig,
) -> anyhow::Result<()> {
    let mut project = project.client().await;
    let graphs = sqlx::query_as::<_, (String, Value)>(
        "SELECT workflow_id, graph_json FROM catalog.workflow
         WHERE env=$1 AND app=$2 AND enabled ORDER BY workflow_id",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .fetch_all(&mut *project)
    .await?;
    for (name, value) in graphs {
        let graph = WorkflowGraph::parse(&value)?;
        wamn_app::app_config::check_workflow_references(app, &graph)
            .with_context(|| format!("enabled workflow {name}"))?;
    }
    Ok(())
}

/// Refuse a package apply if it removes capture for an enabled workflow source.
pub(crate) async fn check_capture_workflows(
    owner: &str,
    env: &wamn_registry::EnvName,
    manifests: &BTreeMap<PackageName, PackageManifest>,
) -> anyhow::Result<()> {
    if manifests.is_empty() {
        return Ok(());
    }
    let packages: Vec<_> = manifests.keys().map(PackageName::as_str).collect();
    let sources = sqlx::query_as::<_, (String, String)>(
        "SELECT source_package, entity FROM catalog.workflow
         WHERE env = $1 AND enabled AND trigger = 'data_change'
           AND source_package = ANY($2::text[])
         ORDER BY source_package, entity",
    )
    .bind(env.as_str())
    .bind(packages)
    .fetch_all(&mut connect(owner).await?)
    .await
    .context("check enabled data-change workflows before package apply")?;
    for (package, entity) in sources {
        ensure!(
            wamn_package::package_schema::captured_models(&manifests[package.as_str()])
                .any(|(model, _)| model.as_str() == entity),
            "enabled workflow uses data-change source {package}/{entity}, which the package will no longer capture"
        );
    }
    Ok(())
}

/// Delete migration-owned objects and application state. Callers stop users first.
pub(crate) async fn reset_database(
    system: &LifecycleLock,
    database_url: &str,
    migration_url: &str,
    triple: &wamn_registry::Triple,
) -> anyhow::Result<()> {
    let disposable =
        crate::registry::deployment::disposable(&mut *system.client().await, triple).await?;
    ensure!(disposable, "environment is not recorded as disposable");
    let mut client = wamn_postgres::connect(database_url).await?;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(&mut client)
        .await?;
    let login = {
        let mut migration = wamn_postgres::connect(migration_url).await?;
        let login = wamn_postgres::migration_scope::require_project_login(&mut migration).await?;
        let migration_database: String = sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(&mut migration)
            .await?;
        ensure!(
            migration_database == database,
            "migration and owner connections name different databases"
        );
        login
    };
    let mut tx = client
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await?;
    let timeout_ms = i32::try_from(crate::apply_package::SCHEMA_LOCK_TIMEOUT.as_millis())?;
    sqlx::query(
        "SELECT set_config('lock_timeout', LEAST(NULLIF(setting::integer, 0), $1)::text, true) \
         FROM pg_settings WHERE name = 'lock_timeout'",
    )
    .bind(timeout_ms)
    .execute(&mut *tx)
    .await?;
    sqlx::query(wamn_postgres::TEXT_TRANSACTION_LOCK_SQL)
        .bind(wamn_postgres::package_lock_key(&database))
        .execute(&mut *tx)
        .await
        .context("lock the database for schema reset")?;
    sqlx::raw_sql("SET LOCAL lock_timeout TO DEFAULT")
        .execute(&mut *tx)
        .await?;
    wamn_postgres::bind_platform_principal(
        &mut tx,
        wamn_principal::PlatformComponent::Provisioning,
    )
    .await?;
    let schemas: Vec<String> = sqlx::query_scalar(
        "SELECT nspname::text FROM pg_namespace WHERE nspowner = (SELECT datdba FROM pg_database WHERE datname = current_database()) AND nspname NOT LIKE 'pg_%' AND nspname NOT IN ('public','information_schema','platform','wamn_authority','wamn_history','catalog','wamn_run') AND NOT EXISTS (SELECT FROM pg_depend WHERE classid='pg_namespace'::regclass AND objid=pg_namespace.oid AND deptype='e')",
    )
    .fetch_all(&mut *tx)
    .await?;
    let functions: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT p.oid::regprocedure::text FROM pg_trigger t \
         JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace \
         JOIN pg_proc p ON p.oid=t.tgfoid \
         WHERE n.nspname=ANY($1) AND p.pronamespace='wamn_history'::regnamespace \
           AND starts_with(p.proname::text,n.nspname::text||'__')",
    )
    .bind(&schemas)
    .fetch_all(&mut *tx)
    .await?;
    for schema in schemas {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA IF EXISTS {} CASCADE",
            postgres_protocol::escape::escape_identifier(&schema)
        )))
        .execute(&mut *tx)
        .await?;
    }
    for function in functions {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP FUNCTION {function}")))
            .execute(&mut *tx)
            .await?;
    }
    // Reset clears package migration history and keeps platform migration history.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT quote_ident(n.nspname)||'.'||quote_ident(c.relname)
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname='wamn_history' AND starts_with(c.relname::text, 'migration_')
           AND c.relkind='r' AND c.oid IS DISTINCT FROM to_regclass($1)::oid",
    )
    .bind(wamn_postgres::migrations::platform_history_table("project"))
    .fetch_all(&mut *tx)
    .await?;
    for table in tables {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP TABLE {table}")))
            .execute(&mut *tx)
            .await?;
    }
    let tables: Vec<String> = sqlx::query_scalar("SELECT quote_ident(n.nspname)||'.'||quote_ident(c.relname) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname IN ('catalog','wamn_run') AND c.relkind='r'")
        .fetch_all(&mut *tx).await?;
    if !tables.is_empty() {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "TRUNCATE {} CASCADE",
            tables.join(", ")
        )))
        .execute(&mut *tx)
        .await?;
    }
    let counter_set = HostOperation::NumberCounterSet;
    let counter_set_reference = counter_set
        .set()
        .attachments()
        .find(|(_, attachment)| attachment.route.operation == counter_set)
        .map(|(_, attachment)| attachment.reference.as_str())
        .context("find the counter set operation")?;
    // Stop new claims before clearing application claims and restarting counters.
    sqlx::raw_sql("LOCK TABLE platform.write_log IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM platform.write_log WHERE operation <> $1")
        .bind(counter_set_reference)
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(
        "DO $reset_numbering$
         BEGIN
             IF to_regclass('platform.number_counter_state') IS NULL THEN
                 TRUNCATE platform.number_counter;
             ELSE
                 PERFORM platform.reset_number_counters();
             END IF;
         END;
         $reset_numbering$;",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "{} {}",
        crate::project_setup::grant_workload_login_sql(
            wamn_identity_protocol::workload_role::WorkloadRoleFamily::Migration,
            &database,
            &login,
        ),
        crate::project_migration::grants_sql(&login)
    )))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn package_baselines(
    url: &str,
) -> anyhow::Result<BTreeMap<PackageName, AppliedPackage>> {
    let mut client = connect_project(url).await?;
    let mut packages = BTreeMap::new();
    for row in
        sqlx::query("SELECT package_id, package_version, artifact_digest FROM catalog.package")
            .fetch_all(&mut client)
            .await?
    {
        let id = wamn_package::PackageName::try_from(row.try_get::<String, _>(0)?)
            .context("decode package_id")?;
        packages.insert(
            id.clone(),
            AppliedPackage {
                coordinate: wamn_package::PackageCoordinate::new(
                    id,
                    row.try_get::<String, _>(1)?
                        .try_into()
                        .context("decode package_version")?,
                ),
                artifact_digest: row
                    .try_get::<Option<&str>, _>(2)?
                    .map(str::parse)
                    .transpose()?,
            },
        );
    }
    Ok(packages)
}

pub(crate) async fn observe_package_migrations(
    connection: &mut Client,
    path: &Path,
    key: &ProjectEnvKey,
    id: &PackageName,
) -> anyhow::Result<SchemaReport> {
    let migrator = wamn_postgres::package_migrations::migrator(path).await?;
    crate::migrations::observe_history(
        connection,
        &crate::project_migration::history_table(key, id),
        &migrator.migrations,
    )
    .await
}
/// Clear the applied bundle while the caller holds the environment lock.
pub(crate) async fn clear_applied_bundle(
    system_transaction_url: &str,
    org: &OrgId,
    env: &EnvName,
) -> anyhow::Result<()> {
    let mut connection = connect(system_transaction_url).await?;
    let mut transaction = provision_project_env::provisioning_transaction(&mut connection).await?;
    wamn_platform_install::env_install::record_applied_bundle(&mut transaction, org, env, None)
        .await?;
    transaction
        .commit()
        .await
        .context("clear the applied bundle before changing the environment")
}

pub(crate) async fn clear_capture_registration(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<()> {
    let mut client = system.client().await;
    let mut transaction = provision_project_env::provisioning_transaction(&mut client).await?;
    crate::registry::deployment::clear_capture_registration(&mut transaction, triple).await?;
    transaction.commit().await?;
    Ok(())
}

/// Record deactivation after teardown while the caller holds the lifecycle lock.
pub(crate) async fn deactivate_registry_row(
    system: &LifecycleLock,
    triple: &Triple,
    data: bool,
) -> anyhow::Result<Vec<String>> {
    let mut system = system.client().await;
    let mut transaction =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut system)
            .await
            .context("begin the registry deactivation")?;
    crate::registry::deployment::deactivate(&mut transaction, triple)
        .await
        .context("deactivate the registry.project_env row")?;
    if data {
        sqlx::query(
            "UPDATE registry.project_env SET applied=NULL WHERE org=$1 AND project=$2 AND env=$3",
        )
        .bind(triple.org.as_str())
        .bind(triple.project.as_str())
        .bind(triple.env.as_str())
        .execute(&mut *transaction)
        .await?;
    }
    transaction
        .commit()
        .await
        .context("commit the registry deactivation")?;
    Ok(vec![format!("deactivated the project in env {triple}")])
}

pub(crate) async fn reserve(
    system: &LifecycleLock,
    projects: &[EnvDocument],
    prod: bool,
    disposable: bool,
) -> anyhow::Result<Vec<InstanceSuffix>> {
    let first = projects
        .first()
        .context("environment has no selected projects")?;
    let mut reserved = Vec::with_capacity(projects.len());
    let mut client = system.client().await;
    let mut transaction = provision_project_env::provisioning_transaction(&mut client).await?;
    wamn_identity::identity::org::lock_org_memberships(&mut transaction, &first.settings.org)
        .await?;
    for project in projects {
        crate::env_registry::require_active_project(&mut transaction, &project.triple()).await?;
    }
    for project in projects {
        reserved.push(
            reserve_project(&mut transaction, project, prod, disposable)
                .await
                .with_context(|| format!("reserve project {}", project.settings.project))?,
        );
    }
    wamn_platform_install::env_install::record_applied_bundle(
        &mut transaction,
        &first.settings.org,
        &first.settings.env,
        None,
    )
    .await
    .context("clear the applied bundle before changing the environment")?;
    transaction
        .commit()
        .await
        .context("commit project reservations")?;
    Ok(reserved)
}

async fn reserve_project(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    document: &EnvDocument,
    prod: bool,
    disposable: bool,
) -> anyhow::Result<wamn_registry::instance_suffix::InstanceSuffix> {
    wamn_registry::name::validate_project_env_cdc(
        &document.settings.org,
        &document.settings.project,
        &document.settings.env,
    )?;
    let instance = crate::provision_project_env::new_instance_suffix()?;
    crate::env_registry::record_project_env(
        transaction,
        &document.triple(),
        &document.settings.target,
        &instance,
        prod,
        disposable,
    )
    .await
}

pub(crate) async fn save_deployment(
    system: &LifecycleLock,
    triple: &Triple,
    configuration: Option<&EnvConfiguration>,
) -> anyhow::Result<()> {
    let mut connection = system.client().await;
    let mut tx = provision_project_env::provisioning_transaction(&mut connection).await?;
    if let Some(configuration) = configuration {
        ensure!(
            crate::registry::configuration::write(&mut tx, configuration).await?,
            "provision the environment before applying configuration"
        );
    }
    sqlx::query(sqlx::AssertSqlSafe(upsert_event_reader_sql()))
        .bind(triple.org.as_str())
        .bind(triple.project.as_str())
        .bind(triple.env.as_str())
        .execute(&mut *tx)
        .await
        .with_context(|| format!("register the CDC reader for {triple}"))?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn deactivation_inputs(
    system: &LifecycleLock,
    triple: &Triple,
    data: bool,
) -> anyhow::Result<Option<(InstanceSuffix, i32, bool)>> {
    let (org, project, env) = (&triple.org, &triple.project, &triple.env);
    let row =
        sqlx::query_as::<_, (String, i32, bool)>(crate::env_sql::PROJECT_ENV_DEACTIVATE_INPUTS)
            .bind(org.as_str())
            .bind(project.as_str())
            .bind(env.as_str())
            .bind(data)
            .fetch_optional(&mut *system.client().await)
            .await
            .context("read the environment row")?;
    row.map(|(instance, drain, active)| {
        Ok((
            wamn_postgres::decode_text(instance, 0).context("read the environment row")?,
            drain,
            active,
        ))
    })
    .transpose()
}

pub(crate) async fn capture_exists(
    owner: &ConnectionConfig,
    capture_name: &str,
) -> anyhow::Result<bool> {
    let observer = wamn_postgres::database_configuration(&owner.to_json()?, "postgres").await?;
    let mut observer = connect_for_delete(connect(&observer), true).await?;
    if let Some(row) = sqlx::query("SELECT active FROM pg_replication_slots WHERE slot_name=$1")
        .bind(capture_name)
        .fetch_optional(&mut observer)
        .await?
    {
        if row.get::<bool, _>(0) {
            bail!("replication slot is active");
        }
        Ok(true)
    } else {
        Ok(false)
    }
}
pub(crate) async fn drop_capture(
    capture: &ConnectionConfig,
    capture_name: &str,
) -> anyhow::Result<()> {
    let mut connection = connect_for_delete(connect(&capture.to_json()?), true).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(crate::capture_sql::drop_capture_sql(
        capture_name,
    )))
    .execute(&mut connection)
    .await?;
    Ok(())
}

pub(crate) async fn revoke_project_connections(project: &LifecycleLock) -> anyhow::Result<()> {
    let mut project = project.client().await;
    let mut transaction = project.begin().await?;
    wamn_postgres::bind_platform_principal(
        &mut transaction,
        wamn_principal::PlatformComponent::Provisioning,
    )
    .await?;
    sqlx::query(
        "WITH locked_connections AS MATERIALIZED (
             SELECT id FROM platform.connection ORDER BY id FOR NO KEY UPDATE
         )
         DELETE FROM platform.credential_value v
         USING platform.credential k, locked_connections c
         WHERE v.credential_id=k.id AND k.connection_id=c.id",
    )
    .execute(&mut *transaction)
    .await
    .context("remove the retained database's connection credential values")?;
    wamn_identity::identity::app::disable_connection_services(&mut transaction)
        .await
        .context("disable the retained database's connection principals")?;
    transaction.commit().await?;
    Ok(())
}

pub(crate) async fn connect_for_delete(
    connection: impl Future<Output = anyhow::Result<sqlx::PgConnection>>,
    data: bool,
) -> anyhow::Result<sqlx::PgConnection> {
    if data {
        tokio::time::timeout(Duration::from_secs(10), connection)
            .await
            .context("connect to project database")?
    } else {
        connection.await
    }
}

pub(crate) fn database_missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<sqlx::Error>()
        .and_then(sqlx::Error::as_database_error)
        .is_some_and(|error| error.code().as_deref() == Some("3D000"))
}

pub(crate) fn database_unreachable(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<sqlx::Error>() {
        Some(sqlx::Error::Io(_)) => true,
        Some(sqlx::Error::Database(_)) => database_missing(error),
        _ => error.is::<tokio::time::error::Elapsed>(),
    }
}

/// Whether the project has any capture gap that still needs resynchronization.
pub(crate) async fn capture_gap_open(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<bool> {
    let mut client = system.client().await;
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM registry.capture_gap g
         JOIN registry.project_env p USING (org, env, project)
         WHERE g.org = $1 AND g.project = $2 AND g.env = $3 AND p.active AND g.resync_at IS NULL)",
    )
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .bind(triple.env.as_str())
    .fetch_one(&mut *client)
    .await?)
}

pub(crate) async fn capture_registration(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar(select_event_reader_origin_sql())
        .bind(triple.org.as_str())
        .bind(triple.project.as_str())
        .bind(triple.env.as_str())
        .fetch_optional(&mut *system.client().await)
        .await
        .context("read the registry.event_reader row")
}

pub(crate) async fn pending_capture_gap(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<Option<PendingCaptureGap>> {
    sqlx::query_as(
        "SELECT created_at, reason, start_lsn::text, start_at FROM (
             SELECT created_at, reason, start_lsn, start_at, end_lsn
             FROM registry.capture_gap
             WHERE org = $1 AND project = $2 AND env = $3
             ORDER BY created_at DESC LIMIT 1
         ) newest WHERE end_lsn IS NULL",
    )
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .bind(triple.env.as_str())
    .fetch_optional(&mut *system.client().await)
    .await
    .context("read the unfinished capture gap")
}

pub(crate) async fn inspect_capture(
    url: &str,
    database: &str,
    replication_name: &str,
    pending: Option<PendingCaptureGap>,
) -> anyhow::Result<(CaptureStatus, Client)> {
    let mut admin = wamn_postgres::connect(url)
        .await
        .context("connect to the project database for capture gap recovery")?;
    let current: String = sqlx::query("SELECT current_database()::text")
        .fetch_one(&mut admin)
        .await
        .context("read the database of --admin-database-url")?
        .get(0);
    ensure!(
        current == database,
        "--admin-database-url reaches database {current}, not the project-env database {database}"
    );
    let state = sqlx::query(
        "SELECT active, confirmed_flush_lsn::text, wal_status::text, \
                    invalidation_reason::text, database::text, plugin::text, failover \
             FROM pg_replication_slots WHERE slot_name = $1",
    )
    .bind(replication_name)
    .fetch_optional(&mut admin)
    .await
    .context("read the slot")?;
    let (reason, confirmed) = match state {
        None => (MISSING_CAPTURE_REASON.to_owned(), None),
        Some(row) => {
            ensure!(
                row.get::<Option<&str>, _>(4) == Some(database)
                    && row.get::<Option<&str>, _>(5) == Some("pgoutput"),
                "slot {replication_name} does not use pgoutput in database {database}"
            );
            let active: bool = row.get(0);
            let confirmed: Option<String> = row.get(1);
            let wal_status: Option<String> = row.get(2);
            let invalidation: Option<String> = row.get(3);
            if active {
                bail!("slot {replication_name} is active: a reader still streams from it");
            }
            if invalidation.is_none() && wal_status.as_deref() != Some("lost") {
                ensure!(
                    row.get::<bool, _>(6),
                    "slot {replication_name} does not have failover enabled"
                );
                let position = confirmed.context("read the slot position")?;
                let status = match pending {
                    Some(gap) => CaptureStatus::PendingGap {
                        gap,
                        repaired_position: Some(position),
                    },
                    None => CaptureStatus::Healthy,
                };
                return Ok((status, admin));
            }
            (
                invalidation.unwrap_or_else(|| "wal_status lost".to_owned()),
                confirmed,
            )
        }
    };

    let status = match pending {
        Some(gap) => CaptureStatus::PendingGap {
            gap,
            repaired_position: None,
        },
        None => CaptureStatus::NewGap { reason, confirmed },
    };
    Ok((status, admin))
}

pub(crate) async fn repair_capture(
    admin: &mut Client,
    replication_name: &str,
) -> anyhow::Result<String> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(crate::capture_sql::drop_capture_sql(
        replication_name,
    )))
    .execute(&mut *admin)
    .await
    .map(drop)
    .context("drop the recorded capture position")?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        crate::capture_sql::create_failover_capture_sql(replication_name),
    ))
    .execute(&mut *admin)
    .await
    .map(drop)
    .context("create the slot again")?;
    sqlx::query_scalar(
        "SELECT confirmed_flush_lsn::text FROM pg_replication_slots
         WHERE slot_name = $1 AND database = current_database() AND plugin = 'pgoutput'
         AND failover",
    )
    .bind(replication_name)
    .fetch_one(&mut *admin)
    .await
    .context("read the new failover-enabled pgoutput slot's first position in the project database")
}
pub(crate) async fn record_capture_gap(
    system: &LifecycleLock,
    triple: &Triple,
    replication_name: &str,
    reason: &str,
    start_lsn: Option<&str>,
    start_at: DateTime<Utc>,
) -> anyhow::Result<DateTime<Utc>> {
    let env = &triple.env;
    let mut client = system.client().await;
    let mut transaction = capture_transaction(&mut client).await?;
    let created_at: DateTime<Utc> =
        sqlx::query(sqlx::AssertSqlSafe((insert_capture_gap_sql()).to_string()))
            .bind(triple.org.as_str())
            .bind(triple.project.as_str())
            .bind(env.as_str())
            .bind(replication_name)
            .bind(start_lsn)
            .bind(start_at)
            .bind(reason)
            .fetch_one(&mut *transaction)
            .await
            .context("write the registry.capture_gap row")?
            .get(0);

    transaction.commit().await?;

    Ok(created_at)
}

pub(crate) async fn finish_capture_gap(
    system: &LifecycleLock,
    triple: &Triple,
    created_at: DateTime<Utc>,
    end_lsn: &str,
) -> anyhow::Result<()> {
    let mut client = system.client().await;
    let mut transaction = capture_transaction(&mut client).await?;
    sqlx::query(
        "UPDATE registry.capture_gap SET end_lsn = $5::text::pg_lsn
         WHERE org = $1 AND project = $2 AND env = $3 AND created_at = $4
         AND end_lsn IS NULL RETURNING created_at",
    )
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .bind(triple.env.as_str())
    .bind(created_at)
    .bind(end_lsn)
    .fetch_one(&mut *transaction)
    .await
    .context("set the capture gap end position")?;
    transaction.commit().await?;
    Ok(())
}

/// Close the newest gap, retaining its original resynchronization time on retry.
pub(crate) async fn close_capture_gap(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<ClosedCaptureGap> {
    let mut system = system.client().await;
    let env = &triple.env;
    let mut transaction = capture_transaction(&mut system).await?;
    let newest = sqlx::query(sqlx::AssertSqlSafe(
        (lock_newest_capture_gap_sql()).to_string(),
    ))
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .bind(env.as_str())
    .fetch_optional(&mut *transaction)
    .await
    .context("read the newest registry.capture_gap row")?;
    let Some(newest) = newest else {
        bail!("{triple} has no capture gap row");
    };
    ensure!(
        newest.get::<bool, _>(3),
        "{triple} has an unfinished capture gap repair"
    );
    let created_at: DateTime<Utc> = newest.get(0);
    let replication_name: String = newest.get(1);
    let resync_at = match newest.get::<Option<DateTime<Utc>>, _>(2) {
        Some(recorded) => recorded,
        None => sqlx::query(sqlx::AssertSqlSafe(close_capture_gap_sql().to_string()))
            .bind(triple.org.as_str())
            .bind(triple.project.as_str())
            .bind(env.as_str())
            .bind(created_at)
            .fetch_one(&mut *transaction)
            .await
            .context("set resync_at")?
            .get(0),
    };
    transaction
        .commit()
        .await
        .context("commit the close transaction")?;
    Ok(ClosedCaptureGap {
        triple: triple.clone(),
        replication_name,
        created_at,
        resync_at,
    })
}

async fn capture_transaction(
    client: &mut Client,
) -> anyhow::Result<sqlx::Transaction<'_, sqlx::Postgres>> {
    use sqlx::Connection as _;
    let mut transaction = client.begin().await?;
    wamn_postgres::bind_platform_principal(
        &mut transaction,
        wamn_principal::PlatformComponent::Provisioning,
    )
    .await?;
    Ok(transaction)
}

pub(crate) async fn env_target(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<Option<Option<String>>> {
    Ok(sqlx::query_scalar::<_, Option<String>>(
        "SELECT target_id::text FROM registry.env WHERE org=$1 AND env=$2",
    )
    .bind(triple.org.as_str())
    .bind(triple.env.as_str())
    .fetch_optional(&mut *system.client().await)
    .await?)
}

pub(crate) async fn connection_binding(
    project: &LifecycleLock,
    name: &str,
) -> anyhow::Result<Option<ConnectionBinding>> {
    let connection=sqlx::query("SELECT c.id::text,c.integration_type,g.parameters,c.target_id::text,c.authority FROM platform.connection c JOIN platform.connection_generation g ON (g.connection_id,g.generation)=(c.id,c.active_generation) WHERE c.name=$1 AND c.active")
            .bind(name).fetch_optional(&mut *project.client().await).await?;
    connection
        .map(|row| {
            Ok(ConnectionBinding {
                id: row.try_get(0)?,
                integration_type: row.try_get(1)?,
                parameters: row.try_get(2)?,
                target: row.try_get(3)?,
                authority: row.try_get(4)?,
            })
        })
        .transpose()
}

pub(crate) async fn integration_binding(
    system: &LifecycleLock,
    triple: &Triple,
    target: &str,
    version: i32,
    connection: &ConnectionBinding,
) -> anyhow::Result<Option<IntegrationBinding>> {
    let row = sqlx::query(
        "SELECT t.code,t.runtime_type,v.parameter_schema,v.digest,t.local_only,
                v.exports,v.write_interfaces,destination.type
         FROM registry.integration_type t
         JOIN registry.target destination
           ON destination.id=$2::text::uuid AND destination.name=$3 AND destination.active
         JOIN registry.env e ON e.org=$4 AND e.env=$5
         LEFT JOIN registry.integration_type_version v
           ON v.integration_type=t.code AND v.version=$6
         WHERE t.code=$1",
    )
    .bind(&connection.integration_type)
    .bind(&connection.target)
    .bind(target)
    .bind(triple.org.as_str())
    .bind(triple.env.as_str())
    .bind(version)
    .fetch_optional(&mut *system.client().await)
    .await?;
    row.map(|row| {
        Ok(IntegrationBinding {
            integration_type: row.try_get(0)?,
            runtime: row.try_get(1)?,
            schema: row.try_get(2)?,
            digest: row.try_get(3)?,
            local_only: row.try_get(4)?,
            exports: row.try_get(5)?,
            write_interfaces: row.try_get(6)?,
            placement: row.try_get(7)?,
        })
    })
    .transpose()
}

pub(crate) async fn installed_packages_in_database(
    input: &str,
) -> anyhow::Result<Vec<(PackageName, Option<Digest>)>> {
    Ok(crate::package_catalog::installed_package_artifacts(&mut connect(input).await?).await?)
}

pub(crate) async fn package_migrations(input: &str) -> anyhow::Result<Client> {
    connect_project(input).await
}

pub(crate) async fn connection(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<ConnectionConfig> {
    crate::platform_database::connection(&mut *system.client().await, triple).await
}

pub(crate) async fn read_locked_configuration(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<Option<EnvConfiguration>> {
    Ok(read_configuration(&mut *system.client().await, triple).await?)
}

pub(crate) async fn read_project_applied(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<Option<(InstanceSuffix, AppliedProjectSettings)>> {
    let mut client = system.client().await;
    Ok(crate::registry::configuration::read_applied(&mut client, triple).await?)
}

pub(crate) async fn require_project_applied(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<AppliedProjectSettings> {
    read_project_applied(system, triple)
        .await?
        .map(|(_, applied)| applied)
        .with_context(|| format!("project {triple} has no applied chart settings. Run env apply."))
}

pub(crate) async fn save_project_applied(
    system: &LifecycleLock,
    triple: &Triple,
    applied: &AppliedProjectSettings,
) -> anyhow::Result<()> {
    let mut client = system.client().await;
    let mut transaction = provision_project_env::provisioning_transaction(&mut client).await?;
    crate::registry::configuration::write_applied(&mut transaction, triple, Some(applied))
        .await
        .with_context(|| format!("save the applied chart settings for {triple}"))?;
    transaction.commit().await?;
    Ok(())
}

pub(crate) async fn fill(
    system_transaction_url: &str,
    owner: &str,
    triple: &Triple,
    issuer: &str,
) -> anyhow::Result<()> {
    let mut project = connect(owner).await?;
    let mut system = connect(system_transaction_url).await?;
    crate::env_fill::fill(
        &mut system,
        &mut project,
        issuer,
        wamn_authentication::administration::AppTarget {
            org: &triple.org,
            project: &triple.project,
            env: &triple.env,
        },
    )
    .await
}

pub(crate) async fn instance(
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<InstanceSuffix> {
    crate::registry::deployment::instance_suffix(&mut *system.client().await, triple)
        .await?
        .context("project deployment instance is absent")
}

pub(crate) async fn disposable(system: &LifecycleLock, triple: &Triple) -> anyhow::Result<bool> {
    Ok(crate::registry::deployment::disposable(&mut *system.client().await, triple).await?)
}

pub(crate) async fn unfinished_runs(
    project: &LifecycleLock,
    env: &EnvName,
    app: Option<&AppName>,
) -> anyhow::Result<Vec<UnfinishedRun>> {
    unfinished(&mut *project.client().await, env, app).await
}

pub(crate) async fn installed_packages(
    project: &LifecycleLock,
) -> anyhow::Result<Vec<(PackageName, Option<Digest>)>> {
    Ok(crate::package_catalog::installed_package_artifacts(&mut *project.client().await).await?)
}

pub(crate) async fn platform_domain(system: &LifecycleLock) -> anyhow::Result<PlatformDomain> {
    Ok(wamn_identity::identity::app::service::platform_domain(&mut *system.client().await).await?)
}
