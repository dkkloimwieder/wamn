use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::Context as _;
use postgres_protocol::escape::escape_identifier;
use sqlx::{AssertSqlSafe, Connection as _};
use wamn_scalar::{SqlValueType, postgres_type};

use wamn_test_infrastructure::{containers::start_postgres, database::observer};

async fn installed_tables(
    reader: &mut sqlx::PgConnection,
) -> anyhow::Result<BTreeSet<(String, String)>> {
    let tables =
        sqlx::query_as("SELECT schemaname::text, tablename::text FROM pg_catalog.pg_tables")
            .fetch_all(reader)
            .await?;
    Ok(tables.into_iter().collect())
}

#[derive(sqlx::FromRow)]
struct Constraint {
    table_name: String,
    name: String,
    column_name: String,
    column_type: String,
    nullable: bool,
    column_count: i32,
    foreign_key: bool,
    target_schema: Option<String>,
    target_table: Option<String>,
    overlapping_checks: Vec<String>,
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_migration_enforces_its_foreign_keys_and_checks() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let database = server.create_database("inventory_schema").await?;
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/wamn_inventory");
    let authored = crate::build::prepare_source(&package)?;
    let expected = authored
        .manifest()
        .models
        .values()
        .map(|model| (model.schema.as_str(), model.table.as_str()))
        .collect::<BTreeSet<_>>();
    assert_eq!(expected.len(), 19);
    let schemas: Vec<_> = expected
        .iter()
        .map(|&(schema, _)| schema)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let source = tempfile::tempdir()?;
    let migrations = source.path().join("migrations");
    fs::create_dir(&migrations)?;
    // The authored constraints must refuse writes even without generated stamp triggers.
    for entry in fs::read_dir(package.join("migrations"))? {
        let entry = entry?;
        fs::copy(entry.path(), migrations.join(entry.file_name()))?;
    }
    // Install the platform tables before recording the baseline.
    super::migrate(database.as_str(), &[], &[], &[]).await?;
    let mut reader = observer(&server, "inventory_schema").await?;
    let baseline = installed_tables(&mut reader).await?;
    super::migrate(database.as_str(), &schemas, &[source.path()], &[]).await?;
    let tables = installed_tables(&mut reader).await?;
    let bookkeeping = super::verification_migration_table(0);
    let installed = tables
        .difference(&baseline)
        .filter(|(schema, table)| schema != &schemas[0] || table != &bookkeeping)
        .map(|(schema, table)| (schema.as_str(), table.as_str()))
        .collect::<BTreeSet<_>>();
    assert_eq!(installed, expected);
    // Defaults and view rules belong to their relations through automatic or internal dependencies.
    let external_dependencies: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE owned(classid, objid) AS (
             SELECT 'pg_namespace'::regclass::oid, 'inv'::regnamespace::oid
             UNION
             SELECT d.classid, d.objid FROM pg_catalog.pg_depend AS d
             JOIN owned ON (d.refclassid, d.refobjid) = (owned.classid, owned.objid)
             WHERE owned.classid = 'pg_namespace'::regclass OR d.deptype IN ('a', 'i')
         )
         SELECT DISTINCT format('%s -> %s', source.identity, target.identity)
         FROM owned
         JOIN pg_catalog.pg_depend AS d ON (d.classid, d.objid) = (owned.classid, owned.objid)
         CROSS JOIN LATERAL pg_catalog.pg_identify_object(d.classid, d.objid, d.objsubid) AS source
         CROSS JOIN LATERAL pg_catalog.pg_identify_object(d.refclassid, d.refobjid, d.refobjsubid) AS target
         WHERE NOT EXISTS (
             SELECT FROM owned WHERE (classid, objid) = (d.refclassid, d.refobjid)
         )
         AND COALESCE(target.schema, CASE WHEN target.type = 'schema' THEN target.name END)
             NOT IN ('inv', 'pg_catalog', 'information_schema')
         AND NOT EXISTS (
             SELECT FROM pg_catalog.pg_constraint AS fk
             WHERE d.classid = 'pg_constraint'::regclass AND fk.oid = d.objid
               AND fk.contype = 'f' AND fk.confrelid = 'platform.\"user\"'::regclass
               AND d.refclassid = 'pg_class'::regclass AND d.refobjid IN (fk.confrelid, fk.conindid)
         )",
    )
    .fetch_all(&mut reader)
    .await?;
    assert!(
        external_dependencies.is_empty(),
        "unexpected schema dependencies: {external_dependencies:?}"
    );
    let constraints: Vec<Constraint> = sqlx::query_as(
        "SELECT source.relname::text AS table_name, c.conname::text AS name,
                COALESCE(a.attname::text, '') AS column_name,
                COALESCE(t.typname::text, '') AS column_type,
                COALESCE(NOT a.attnotnull, false) AS nullable,
                COALESCE(cardinality(c.conkey), 0) AS column_count,
                c.contype = 'f' AS foreign_key, target_schema.nspname::text AS target_schema,
                target.relname::text AS target_table,
                ARRAY(SELECT other.conname::text FROM pg_catalog.pg_constraint AS other
                       WHERE c.contype = 'f' AND other.conrelid = c.conrelid
                         AND other.contype = 'c' AND a.attnum = ANY(other.conkey)) AS overlapping_checks
           FROM pg_catalog.pg_constraint AS c
           JOIN pg_catalog.pg_class AS source ON source.oid = c.conrelid
           LEFT JOIN LATERAL (
               SELECT attr.* FROM unnest(c.conkey) WITH ORDINALITY AS key(attnum, position)
               JOIN pg_catalog.pg_attribute AS attr
                 ON attr.attrelid = c.conrelid AND attr.attnum = key.attnum
               ORDER BY (attr.atttypid = 'boolean'::regtype), key.position LIMIT 1
           ) AS a ON true
           LEFT JOIN pg_catalog.pg_type AS t ON t.oid = a.atttypid
           LEFT JOIN pg_catalog.pg_class AS target ON target.oid = c.confrelid
           LEFT JOIN pg_catalog.pg_namespace AS target_schema ON target_schema.oid = target.relnamespace
          WHERE source.relnamespace = 'inv'::regnamespace AND c.contype IN ('f', 'c')",
    )
    .fetch_all(&mut reader)
    .await?;
    let stamp_columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text FROM information_schema.columns
         WHERE table_schema = 'inv' AND column_name IN ('created_by', 'updated_by')",
    )
    .fetch_all(&mut reader)
    .await?;
    for (table, column) in stamp_columns {
        assert!(
            constraints.iter().any(|constraint| {
                constraint.table_name == table
                    && constraint.column_name == column
                    && constraint.target_schema.as_deref() == Some("platform")
                    && constraint.target_table.as_deref() == Some("user")
            }),
            "missing platform user reference on {table}.{column}"
        );
    }

    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    sqlx::raw_sql(include_str!("../support/inventory_rows.sql"))
        .execute(&mut writer)
        .await?;
    let error = sqlx::query(
        "INSERT INTO inv.unit_of_measure
             (uom_type_id, code, name, base, conversion_rate, created_at, created_by, updated_at, updated_by)
         SELECT uom_type_id, 'second-base', name, true, 1, created_at, created_by, updated_at, updated_by
         FROM inv.unit_of_measure WHERE base",
    )
    .execute(&mut writer)
    .await
    .expect_err("a second base unit for the same type must be refused");
    let refusal = error.as_database_error().context("expected a PostgreSQL refusal")?;
    assert_eq!(refusal.code().as_deref(), Some("23505"));
    assert_eq!(refusal.constraint(), Some("unit_of_measure_uom_type_id_idx"));

    for constraint in constraints {
        let column_type = postgres_type(&constraint.column_type);
        let (values, code): (&[&str], _) = if constraint.foreign_key {
            match (
                constraint.target_schema.as_deref(),
                constraint.target_table.as_deref(),
            ) {
                (Some("platform"), Some("user")) => (),
                (Some(schema), Some(table)) if installed.contains(&(schema, table)) => (),
                target => panic!(
                    "unexpected reference to {target:?} from {}",
                    constraint.name
                ),
            }
            let values: &[&str] = match (column_type, constraint.column_count) {
                (Some(SqlValueType::Int32), 1) => &["-3"],
                (Some(SqlValueType::Int32), 2) => &["-2"],
                (Some(SqlValueType::Uuid), 1) => &["'00000000-0000-0000-0000-000000000000'"],
                (Some(SqlValueType::Text), 1) => &["'missing'"],
                _ => panic!("no invalid reference for {}", constraint.name),
            };
            (values, "23503")
        } else {
            let values: &[&str] = match (column_type, constraint.column_count, constraint.nullable)
            {
                (Some(SqlValueType::Numeric), 2, _) => &["2"],
                (Some(SqlValueType::Numeric), 1, _) => &["'Infinity'", "-1", "'NaN'"],
                (Some(SqlValueType::Text), 1, true) => &["id"],
                (Some(SqlValueType::Text), 1, false) => &["' '"],
                (Some(SqlValueType::Boolean), 1, _) => &["true"],
                _ => panic!("no invalid value for {}", constraint.name),
            };
            (values, "23514")
        };

        let table = escape_identifier(&constraint.table_name);
        let column = escape_identifier(&constraint.column_name);
        for value in values {
            let mut write = writer.begin().await?;
            // The null-parent check would mask the parent foreign key. Restore it on rollback.
            for overlapping in &constraint.overlapping_checks {
                let check = escape_identifier(overlapping);
                sqlx::raw_sql(AssertSqlSafe(format!(
                    "ALTER TABLE inv.{table} DROP CONSTRAINT {check}"
                )))
                .execute(&mut *write)
                .await?;
            }
            let result = sqlx::query(AssertSqlSafe(format!(
                "UPDATE inv.{table} SET {column} = {value}"
            )))
            .execute(&mut *write)
            .await;
            write.rollback().await?;
            let error = match result {
                Err(error) => error,
                Ok(result) => panic!(
                    "{} accepted {value} ({} rows affected)",
                    constraint.name,
                    result.rows_affected()
                ),
            };
            let refusal = error.as_database_error().with_context(|| {
                format!(
                    "expected PostgreSQL to refuse {value} for {}",
                    constraint.name
                )
            })?;
            assert_eq!(
                refusal.code().as_deref(),
                Some(code),
                "{} for {value}",
                constraint.name
            );
            assert_eq!(
                refusal.constraint(),
                Some(constraint.name.as_str()),
                "{value}"
            );
        }
    }
    Ok(())
}
