use sqlx::Row as _;
use std::collections::BTreeSet;

use anyhow::{Context as _, bail, ensure};
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::{CDC_EXCLUSION_TABLE, ENTITY_TABLE};

pub(crate) struct PendingExclusion {
    schema: String,
    oid: sqlx::postgres::types::Oid,
    owner: wamn_package::PackageName,
    id: String,
    table: String,
}

/// Move existing entities only after the worker records success.
pub(crate) async fn apply_exclusions(
    client: &mut sqlx::PgConnection,
    changes: &[PendingExclusion],
) -> anyhow::Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let mut tx = super::migration::begin(client).await?;
    for change in changes {
        set_schema(&mut tx, &change.schema).await?;
        let moved = sqlx::query(
            "WITH previous AS (
                DELETE FROM wamn_entity WHERE relation_oid=$1 AND package_id=$2 AND entity_id=$3
                RETURNING relation_oid, package_id, entity_id
             )
             INSERT INTO wamn_cdc_exclusion (relation_oid, package_id, relation_id, table_name)
             SELECT relation_oid, package_id, entity_id, $4 FROM previous",
        )
        .bind(change.oid)
        .bind(change.owner.as_str())
        .bind(&change.id)
        .bind(&change.table)
        .execute(&mut *tx)
        .await?;
        ensure!(
            moved.rows_affected() == 1,
            "capture mapping changed during deployment"
        );
    }
    tx.commit().await?;
    Ok(())
}

async fn set_schema(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    schema: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "SELECT set_config('search_path', 'pg_catalog,' || quote_ident($1) || ',pg_temp', true)",
    )
    .bind(schema)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn reconcile_entity_maps(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    schemas: &BTreeSet<&str>,
    plan: &wamn_package::package_schema::PackageMetadata,
    manifest: &PackageManifest,
) -> anyhow::Result<Vec<PendingExclusion>> {
    let mut pending = Vec::new();
    for schema in schemas {
        sqlx::raw_sql(sqlx::AssertSqlSafe(
            crate::capture_sql::ensure_entity_map_sql(schema),
        ))
        .execute(&mut **tx)
        .await
        .map(drop)
        .with_context(|| format!("ensure {schema}.{ENTITY_TABLE}"))?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(
            crate::capture_sql::ensure_cdc_exclusion_map_sql(schema),
        ))
        .execute(&mut **tx)
        .await
        .map(drop)
        .with_context(|| format!("ensure {schema}.{CDC_EXCLUSION_TABLE}"))?;
    }

    for model in &plan.models {
        let declaration = manifest
            .models
            .get(model.model_id.as_str())
            .expect("the migration plan preserves every manifest model");
        if declaration.owner != manifest.package.id {
            continue;
        }
        let map = if declaration.cdc.is_some() {
            RelationMap::ExcludedModel
        } else {
            RelationMap::Entity
        };
        if let Some(change) = reconcile_map(
            tx,
            map,
            model.schema.as_str(),
            model.table.as_str(),
            model.model_id.as_str(),
            &declaration.owner,
        )
        .await?
        {
            pending.push(change);
        }
    }
    for excluded in &plan.cdc_excluded_relations {
        reconcile_map(
            tx,
            RelationMap::CdcExclusion,
            excluded.schema.as_str(),
            excluded.table.as_str(),
            excluded.relation_id.as_str(),
            &manifest.package.id,
        )
        .await?;
    }
    Ok(pending)
}

#[derive(Clone, Copy)]
enum RelationMap {
    Entity,
    ExcludedModel,
    CdcExclusion,
}

