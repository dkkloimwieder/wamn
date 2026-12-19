use sqlx::Row as _;
use std::collections::BTreeSet;

use anyhow::{Context as _, bail, ensure};
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::{CDC_EXCLUSION_TABLE, ENTITY_TABLE};

use crate::env::operation::CaptureChange;

#[derive(Debug)]
pub(crate) struct EntityRebind {
    table: String,
    current: String,
    requested: String,
}

impl std::fmt::Display for EntityRebind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "package-entity-oid-rebind-refused: {} is already mapped to {}; cannot rebind it to {}",
            self.table, self.current, self.requested
        )
    }
}

impl std::error::Error for EntityRebind {}

#[derive(Debug)]
pub(crate) struct SchemaMove {
    pub(crate) relation: String,
    pub(crate) from_schema: String,
}

impl std::fmt::Display for SchemaMove {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cannot move {} from schema {}",
            self.relation, self.from_schema
        )
    }
}

impl std::error::Error for SchemaMove {}

// A release can omit a schema that still holds mappings for its relations.
pub(crate) async fn relation_maps_sql(client: &mut sqlx::PgConnection) -> anyhow::Result<String> {
    use postgres_protocol::escape::{escape_identifier, escape_literal};
    use std::fmt::Write as _;

    let maps = sqlx::query_as::<_, (String, String)>(
        "SELECT n.nspname, c.relname FROM pg_catalog.pg_class c
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind = 'r' AND c.relname IN ($1, $2)",
    )
    .bind(ENTITY_TABLE)
    .bind(CDC_EXCLUSION_TABLE)
    .fetch_all(client)
    .await?;
    let mut sql = String::new();
    for (schema, map) in maps {
        let id = if map == ENTITY_TABLE {
            "entity_id"
        } else {
            "relation_id"
        };
        if !sql.is_empty() {
            sql.push_str(" UNION ALL ");
        }
        write!(
            sql,
            "SELECT {} AS map_schema, {} AS map_table, relation_oid, package_id, \
                    {id} AS model_id FROM {}.{}",
            escape_literal(&schema),
            escape_literal(&map),
            escape_identifier(&schema),
            escape_identifier(&map),
        )?;
    }
    Ok(sql)
}

pub(super) async fn reconcile_entity_maps(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    schemas: &BTreeSet<&str>,
    plan: &wamn_package::package_schema::PackageMetadata,
    manifest: &PackageManifest,
) -> anyhow::Result<()> {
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

    let maps = relation_maps_sql(tx).await?;
    if !maps.is_empty() {
        let moved = sqlx::query_as::<_, (String, String)>(sqlx::AssertSqlSafe(format!(
            "SELECT origins.map_schema, namespace.nspname::text || '.' || relation.relname::text
             FROM ({maps}) AS origins
             JOIN pg_catalog.pg_class AS relation ON relation.oid = origins.relation_oid
             JOIN pg_catalog.pg_namespace AS namespace ON namespace.oid = relation.relnamespace
             WHERE origins.package_id = $1 AND namespace.nspname::text <> origins.map_schema
             LIMIT 1"
        )))
        .bind(manifest.package.id.as_str())
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((from_schema, relation)) = moved {
            bail!(SchemaMove {
                relation,
                from_schema,
            });
        }
    }
    for model in &plan.models {
        let declaration = manifest
            .models
            .get(model.model_id.as_str())
            .expect("the migration plan preserves every manifest model");
        let map = if declaration.cdc.is_some() {
            RelationMap::CdcExclusion
        } else {
            RelationMap::Entity
        };
        reconcile_map(
            tx,
            map,
            model.schema.as_str(),
            model.table.as_str(),
            model.model_id.as_str(),
            &declaration.owner,
        )
        .await?;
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
    Ok(())
}

#[derive(Clone, Copy)]
enum RelationMap {
    Entity,
    CdcExclusion,
}

async fn reconcile_map(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    map: RelationMap,
    schema: &str,
    table: &str,
    id: &str,
    owner: &wamn_package::PackageName,
) -> anyhow::Result<()> {
    let (map_table, id_column, other_table, label, schema_context) = match map {
        RelationMap::Entity => (
            ENTITY_TABLE,
            "entity_id",
            CDC_EXCLUSION_TABLE,
            "entity map",
            "validate manifest model schema for entity-map query",
        ),
        RelationMap::CdcExclusion => (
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
                other_map.relation_oid IS NOT NULL \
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
            RelationMap::CdcExclusion => bail!(
                "cdc-excluded-relation-missing: {id} maps {schema}.{table}, but the migration stream did not create that table"
            ),
        }
    };

    ensure!(
        !mapping.get::<bool, _>(3),
        CaptureChange {
            package: owner.clone(),
            model: id.parse()?,
        }
    );
    let mapped_package = mapping
        .try_get::<Option<String>, _>(0)?
        .map(wamn_package::PackageName::try_from)
        .transpose()
        .context("decode mapped package_id")?;
    let mapped_id = mapping.get::<Option<&str>, _>(1);
    let mapped_table = mapping.get::<Option<&str>, _>(2);
    if let (Some(mapped_package), Some(mapped_id)) = (&mapped_package, mapped_id) {
        if mapped_package != owner || mapped_id != id {
            if matches!(map, RelationMap::Entity) {
                bail!(EntityRebind {
                    table: format!("{schema}.{table}"),
                    current: format!("{mapped_package}/{mapped_id}"),
                    requested: format!("{owner}/{id}"),
                });
            }
            bail!(
                "package-cdc-exclusion-oid-rebind-refused: {schema}.{table} is already mapped to {mapped_package}/{mapped_id}; cannot rebind it to {owner}/{id}"
            );
        }
        if mapped_table == Some(table) {
            return Ok(());
        }
    }
    let (upsert_sql, label, refusal) = match map {
        RelationMap::Entity => (
            crate::capture_sql::upsert_entity_map_sql(schema),
            "entity map",
            "package-entity-map-write-refused",
        ),
        RelationMap::CdcExclusion => (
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
    Ok(())
}