async fn reconcile_map(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    map: RelationMap,
    schema: &str,
    table: &str,
    id: &str,
    owner: &wamn_package::PackageName,
) -> anyhow::Result<Option<PendingExclusion>> {
    let (map_table, id_column, other_table, label, schema_context) = match map {
        RelationMap::Entity => (
            ENTITY_TABLE,
            "entity_id",
            CDC_EXCLUSION_TABLE,
            "entity map",
            "validate manifest model schema for entity-map query",
        ),
        RelationMap::CdcExclusion | RelationMap::ExcludedModel => (
            CDC_EXCLUSION_TABLE,
            "relation_id",
            ENTITY_TABLE,
            "CDC exclusion map",
            "validate internal relation schema for CDC-exclusion query",
        ),
    };
    let schema_name = crate::schema::BareSchemaName::new(schema).context(schema_context)?;
    let quoted_schema = schema_name.quoted();
    let mapping_sql = format!(
        "SELECT mapped.package_id, mapped.{id_column}, mapped.table_name, \
                other_map.relation_oid \
           FROM pg_catalog.pg_class AS relation \
           JOIN pg_catalog.pg_namespace AS namespace ON namespace.oid = relation.relnamespace \
           LEFT JOIN {quoted_schema}.{map_table} AS mapped ON mapped.relation_oid = relation.oid \
           LEFT JOIN {quoted_schema}.{other_table} AS other_map ON other_map.relation_oid = relation.oid \
          WHERE namespace.nspname = $1 AND relation.relname = $2 \
            AND relation.relkind = 'r'",
    );
    let Some(mapping) = sqlx::query(sqlx::AssertSqlSafe(mapping_sql))
        .bind(schema)
        .bind(table)
        .fetch_optional(&mut **tx)
        .await
        .with_context(|| format!("read {label} {schema}.{table} ({id})"))?
    else {
        match map {
            RelationMap::Entity => bail!(
                "package-model-relation-missing: {id} maps {schema}.{table} but the migration stream did not create that table"
            ),
            RelationMap::CdcExclusion | RelationMap::ExcludedModel => bail!(
                "cdc-excluded-relation-missing: {id} maps {schema}.{table}, but the migration stream did not create that table"
            ),
        }
    };

    if let Some(oid) = mapping.try_get::<Option<sqlx::postgres::types::Oid>, _>(3)? {
        // Only the same owning model can change its capture setting.
        let statement = match map {
            RelationMap::Entity => {
                "DELETE FROM wamn_cdc_exclusion WHERE relation_oid=$1 AND package_id=$2 AND relation_id=$3"
            }
            RelationMap::ExcludedModel => {
                "SELECT 1 FROM wamn_entity WHERE relation_oid=$1 AND package_id=$2 AND entity_id=$3"
            }
            RelationMap::CdcExclusion => bail!(
                "package-relation-classification-conflict: {schema}.{table} is already entity-mapped"
            ),
        };
        let previous: String = sqlx::query_scalar("SELECT current_setting('search_path')")
            .fetch_one(&mut **tx)
            .await?;
        set_schema(tx, schema).await?;
        let matched = sqlx::query(statement)
            .bind(oid)
            .bind(owner.as_str())
            .bind(id)
            .execute(&mut **tx)
            .await?;
        ensure!(
            matched.rows_affected() == 1,
            "package-relation-classification-conflict: {schema}.{table} belongs to another relation"
        );
        sqlx::query("SELECT set_config('search_path', $1, true)")
            .bind(previous)
            .execute(&mut **tx)
            .await?;
        if matches!(map, RelationMap::ExcludedModel) {
            return Ok(Some(PendingExclusion {
                schema: schema.to_owned(),
                oid,
                owner: owner.clone(),
                id: id.to_owned(),
                table: table.to_owned(),
            }));
        }
    }
    let mapped_package = mapping
        .try_get::<Option<String>, _>(0)?
        .map(wamn_package::PackageName::try_from)
        .transpose()
        .context("decode mapped package_id")?;
    let mapped_id = mapping.get::<Option<&str>, _>(1);
    let mapped_table = mapping.get::<Option<&str>, _>(2);
    if let (Some(mapped_package), Some(mapped_id)) = (&mapped_package, mapped_id) {
        if mapped_package != owner || mapped_id != id {
            let refusal = match map {
                RelationMap::Entity => "package-entity-oid-rebind-refused",
                RelationMap::CdcExclusion | RelationMap::ExcludedModel => {
                    "package-cdc-exclusion-oid-rebind-refused"
                }
            };
            bail!(
                "{refusal}: {schema}.{table} is already mapped to {mapped_package}/{mapped_id}; cannot rebind it to {owner}/{id}"
            );
        }
        if mapped_table == Some(table) {
            return Ok(None);
        }
    }
    let (upsert_sql, label, refusal) = match map {
        RelationMap::Entity => (
            crate::capture_sql::upsert_entity_map_sql(schema),
            "entity map",
            "package-entity-map-write-refused",
        ),
        RelationMap::CdcExclusion | RelationMap::ExcludedModel => (
            crate::capture_sql::upsert_cdc_exclusion_map_sql(schema),
            "CDC exclusion",
            "package-cdc-exclusion-map-write-refused",
        ),
    };
    let affected = sqlx::query(sqlx::AssertSqlSafe(upsert_sql))
        .bind(owner.as_str())
        .bind(id)
        .bind(table)
        .execute(&mut **tx)
        .await
        .map(|result| result.rows_affected())
        .with_context(|| format!("upsert {label} {schema}.{table} ({id})"))?;
    ensure!(affected == 1, "{refusal}");
    Ok(None)
}
