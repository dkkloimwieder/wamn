use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use pg_query::{NodeEnum, NodeRef, ParserOptions, protobuf};
use postgres_protocol::escape::escape_identifier;
use serde_json::{Map, Value, json};
use sqlx::types::Uuid;
use sqlx::types::chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, Connection as _, PgConnection, Row as _};
use wamn_package::OperationType;
use wamn_package::manifest::CrudAction;
use wamn_scalar::{SqlValueType, postgres_type};
use wamn_test_infrastructure::{
    containers::{Postgres, start_postgres},
    database::observer,
    identity,
};

use crate::build::{
    BuildRequest, DescribeMode, PreparedSource, default_output_root, generate_prepared, package_output,
    prepare_source,
};

const ITEM_STOCK_UNIT_TYPE_FK: &str = "item_uom_type_id_stock_uom_id_fkey";

fn inventory_package() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/apps/wamn_inventory")
}

fn inventory_generated_sql(path: &str) -> anyhow::Result<String> {
    let file = default_output_root(&inventory_package()).join("wamn_inventory").join(path);
    fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))
}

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
    drop_overlapping_constraints: Vec<String>,
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_migration_enforces_its_foreign_keys_and_checks() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let database = server.create_database("inventory_schema").await?;
    let workspace = tempfile::tempdir()?;
    let package = workspace.path().join("source");
    copy_inventory_source(&package)?;
    let authored = prepare_source(&package)?;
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
    // The authored constraints must refuse writes even without generated stamp triggers.
    let fixture = workspace.path().join("fixture");
    copy_migrations(&package, &fixture, "migrations")?;
    // Install the platform tables before recording the baseline.
    super::migrate(database.as_str(), &[], &[], &[]).await?;
    let mut reader = observer(&server, "inventory_schema").await?;
    let baseline = installed_tables(&mut reader).await?;
    super::migrate(database.as_str(), &schemas, &[&fixture], &[]).await?;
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
                ARRAY(
                    SELECT format('ALTER TABLE %I.%I DROP CONSTRAINT %I',
                                  owner_schema.nspname, owner.relname, other.conname)
                    FROM pg_catalog.pg_constraint AS other
                    JOIN pg_catalog.pg_class AS owner ON owner.oid = other.conrelid
                    JOIN pg_catalog.pg_namespace AS owner_schema
                      ON owner_schema.oid = owner.relnamespace
                    WHERE c.contype = 'f' AND other.oid <> c.oid
                      AND (
                          (other.conrelid = c.conrelid AND other.contype IN ('c', 'f')
                           AND a.attnum = ANY(other.conkey))
                          OR
                          (other.confrelid = c.conrelid AND other.contype = 'f'
                           AND a.attnum = ANY(other.confkey))
                      )
                ) AS drop_overlapping_constraints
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
         FROM inv.unit_of_measure WHERE base AND code = 'a1'",
    )
    .execute(&mut writer)
    .await
    .expect_err("a second base unit for the same type must be refused");
    let refusal = error.as_database_error().context("expected a PostgreSQL refusal")?;
    assert_eq!(refusal.code().as_deref(), Some("23505"));
    assert_eq!(refusal.constraint(), Some("unit_of_measure_uom_type_id_idx"));

    for constraint in constraints {
        if constraint.name == ITEM_STOCK_UNIT_TYPE_FK {
            // The generated create test exercises this reference with two valid keys.
            continue;
        }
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
            // Isolate this foreign key and restore the other constraints on rollback.
            for drop_constraint in &constraint.drop_overlapping_constraints {
                sqlx::raw_sql(AssertSqlSafe(drop_constraint.as_str()))
                    .execute(&mut *write)
                    .await?;
            }
            let result = sqlx::query(AssertSqlSafe(format!(
                "UPDATE inv.{table} SET {column} = {value}
                 WHERE id = (SELECT id FROM inv.{table} ORDER BY id LIMIT 1)"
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

fn seed_literals(
    columns: &[protobuf::Node],
    expressions: &[&protobuf::Node],
) -> anyhow::Result<Map<String, Value>> {
    anyhow::ensure!(columns.len() == expressions.len(), "seed row has the wrong width");
    let mut values = Map::new();
    for (column, expression) in columns.iter().zip(expressions) {
        let Some(NodeEnum::ResTarget(column)) = &column.node else {
            anyhow::bail!("seed INSERT needs named columns");
        };
        let value = match &expression.node {
            Some(NodeEnum::AConst(value)) => value,
            // The unit relationship and audit stamps are checked after the literal values.
            Some(NodeEnum::ColumnRef(_)) => continue,
            _ => anyhow::bail!("unsupported seed expression for {}", column.name),
        };
        use protobuf::a_const::Val;
        let value = match &value.val {
            Some(Val::Sval(value)) => Value::from(value.sval.as_str()),
            Some(Val::Ival(value)) => Value::from(value.ival),
            Some(Val::Boolval(value)) => Value::from(value.boolval),
            None if value.isnull => Value::Null,
            _ => anyhow::bail!("unsupported seed literal for {}", column.name),
        };
        values.insert(column.name.clone(), value);
    }
    Ok(values)
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_migration_seeds_reference_data() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let database = server.create_database("inventory_seeds").await?;
    let workspace = tempfile::tempdir()?;
    let package = workspace.path().join("source");
    copy_inventory_source(&package)?;
    let authored = prepare_source(&package)?;
    let mut seeds = BTreeMap::<_, Vec<_>>::new();
    for migration in super::migration_directory(&package.join("migrations")).await? {
        if !migration.up {
            continue;
        }
        let parsed = pg_query::parse(&migration.sql, ParserOptions::DEFAULT)?;
        for (node, _, _, _) in parsed.protobuf.nodes() {
            let NodeRef::InsertStmt(insert) = node else {
                continue;
            };
            let relation = insert.relation.as_ref().context("seed INSERT needs a table")?;
            let Some(NodeEnum::SelectStmt(select)) =
                insert.select_stmt.as_ref().and_then(|node| node.node.as_ref())
            else {
                anyhow::bail!("seed INSERT needs VALUES or SELECT");
            };
            let rows = seeds
                .entry((relation.schemaname.clone(), relation.relname.clone()))
                .or_default();
            if select.values_lists.is_empty() {
                let expressions = select
                    .target_list
                    .iter()
                    .map(|target| match &target.node {
                        Some(NodeEnum::ResTarget(target)) => {
                            target.val.as_deref().context("missing seed SELECT expression")
                        }
                        _ => anyhow::bail!("missing seed SELECT target"),
                    })
                    .collect::<anyhow::Result<Vec<_>>>()?;
                rows.push(seed_literals(&insert.cols, &expressions)?);
            } else {
                for row in &select.values_lists {
                    let Some(NodeEnum::List(row)) = &row.node else {
                        anyhow::bail!("missing seed VALUES row");
                    };
                    rows.push(seed_literals(&insert.cols, &row.items.iter().collect::<Vec<_>>())?);
                }
            }
        }
    }
    super::migrate(database.as_str(), &["inv".into()], &[&package], &[]).await?;
    let mut reader = observer(&server, "inventory_seeds").await?;

    for (name, model) in &authored.manifest().models {
        let relation = format!(
            "{}.{}",
            escape_identifier(model.schema.as_str()),
            escape_identifier(model.table.as_str())
        );
        let expected = seeds
            .remove(&(model.schema.to_string(), model.table.to_string()))
            .unwrap_or_default();
        let installed: Vec<Value> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT to_jsonb(seed) FROM {relation} AS seed"
        )))
        .fetch_all(&mut reader)
        .await?;
        assert_eq!(installed.len(), expected.len(), "{name} seed count");
        for row in expected {
            let code = row.get("code").context("seed row needs a code")?;
            let actual = installed
                .iter()
                .find(|candidate| candidate.get("code") == Some(code))
                .with_context(|| format!("missing {name} seed {code}"))?;
            for (field, value) in row {
                assert_eq!(actual.get(&field), Some(&value), "{name} seed field {field}");
            }
        }
    }
    assert!(seeds.is_empty(), "seed rows belong to undeclared models");

    let mut admin = wamn_postgres::connect(database.as_str()).await?;
    let principal: Uuid = sqlx::query_scalar("SELECT wamn_authority.platform_principal($1)")
        .bind(wamn_identity_protocol::PlatformComponent::ApplyPackage.principal_name())
        .fetch_one(&mut admin)
        .await?;
    let valid_unit: bool = sqlx::query_scalar(
        "SELECT family.code = 'quantity' AND unit.active
                AND uuid_extract_version(unit.id) = 7 AND uuid_extract_version(family.id) = 7
                AND unit.created_at = unit.updated_at AND family.created_at = family.updated_at
                AND unit.created_by = $1 AND unit.updated_by = $1
                AND family.created_by = $1 AND family.updated_by = $1
         FROM inv.unit_of_measure AS unit
         JOIN inv.unit_of_measure_type AS family ON family.id = unit.uom_type_id
         WHERE unit.code = 'EA'",
    )
    .bind(principal)
    .fetch_one(&mut reader)
    .await?;
    assert!(
        valid_unit,
        "EA must carry its quantity family and migration stamps"
    );
    Ok(())
}

fn copy_migrations(source: &Path, destination: &Path, directory: &str) -> anyhow::Result<()> {
    let target = destination.join(directory);
    fs::create_dir_all(&target)?;
    for entry in fs::read_dir(source.join(directory))? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "sql")
            && entry.file_type()?.is_file()
        {
            fs::copy(path, target.join(entry.file_name()))?;
        }
    }
    Ok(())
}

fn copy_inventory_source(destination: &Path) -> anyhow::Result<()> {
    let source = inventory_package();
    for path in ["wamn.k", "component/wit", "query", "command"] {
        let target = destination.join(path);
        fs::create_dir_all(target.parent().context("generation input needs a directory")?)?;
        copy_source_entry(&source.join(path), &target)?;
    }
    for directory in ["migrations", "history"] {
        copy_migrations(&source, destination, directory)?;
    }
    Ok(())
}

fn copy_source_entry(source: &Path, destination: &Path) -> anyhow::Result<()> {
    let file_type = source.symlink_metadata()?.file_type();
    if file_type.is_dir() {
        fs::create_dir_all(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_source_entry(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else {
        anyhow::ensure!(file_type.is_file(), "{} must be a regular file", source.display());
        fs::copy(source, destination)?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_item_create_refuses_stock_unit_of_another_type() -> anyhow::Result<()> {
    let create = inventory_generated_sql("sql/item/create.sql")?;
    let server = start_postgres().await?;
    let database = server.create_database("inventory_stock_units").await?;
    let package = tempfile::tempdir()?;
    copy_inventory_source(package.path())?;
    super::migrate(database.as_str(), &["inv".into()], &[package.path()], &[]).await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let item_unit_type: Uuid = sqlx::query_scalar(
        "INSERT INTO inv.unit_of_measure_type (code, name) VALUES ('weight', 'Weight') RETURNING id",
    )
    .fetch_one(&mut writer)
    .await?;
    let mut reader = observer(&server, "inventory_stock_units").await?;
    let (stock_unit, item_type, item_status): (Uuid, i32, i32) = sqlx::query_as(
        "SELECT unit.id, item_type.id, item_status.id
           FROM inv.unit_of_measure AS unit
          CROSS JOIN inv.item_type AS item_type
          CROSS JOIN inv.item_status AS item_status
          WHERE unit.code = 'EA' AND item_type.code = 'inventory' AND item_status.code = 'active'",
    )
    .fetch_one(&mut reader)
    .await?;
    let error = sqlx::query(AssertSqlSafe(create))
        .bind(Uuid::new_v4())
        .bind("A2-WEIGHT")
        .bind("Test item")
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(None::<f64>)
        .bind(None::<Uuid>)
        .bind(item_unit_type)
        .bind(stock_unit)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(item_type)
        .bind(item_status)
        .fetch_one(&mut writer)
        .await
        .expect_err("item.create must refuse a stock unit of another type");
    let refusal = error.as_database_error().context("expected a PostgreSQL refusal")?;
    assert_eq!(refusal.code().as_deref(), Some("23503"));
    assert_eq!(refusal.constraint(), Some(ITEM_STOCK_UNIT_TYPE_FK));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_current_rejects_unknown_cursor() -> anyhow::Result<()> {
    let validate = inventory_generated_sql("query/inventory/current/validate_cursor.sql")?;
    let server = start_postgres().await?;
    let database = server.create_database("inventory_cursors").await?;
    let fixture = tempfile::tempdir()?;
    copy_migrations(&inventory_package(), fixture.path(), "migrations")?;
    super::migrate(database.as_str(), &["inv".into()], &[fixture.path()], &[]).await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    sqlx::raw_sql(include_str!("../support/inventory_rows.sql"))
        .execute(&mut writer)
        .await?;
    let mut reader = observer(&server, "inventory_cursors").await?;
    for (cursor, expected) in [("A1-inventory", None), ("missing", Some("cursor"))] {
        let invalid_field: Option<String> = sqlx::query_scalar(AssertSqlSafe(validate.as_str()))
            .bind(cursor)
            .fetch_one(&mut reader)
            .await?;
        assert_eq!(invalid_field.as_deref(), expected);
    }
    Ok(())
}

struct PostingStock {
    id: String,
    row_version: i32,
}

impl PostingStock {
    fn line(&self, field: &str, target: &Value) -> Value {
        json!({"inventory_id": self.id, "expected_row_version": self.row_version, field: target})
    }
}

struct PostingFixture {
    stock: [PostingStock; 2],
    destinations: [Uuid; 2],
    usable_status: i32,
    reason: i32,
    unknown_reason: i32,
}

impl PostingFixture {
    fn operations(&self) -> [(&'static str, &'static str, Value); 3] {
        [
            ("adjust", "target_quantity", json!("3")),
            ("move", "dst_location_id", json!(self.destinations[0])),
            ("status_change", "dst_status_id", json!(self.usable_status)),
        ]
    }
}

async fn posting_fixture(
    server: &Postgres,
    name: &str,
) -> anyhow::Result<(url::Url, PostingFixture, PgConnection)> {
    let database = server.create_database(name).await?;
    let fixture = tempfile::tempdir()?;
    copy_migrations(&inventory_package(), fixture.path(), "migrations")?;
    super::migrate(database.as_str(), &["inv".into()], &[fixture.path()], &[]).await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let (fixture, reader) = seed_posting_fixture(server, name, &mut writer).await?;
    Ok((database, fixture, reader))
}

async fn seed_posting_fixture(
    server: &Postgres,
    name: &str,
    writer: &mut PgConnection,
) -> anyhow::Result<(PostingFixture, PgConnection)> {
    sqlx::raw_sql(include_str!("../support/inventory_rows.sql"))
        .execute(&mut *writer)
        .await?;
    sqlx::raw_sql(
        "UPDATE inv.inventory_status
         SET adjust = true, move = true, status_change = true, split = true, merge = true
         WHERE code = 'a1';
         UPDATE inv.inventory SET quantity = 2;
         INSERT INTO inv.inventory (id, item_id, item_revision_id, quantity, uom_id, location_id,
                                    type_id, status_id, created_at, created_by, updated_at, updated_by)
         SELECT 'A4-inventory', item_id, item_revision_id, quantity, uom_id, location_id,
                type_id, status_id, created_at, created_by, updated_at, updated_by
         FROM inv.inventory",
    )
    .execute(&mut *writer)
    .await?;
    sqlx::query(
        "INSERT INTO inv.location (facility_id, number, type_id, status_id,
                                   created_at, created_by, updated_at, updated_by)
         SELECT source.facility_id, target.number, source.type_id, status.id,
                source.created_at, source.created_by, source.updated_at, source.updated_by
         FROM inv.location AS source
         CROSS JOIN (VALUES ('A4'), ('A5')) AS target(number)
         CROSS JOIN inv.location_status AS status
         WHERE status.code = 'active'",
    )
    .execute(&mut *writer)
    .await?;

    let mut reader = observer(server, name).await?;
    let stock: Vec<(String, i32)> =
        sqlx::query_as("SELECT id, row_version FROM inv.inventory ORDER BY id")
            .fetch_all(&mut reader)
            .await?;
    let [lower, higher]: [(String, i32); 2] =
        stock.try_into().ok().context("two posting test identities")?;
    let stock = [lower, higher].map(|(id, row_version)| PostingStock { id, row_version });
    let destinations: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM inv.location WHERE number IN ('A4', 'A5') ORDER BY id")
            .fetch_all(&mut reader)
            .await?;
    let destinations = destinations.try_into().ok().context("two posting test destinations")?;
    let (usable_status, reason, unknown_reason) = sqlx::query_as(
        "SELECT status.id, reason.id, (SELECT max(id) + 1 FROM inv.inv_trx_reason)
         FROM inv.inventory_status AS status
         CROSS JOIN inv.inv_trx_reason AS reason
         WHERE status.code = 'defective' AND reason.code = 'correction'",
    )
    .fetch_one(&mut reader)
    .await?;
    Ok((
        PostingFixture {
            stock,
            destinations,
            usable_status,
            reason,
            unknown_reason,
        },
        reader,
    ))
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_history_pages_across_transactions_with_equal_timestamps() -> anyhow::Result<()> {
    let history = inventory_generated_sql("query/inventory/history/history.sql")?;
    let server = start_postgres().await?;
    let (database, fixture, mut reader) = posting_fixture(&server, "inventory_history_ties").await?;
    let stock = &fixture.stock[1].id;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    sqlx::query(
        "WITH headers AS (
             INSERT INTO inv.inv_trx (id, number, occurred_at, created_at, created_by, updated_at, updated_by)
             SELECT ('00000000-0000-7000-9000-' || lpad(ordinal::text, 12, '0'))::uuid,
                    'history-tie-' || ordinal, stock.created_at, stock.created_at,
                    stock.created_by, stock.updated_at, stock.updated_by
             FROM inv.inventory AS stock
             CROSS JOIN generate_series(1, 102) AS fixture(ordinal)
             WHERE stock.id = $1
             RETURNING id, created_at, created_by, updated_at, updated_by
         )
         INSERT INTO inv.inv_trx_line (inv_trx_id, line_number, inventory_id, type_id,
                                       src_quantity, dst_quantity, created_at, created_by, updated_at, updated_by)
         SELECT header.id, 1, $1::text, action.id, 2, 3,
                header.created_at, header.created_by, header.updated_at, header.updated_by
         FROM headers AS header
         JOIN inv.inv_trx_line_type AS action ON action.code = 'adjust'
         ORDER BY header.id DESC",
    )
    .bind(stock)
    .execute(&mut writer)
    .await?;

    let expected: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM inv.inv_trx_line WHERE inventory_id = $1 ORDER BY inv_trx_id",
    )
    .bind(stock)
    .fetch_all(&mut reader)
    .await?;
    assert_eq!(expected.len(), 102);
    let history_page = |cursor: Option<Uuid>, before: bool| {
        sqlx::query(AssertSqlSafe(history.as_str()))
            .bind(stock)
            .bind(cursor.map(|id| id.to_string()))
            .bind(before)
    };
    let effect_ids = |rows: Vec<sqlx::postgres::PgRow>| {
        rows.iter()
            .map(|row| row.try_get::<Uuid, _>("id!"))
            .collect::<Result<Vec<_>, _>>()
    };
    for before in [false, true] {
        let first = effect_ids(history_page(None, before).fetch_all(&mut reader).await?)?;
        assert_eq!(first.len(), 100);
        let cursor = if before { first.first() } else { first.last() }.copied();
        let second = effect_ids(history_page(cursor, before).fetch_all(&mut reader).await?)?;
        let (earlier, later) = if before { (second, first) } else { (first, second) };
        assert!(earlier.into_iter().chain(later).eq(expected.iter().copied()));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_trace_limits_only_edges_in_the_requested_direction() -> anyhow::Result<()> {
    let neighbors = inventory_generated_sql("query/inventory/trace/neighbors.sql")?;
    let server = start_postgres().await?;
    let (database, fixture, mut reader) = posting_fixture(&server, "inventory_trace_direction").await?;
    let [destination, descendant] = &fixture.stock;
    const STEP_LIMIT: i32 = 128;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let sources: Vec<String> = sqlx::query_scalar(
        "INSERT INTO inv.inventory
             (id, item_id, quantity, uom_id, location_id, type_id, status_id,
              created_at, created_by, updated_at, updated_by)
         SELECT 'merge-source-' || ordinal, stock.item_id, 0, stock.uom_id, stock.location_id,
                stock.type_id, stock.status_id, stock.created_at, stock.created_by, stock.updated_at, stock.updated_by
         FROM inv.inventory AS stock
         CROSS JOIN generate_series(1, $1::integer) AS fixture(ordinal)
         WHERE stock.id = $2
         RETURNING id",
    )
    .bind(STEP_LIMIT + 1)
    .bind(&descendant.id)
    .fetch_all(&mut writer)
    .await?;
    sqlx::query(
        "WITH headers AS (
             INSERT INTO inv.inv_trx (number, occurred_at, created_at, created_by, updated_at, updated_by)
             SELECT id, created_at, created_at, created_by, updated_at, updated_by
             FROM inv.inventory WHERE id = ANY($1::text[])
             RETURNING id, number, created_at, created_by, updated_at, updated_by
         )
         INSERT INTO inv.inv_trx_line (inv_trx_id, line_number, inventory_id, type_id, ref,
                                       src_quantity, dst_quantity, created_at, created_by, updated_at, updated_by)
         SELECT header.id, line.number, line.inventory_id, action.id, '1',
                line.src_quantity, line.dst_quantity, header.created_at, header.created_by, header.updated_at, header.updated_by
         FROM headers AS header
         CROSS JOIN LATERAL (VALUES (1, header.number, 2, 0), (2, $2::text, 2, 4))
             AS line(number, inventory_id, src_quantity, dst_quantity)
         JOIN inv.inv_trx_line_type AS action ON action.code = 'merge'",
    )
    .bind(&sources[..])
    .bind(&destination.id)
    .execute(&mut writer)
    .await?;

    let insert_split = "WITH header AS (
             INSERT INTO inv.inv_trx (number, occurred_at, created_at, created_by, updated_at, updated_by)
             SELECT $3::text, clock_timestamp(), created_at, created_by, updated_at, updated_by
             FROM inv.inventory WHERE id = $1
             RETURNING id, created_at, created_by, updated_at, updated_by
         ), effects AS (
             INSERT INTO inv.inv_trx_line (inv_trx_id, line_number, inventory_id, type_id, ref,
                                           src_quantity, dst_quantity, created_at, created_by, updated_at, updated_by)
             SELECT header.id, line.number, line.inventory_id, action.id, '1',
                    line.src_quantity, line.dst_quantity, header.created_at, header.created_by,
                    header.updated_at, header.updated_by
             FROM header
             CROSS JOIN (VALUES (1, $1::text, 4, 2), (2, $2::text, 0, 2))
                 AS line(number, inventory_id, src_quantity, dst_quantity)
             JOIN inv.inv_trx_line_type AS action ON action.code = 'split'
         )
         SELECT header.id FROM header";
    let split_id: Uuid = sqlx::query_scalar(insert_split)
    .bind(&destination.id)
    .bind(&descendant.id)
    .bind("later-split")
    .fetch_one(&mut writer)
    .await?;
    let [source_effect, destination_effect]: [Uuid; 2] = sqlx::query_scalar(
        "SELECT id FROM inv.inv_trx_line WHERE inv_trx_id = $1 ORDER BY line_number",
    )
    .bind(split_id)
    .fetch_all(&mut reader)
    .await?
    .try_into()
    .expect("the split records two effects");
    let outgoing = (source_effect, destination_effect, descendant.id.clone(), true);
    let forward: Vec<(Uuid, Uuid, String, bool)> =
        sqlx::query_as(AssertSqlSafe(neighbors.as_str()))
        .bind(&destination.id)
        .bind("forward")
        .bind(STEP_LIMIT)
        .bind(json!([]))
        .fetch_all(&mut reader)
        .await?;
    assert_eq!(forward.as_slice(), std::slice::from_ref(&outgoing));
    let descendant_forward: Vec<(Uuid, Uuid, String, bool)> =
        sqlx::query_as(AssertSqlSafe(neighbors.as_str()))
        .bind(&descendant.id)
        .bind("forward")
        .bind(STEP_LIMIT)
        .bind(json!([]))
        .fetch_all(&mut reader)
        .await?;
    assert!(descendant_forward.is_empty());

    let source_ids: BTreeSet<_> = sources.iter().map(String::as_str).collect();
    for (direction, limit, expected_incoming) in [
        ("backward", STEP_LIMIT, source_ids.len()),
        ("backward", 1, 2),
        ("between", STEP_LIMIT + 2, source_ids.len()),
    ] {
        let adjacent: Vec<(Uuid, Uuid, String, bool)> =
            sqlx::query_as(AssertSqlSafe(neighbors.as_str()))
            .bind(&destination.id)
            .bind(direction)
            .bind(limit)
            .bind(json!([]))
            .fetch_all(&mut reader)
            .await?;
        let outgoing_rows: Vec<_> = adjacent.iter().filter(|row| row.3).collect();
        if direction == "between" {
            assert_eq!(outgoing_rows, [&outgoing]);
        } else {
            assert!(outgoing_rows.is_empty());
            assert_eq!(adjacent.len(), usize::try_from(limit)? + 1);
        }
        let identities: Vec<_> = adjacent.iter()
            .filter(|row| !row.3)
            .map(|row| row.2.as_str())
            .collect();
        assert_eq!(identities.len(), expected_incoming);
        let distinct: BTreeSet<_> = identities.iter().copied().collect();
        assert_eq!(distinct.len(), identities.len());
        assert!(distinct.is_subset(&source_ids));
        if direction == "between" {
            for (all_known, expected) in [
                (false, std::slice::from_ref(&outgoing)),
                (true, &[][..]),
            ] {
                let known: Vec<_> = adjacent.iter()
                    .filter(|row| all_known || !row.3)
                    .map(|(own, other, ..)| json!({
                        "own_effect_id": own,
                        "other_effect_id": other,
                    }))
                    .collect();
                let remaining: Vec<(Uuid, Uuid, String, bool)> =
                    sqlx::query_as(AssertSqlSafe(neighbors.as_str()))
                        .bind(&destination.id)
                        .bind(direction)
                        .bind(STEP_LIMIT)
                        .bind(json!(known))
                        .fetch_all(&mut reader)
                        .await?;
                assert_eq!(remaining, expected);
            }
        }
    }

    let (mirror, children) = sources.split_first().context("a source for the backward step")?;
    sqlx::query(
        "WITH headers AS (
             INSERT INTO inv.inv_trx (number, occurred_at, created_at, created_by, updated_at, updated_by)
             SELECT 'mirror-split-' || id, created_at, created_at, created_by, updated_at, updated_by
             FROM inv.inventory WHERE id = ANY($1::text[])
             RETURNING id, number, created_at, created_by, updated_at, updated_by
         )
         INSERT INTO inv.inv_trx_line (inv_trx_id, line_number, inventory_id, type_id, ref,
                                       src_quantity, dst_quantity, created_at, created_by, updated_at, updated_by)
         SELECT header.id, line.number, line.inventory_id, action.id, '1',
                line.src_quantity, line.dst_quantity, header.created_at, header.created_by, header.updated_at, header.updated_by
         FROM headers AS header
         JOIN inv.inventory AS child ON header.number = 'mirror-split-' || child.id
         CROSS JOIN LATERAL (VALUES (1, $2::text, 4, 2), (2, child.id, 0, 2))
             AS line(number, inventory_id, src_quantity, dst_quantity)
         JOIN inv.inv_trx_line_type AS action ON action.code = 'split'",
    )
    .bind(children)
    .bind(mirror)
    .execute(&mut writer)
    .await?;
    let incoming_id: Uuid = sqlx::query_scalar(insert_split)
        .bind(&descendant.id)
        .bind(mirror)
        .bind("mirror-incoming-split")
        .fetch_one(&mut writer)
        .await?;
    let [incoming_source, incoming_destination]: [Uuid; 2] = sqlx::query_scalar(
        "SELECT id FROM inv.inv_trx_line WHERE inv_trx_id = $1 ORDER BY line_number",
    )
    .bind(incoming_id)
    .fetch_all(&mut reader)
    .await?
    .try_into()
    .expect("the incoming split records two effects");
    let earlier_outgoing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM inv.inv_trx_line
         WHERE inventory_id = $1 AND ref = '1' AND id < $2 AND dst_quantity < src_quantity",
    )
    .bind(mirror)
    .bind(incoming_destination)
    .fetch_one(&mut reader)
    .await?;
    assert!(earlier_outgoing > i64::from(STEP_LIMIT));
    let backward: Vec<(Uuid, Uuid, String, bool)> = sqlx::query_as(AssertSqlSafe(neighbors.as_str()))
        .bind(mirror)
        .bind("backward")
        .bind(STEP_LIMIT)
        .bind(json!([]))
        .fetch_all(&mut reader)
        .await?;
    assert_eq!(backward, [(incoming_destination, incoming_source, descendant.id.clone(), false)]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_between_step_reads_all_split_and_merge_edges_across_pages() -> anyhow::Result<()> {
    const CHILDREN: i32 = 65;
    const STEP_ROWS: i32 = 128;
    let neighbors = inventory_generated_sql("query/inventory/trace/neighbors.sql")?;
    let server = start_postgres().await?;
    let (database, fixture, mut reader) = posting_fixture(&server, "inventory_trace_pages").await?;
    let source = &fixture.stock[0].id;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let children: Vec<String> = sqlx::query_scalar(
        "INSERT INTO inv.inventory
             (id, item_id, quantity, uom_id, location_id, type_id, status_id,
              created_at, created_by, updated_at, updated_by)
         SELECT 'split-child-' || ordinal, stock.item_id, 0, stock.uom_id, stock.location_id,
                stock.type_id, stock.status_id, stock.created_at, stock.created_by,
                stock.updated_at, stock.updated_by
         FROM inv.inventory AS stock
         CROSS JOIN generate_series(1, $2::integer) AS fixture(ordinal)
         WHERE stock.id = $1
         RETURNING id",
    )
    .bind(source)
    .bind(CHILDREN)
    .fetch_all(&mut writer)
    .await?;
    sqlx::query(
        "WITH events AS (
             SELECT child.inventory_id, child.ordinal, action.code, action.outgoing,
                    action.code || ':' || child.inventory_id AS number
             FROM unnest($1::text[]) WITH ORDINALITY AS child(inventory_id, ordinal)
             CROSS JOIN (VALUES ('split', true), ('merge', false)) AS action(code, outgoing)
         ), headers AS (
             INSERT INTO inv.inv_trx (number, occurred_at, created_at, created_by, updated_at, updated_by)
             SELECT event.number,
                    stock.created_at + (event.ordinal * 2 + (NOT event.outgoing)::integer) * interval '1 second',
                    stock.created_at, stock.created_by, stock.updated_at, stock.updated_by
             FROM events AS event CROSS JOIN inv.inventory AS stock WHERE stock.id = $2
             RETURNING id, number, created_at, created_by, updated_at, updated_by
         )
         INSERT INTO inv.inv_trx_line (inv_trx_id, line_number, inventory_id, type_id, ref,
                                       src_quantity, dst_quantity, created_at, created_by, updated_at, updated_by)
         SELECT header.id, line.number, line.inventory_id, action.id, '1', line.src_quantity,
                line.dst_quantity, header.created_at, header.created_by, header.updated_at, header.updated_by
         FROM headers AS header
         JOIN events AS event ON event.number = header.number
         JOIN inv.inv_trx_line_type AS action ON action.code = event.code
         CROSS JOIN LATERAL (VALUES
             (CASE WHEN event.outgoing THEN 1 ELSE 2 END, $2::text,
              CASE WHEN event.outgoing THEN 2 ELSE 1 END, CASE WHEN event.outgoing THEN 1 ELSE 2 END),
             (CASE WHEN event.outgoing THEN 2 ELSE 1 END, event.inventory_id,
              CASE WHEN event.outgoing THEN 0 ELSE 1 END, CASE WHEN event.outgoing THEN 1 ELSE 0 END)
         ) AS line(number, inventory_id, src_quantity, dst_quantity)",
    )
    .bind(&children)
    .bind(source)
    .execute(&mut writer)
    .await?;

    let expected: Vec<(Uuid, Uuid, String, bool)> = sqlx::query_as(
        "SELECT own.id, child.id, child.inventory_id, own.line_number = 1
         FROM inv.inv_trx_line AS own JOIN inv.inv_trx_line AS child USING (inv_trx_id)
         WHERE own.inventory_id = $1 AND child.inventory_id = ANY($2::text[])",
    )
    .bind(source)
    .bind(&children)
    .fetch_all(&mut reader)
    .await?;
    assert_eq!(expected.len(), 2 * usize::try_from(CHILDREN)?);

    let page = |known: Value| {
        sqlx::query_as::<_, (Uuid, Uuid, String, bool)>(AssertSqlSafe(neighbors.as_str()))
            .bind(source)
            .bind("between")
            .bind(STEP_ROWS)
            .bind(known)
    };
    let mut first = page(json!([])).fetch_all(&mut reader).await?;
    assert_eq!(first.len(), usize::try_from(STEP_ROWS)? + 1);
    first.pop();
    let known: Vec<_> = first.iter().map(|(own, other, ..)| json!({
        "own_effect_id": own,
        "other_effect_id": other,
    })).collect();
    let next = page(json!(known)).fetch_all(&mut reader).await?;
    assert_eq!(first.len() + next.len(), expected.len());
    assert_eq!(
        first.into_iter().chain(next).collect::<BTreeSet<_>>(),
        expected.into_iter().collect::<BTreeSet<_>>(),
    );

    let grouped_transaction: Uuid = sqlx::query_scalar(
        "WITH header AS (
             INSERT INTO inv.inv_trx (number, occurred_at, created_at, created_by, updated_at, updated_by)
             SELECT 'paired-splits', created_at, created_at, created_by, updated_at, updated_by
             FROM inv.inventory WHERE id = $1
             RETURNING id, created_at, created_by, updated_at, updated_by
         ), effects AS (
             INSERT INTO inv.inv_trx_line (inv_trx_id, line_number, inventory_id, type_id, ref,
                                           src_quantity, dst_quantity, created_at, created_by, updated_at, updated_by)
             SELECT header.id, member.position::integer, member.inventory_id, action.id,
                    CASE WHEN member.position <= 2 THEN '1' ELSE '2' END,
                    CASE WHEN member.position % 2 = 1 THEN 1 ELSE 0 END,
                    CASE WHEN member.position % 2 = 1 THEN 0 ELSE 1 END,
                    header.created_at, header.created_by, header.updated_at, header.updated_by
             FROM header
             CROSS JOIN unnest($2::text[]) WITH ORDINALITY AS member(inventory_id, position)
             JOIN inv.inv_trx_line_type AS action ON action.code = 'split'
         )
         SELECT id FROM header",
    )
    .bind(source)
    .bind(&children[..4])
    .fetch_one(&mut writer)
    .await?;
    let paired_effects: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, inventory_id FROM inv.inv_trx_line WHERE inv_trx_id = $1 ORDER BY line_number",
    )
    .bind(grouped_transaction)
    .fetch_all(&mut reader)
    .await?;
    assert_eq!(paired_effects.len(), children[..4].len());
    for pair in paired_effects.chunks_exact(2) {
        let (source_effect, source_inventory) = &pair[0];
        let (target_effect, target_inventory) = &pair[1];
        let edges: Vec<(Uuid, Uuid, String, bool)> = sqlx::query_as(AssertSqlSafe(neighbors.as_str()))
            .bind(source_inventory)
            .bind("forward")
            .bind(STEP_ROWS)
            .bind(json!([]))
            .fetch_all(&mut reader)
            .await?;
        let grouped: Vec<_> = edges.into_iter().filter(|edge| edge.0 == *source_effect).collect();
        assert_eq!(grouped, [(*source_effect, *target_effect, target_inventory.clone(), true)]);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_trace_marks_the_effect_beyond_the_selection_limit() -> anyhow::Result<()> {
    const EFFECT_LIMIT: i32 = 512;
    let effects = inventory_generated_sql("query/inventory/trace/effects.sql")?;
    let server = start_postgres().await?;
    let (database, fixture, mut reader) = posting_fixture(&server, "inventory_effect_limit").await?;
    let [first, second] = &fixture.stock;
    let initial: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM inv.inv_trx_line WHERE inventory_id = $1 ORDER BY id",
    )
    .bind(&first.id)
    .fetch_all(&mut reader)
    .await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    sqlx::query(
        "WITH headers AS (
             INSERT INTO inv.inv_trx (number, occurred_at, created_at, created_by, updated_at, updated_by)
             SELECT ordinal::text, stock.created_at
                    + CASE WHEN ordinal = 0 THEN interval '-1 second' ELSE ordinal * interval '1 second' END,
                    stock.created_at, stock.created_by, stock.updated_at, stock.updated_by
             FROM inv.inventory AS stock
             CROSS JOIN generate_series(0, $3::integer) AS fixture(ordinal)
             WHERE stock.id = $1
             RETURNING id, number, created_at, created_by, updated_at, updated_by
         )
         INSERT INTO inv.inv_trx_line (inv_trx_id, line_number, inventory_id, type_id,
                                       src_quantity, dst_quantity, created_at, created_by, updated_at, updated_by)
         SELECT header.id, 1, CASE WHEN header.number = '0' THEN $2::text ELSE $1::text END,
                action.id, 2, 2, header.created_at, header.created_by, header.updated_at, header.updated_by
         FROM headers AS header
         JOIN inv.inv_trx_line_type AS action ON action.code = 'adjust'",
    )
    .bind(&first.id)
    .bind(&second.id)
    .bind(EFFECT_LIMIT - i32::try_from(initial.len())?)
    .execute(&mut writer)
    .await?;
    let seeded: Vec<Uuid> = sqlx::query_scalar(
        "SELECT line.id FROM inv.inv_trx_line AS line JOIN inv.inv_trx AS header ON header.id = line.inv_trx_id
         WHERE header.number ~ '^[0-9]+$' ORDER BY header.number::integer",
    )
    .fetch_all(&mut reader)
    .await?;
    let (overflow, retained) = seeded.split_first().context("the fixture includes an overflow effect")?;
    let expected = std::iter::once((*overflow, true))
        .chain(initial.into_iter().chain(retained.iter().copied()).map(|id| (id, false)))
        .collect::<Vec<_>>();

    let rows = sqlx::query(AssertSqlSafe(effects.as_str()))
        .bind(json!([first.id, second.id]))
        .bind(EFFECT_LIMIT)
        .fetch_all(&mut reader)
        .await?;
    let actual = rows.iter()
        .map(|row| Ok((row.try_get::<Uuid, _>("id!")?, row.try_get::<bool, _>("over_limit!")?)))
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    assert_eq!(actual.len(), usize::try_from(EFFECT_LIMIT)? + 1);
    assert_eq!(actual, expected);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_ledger_reads_report_signed_deltas_and_all_effects_of_a_full_transaction()
-> anyhow::Result<()> {
    let source = prepare_source(&inventory_package())?;
    let merge_limit = source.manifest().custom_operations["inventory.merge"].input.line.as_ref()
        .context("inventory.merge line maximum")?.maximum;
    let merge_limit = i32::try_from(merge_limit)?;
    let server = start_postgres().await?;
    let (database, fixture, mut reader) = posting_fixture(&server, "inventory_ledger_reads").await?;
    let [destination, previous_parent] = &fixture.stock;
    let destination = &destination.id;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let transaction_id: Uuid = sqlx::query_scalar(
        "WITH contributors AS (
             INSERT INTO inv.inventory
                 (id, item_id, quantity, uom_id, location_id, type_id, status_id,
                  created_at, created_by, updated_at, updated_by)
             SELECT 'full-merge-source-' || ordinal, stock.item_id, 0, stock.uom_id, stock.location_id,
                    stock.type_id, stock.status_id, stock.created_at, stock.created_by,
                    stock.updated_at, stock.updated_by
             FROM inv.inventory AS stock
             CROSS JOIN generate_series(1, $2::integer - 1) AS fixture(ordinal)
             WHERE stock.id = $1
             RETURNING id
         ), header AS (
             INSERT INTO inv.inv_trx (number, occurred_at, memo, created_at, created_by, updated_at, updated_by)
             SELECT 'full-merge', created_at, 'Full merge header', created_at, created_by, updated_at, updated_by
             FROM inv.inventory WHERE id = $1
             RETURNING id, created_at, created_by, updated_at, updated_by
         ), participants AS (
             SELECT $1::text AS inventory_id, 1 AS line_number, 2 * $2::integer AS dst_quantity
             UNION ALL
             SELECT id, (row_number() OVER (ORDER BY id) + 1)::integer, 0 FROM contributors
         ), effects AS (
             INSERT INTO inv.inv_trx_line (inv_trx_id, line_number, inventory_id, type_id, ref,
                                           src_quantity, dst_quantity, src_parent_inventory_id, dst_parent_inventory_id,
                                           memo, created_at, created_by, updated_at, updated_by)
             SELECT header.id, participant.line_number, participant.inventory_id, action.id, '1',
                    2, participant.dst_quantity,
                    CASE WHEN participant.inventory_id = $1 THEN $3::text END,
                    CASE WHEN participant.inventory_id = $1 THEN (SELECT id FROM contributors ORDER BY id LIMIT 1) END,
                    'Full merge effect', header.created_at, header.created_by,
                    header.updated_at, header.updated_by
             FROM header CROSS JOIN participants AS participant
             JOIN inv.inv_trx_line_type AS action ON action.code = 'merge'
         )
         SELECT id FROM header",
    )
    .bind(destination)
    .bind(merge_limit)
    .bind(&previous_parent.id)
    .fetch_one(&mut writer)
    .await?;

    let contributor: String = sqlx::query_scalar(
        "SELECT inventory_id FROM inv.inv_trx_line
         WHERE inv_trx_id = $1 AND inventory_id <> $2 ORDER BY line_number LIMIT 1",
    )
    .bind(transaction_id)
    .bind(destination)
    .fetch_one(&mut reader)
    .await?;
    type Fields = (Uuid, String, String, Option<String>, Option<String>, Option<String>, Option<String>);
    let stored_effects = |transaction: Option<Uuid>, ids: Option<Vec<String>>| {
        sqlx::query_as::<_, Fields>(
            "SELECT line.id, (line.dst_quantity - line.src_quantity)::text, action.code, header.memo,
                    line.memo, line.src_parent_inventory_id, line.dst_parent_inventory_id
             FROM inv.inv_trx_line AS line JOIN inv.inv_trx AS header ON header.id = line.inv_trx_id
             JOIN inv.inv_trx_line_type AS action ON action.id = line.type_id
             WHERE ($1::uuid IS NULL OR header.id = $1)
               AND ($2::text[] IS NULL OR line.inventory_id = ANY($2))
             ORDER BY line.id",
        ).bind(transaction).bind(ids)
    };
    let read_fields = |path: &str| -> anyhow::Result<String> {
        let sql = inventory_generated_sql(path)?;
        Ok(format!(
            r#"SELECT effect."id!", effect."quantity_delta!"::text, effect."action!", effect."memo?",
                      effect."effect_memo?", effect."src_parent_inventory_id?", effect."dst_parent_inventory_id?"
               FROM ({}) AS effect ORDER BY effect."id!""#,
            sql.trim_end().trim_end_matches(';'),
        ))
    };

    let expected = stored_effects(Some(transaction_id), None).fetch_all(&mut reader).await?;
    let view: Vec<Fields> = sqlx::query_as(
        "SELECT id, quantity_delta::text, action, memo, effect_memo, src_parent_inventory_id, dst_parent_inventory_id
         FROM inv.inventory_ledger WHERE transaction_id = $1 ORDER BY id",
    )
    .bind(transaction_id)
    .fetch_all(&mut reader)
    .await?;
    assert_eq!(view, expected);
    let transaction = read_fields("query/inventory/transaction/effects.sql")?;
    let effects: Vec<Fields> = sqlx::query_as(AssertSqlSafe(transaction.as_str()))
        .bind(transaction_id)
        .fetch_all(&mut reader)
        .await?;
    assert_eq!(effects.len(), usize::try_from(merge_limit)?);
    assert_eq!(effects, expected);

    let ids = [destination.as_str(), contributor.as_str()];
    let history = read_fields("query/inventory/history/history.sql")?;
    for id in ids {
        let expected = stored_effects(None, Some(vec![id.to_owned()])).fetch_all(&mut reader).await?;
        let effects: Vec<Fields> = sqlx::query_as(AssertSqlSafe(history.as_str()))
            .bind(id)
            .bind(None::<String>)
            .bind(false)
            .fetch_all(&mut reader)
            .await?;
        assert_eq!(effects, expected);
    }

    let expected = stored_effects(None, Some(ids.map(str::to_owned).into()))
        .fetch_all(&mut reader).await?;
    let trace = read_fields("query/inventory/trace/effects.sql")?;
    let effects: Vec<Fields> = sqlx::query_as(AssertSqlSafe(trace.as_str()))
        .bind(json!(ids))
        .bind(i32::try_from(expected.len())?)
        .fetch_all(&mut reader)
        .await?;
    assert_eq!(effects, expected);
    Ok(())
}

#[derive(sqlx::FromRow)]
struct PostingPlan {
    #[sqlx(rename = "invalid_field?")]
    invalid_field: Option<String>,
    #[sqlx(rename = "changes?")]
    changes: Option<Value>,
    #[sqlx(rename = "stale_id?")]
    stale_id: Option<String>,
    #[sqlx(rename = "expected_row_version?")]
    expected_row_version: Option<i32>,
    #[sqlx(rename = "observed_row_version?")]
    observed_row_version: Option<i32>,
}

async fn plan_posting(
    connection: &mut PgConnection,
    action: &str,
    lines: Value,
    reason: i32,
) -> anyhow::Result<PostingPlan> {
    let sql = inventory_generated_sql(&format!("command/inventory/{action}/plan.sql"))?;
    sqlx::query_as(AssertSqlSafe(sql))
        .bind(lines)
        .bind(reason)
        .fetch_one(connection)
        .await
        .with_context(|| format!("run the {action} posting plan"))
}

async fn plan_split(
    connection: &mut PgConnection,
    source: &PostingStock,
    reason: i32,
) -> anyhow::Result<PostingPlan> {
    let sql = inventory_generated_sql("command/inventory/split/plan.sql")?;
    sqlx::query_as(AssertSqlSafe(sql))
        .bind(&source.id)
        .bind(source.row_version)
        .bind(1_i32)
        .bind(reason)
        .fetch_one(connection)
        .await
        .context("run the split posting plan")
}

async fn plan_merge(
    connection: &mut PgConnection,
    source: &PostingStock,
    destination: &PostingStock,
    reason: i32,
) -> anyhow::Result<PostingPlan> {
    let sql = inventory_generated_sql("command/inventory/merge/plan.sql")?;
    let lines = json!([destination, source].map(|stock| {
        json!({"inventory_id": stock.id, "expected_row_version": stock.row_version})
    }));
    sqlx::query_as(AssertSqlSafe(sql))
        .bind(lines)
        .bind(reason)
        .bind(&destination.id)
        .fetch_one(connection)
        .await
        .context("run the merge posting plan")
}

fn posting_actions(package: &PreparedSource) -> impl Iterator<Item = anyhow::Result<&str>> {
    package.manifest().custom_operations.iter()
        .filter(|(_, operation)| operation.type_ == OperationType::Command)
        .map(|(operation, _)| {
            operation.as_str().strip_prefix("inventory.")
                .with_context(|| format!("no inventory fixture for {operation}"))
        })
}

async fn plan_fixture_posting(
    writer: &mut PgConnection,
    fixture: &PostingFixture,
    action: &str,
) -> anyhow::Result<PostingPlan> {
    let [source, destination] = &fixture.stock;
    match action {
        "split" => plan_split(writer, source, fixture.reason).await,
        "merge" => plan_merge(writer, source, destination, fixture.reason).await,
        _ => {
            let (_, field, target) = fixture.operations().into_iter()
                .find(|(name, _, _)| *name == action)
                .with_context(|| format!("no posting test input for {action}"))?;
            let lines = json!([source.line(field, &target)]);
            plan_posting(writer, action, lines, fixture.reason).await
        }
    }
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_merge_refuses_different_item_revision_unit_or_type() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, fixture, _) = posting_fixture(&server, "inventory_merge_compatibility").await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let [source, destination] = &fixture.stock;
    sqlx::raw_sql(
        "INSERT INTO inv.item (number, name, uom_type_id, stock_uom_id, type_id, status_id,
                               created_at, created_by, updated_at, updated_by)
         SELECT 'other-item', name, uom_type_id, stock_uom_id, type_id, status_id,
                created_at, created_by, updated_at, updated_by FROM inv.item WHERE number = 'A1';
         INSERT INTO inv.item_revision (item_id, revision, status_id, created_at, created_by, updated_at, updated_by)
         SELECT item_id, 'other-revision', status_id, created_at, created_by, updated_at, updated_by
         FROM inv.item_revision WHERE revision = 'A1';
         INSERT INTO inv.inventory_type (code, name, composite) VALUES ('other-type', 'Other type', false);",
    ).execute(&mut writer).await?;

    let baseline = plan_merge(&mut writer, source, destination, fixture.reason).await?;
    assert_eq!(baseline.invalid_field, None);
    assert!(baseline.changes.is_some());
    for (field, statement) in [
        ("item_id", "UPDATE inv.inventory SET item_id = (SELECT id FROM inv.item WHERE number = 'other-item') WHERE id = $1"),
        ("item_revision_id", "UPDATE inv.inventory SET item_revision_id =
                         (SELECT id FROM inv.item_revision WHERE revision = 'other-revision')
                     WHERE id = $1"),
        ("missing item_revision_id", "UPDATE inv.inventory SET item_revision_id = NULL WHERE id = $1"),
        ("uom_id", "UPDATE inv.inventory SET uom_id = (SELECT id FROM inv.unit_of_measure WHERE code = 'a1-pair')
                     WHERE id = $1"),
        ("type_id", "UPDATE inv.inventory SET type_id = (SELECT id FROM inv.inventory_type WHERE code = 'other-type')
                     WHERE id = $1"),
    ] {
        let mut transaction = writer.begin().await?;
        if field == "item_id" {
            sqlx::query("UPDATE inv.inventory SET item_revision_id = NULL WHERE id IN ($1, $2)")
                .bind(&source.id).bind(&destination.id).execute(&mut *transaction).await?;
        }
        sqlx::query(statement).bind(&source.id).execute(&mut *transaction).await?;
        let plan = plan_merge(&mut transaction, source, destination, fixture.reason).await?;
        assert_eq!(plan.invalid_field.as_deref(), Some("value.line[].inventory_id"), "{field}");
        assert!(plan.changes.is_none(), "{field}");
        transaction.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_move_refuses_an_active_destination_in_another_facility() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, fixture, _) = posting_fixture(&server, "inventory_move_facility").await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let destination = fixture.destinations[0];
    let lines = || json!([fixture.stock[0].line("dst_location_id", &json!(destination))]);
    let baseline = plan_posting(&mut writer, "move", lines(), fixture.reason).await?;
    assert_eq!(baseline.invalid_field, None);
    assert!(baseline.changes.is_some());

    sqlx::query(
        "WITH facility AS (
             INSERT INTO inv.facility (number, name, status_id, created_at, created_by, updated_at, updated_by)
             SELECT 'other-facility', source.name, status.id,
                    source.created_at, source.created_by, source.updated_at, source.updated_by
             FROM inv.facility AS source CROSS JOIN inv.facility_status AS status
             WHERE source.number = 'A1' AND status.code = 'active' RETURNING id
         )
         UPDATE inv.location SET facility_id = facility.id FROM facility WHERE inv.location.id = $1",
    ).bind(destination).execute(&mut writer).await?;
    let plan = plan_posting(&mut writer, "move", lines(), fixture.reason).await?;
    assert_eq!(plan.invalid_field.as_deref(), Some("value.line[].dst_location_id"));
    Ok(())
}

async fn posting_session(database: &url::Url) -> anyhow::Result<(PgConnection, i32)> {
    let mut session = wamn_postgres::connect(database.as_str()).await?;
    sqlx::query("SET statement_timeout = '5s'")
        .execute(&mut session)
        .await?;
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut session)
        .await?;
    Ok((session, pid))
}

async fn wait_for_posting_lock(
    connection: &mut PgConnection,
    waiting: i32,
    blocker: i32,
) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let blocked = sqlx::query_scalar::<_, bool>("SELECT $1 = ANY(pg_blocking_pids($2))")
                .bind(blocker)
                .bind(waiting)
                .fetch_one(&mut *connection)
                .await?;
            if blocked {
                return anyhow::Ok(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .context("the posting plan must wait for the held row lock")?
}

fn assert_posting_holds_lock(
    probe: Result<sqlx::postgres::PgRow, sqlx::Error>,
    row: &str,
) {
    let error = probe.expect_err("the posting plan must already hold the row lock");
    assert_eq!(
        error.as_database_error().and_then(|error| error.code()).as_deref(),
        Some("55P03"),
        "{row}",
    );
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_posting_locks_stock_in_id_order() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, fixture, mut reader) = posting_fixture(&server, "inventory_lock_order").await?;
    let (mut writer, blocker_pid) = posting_session(&database).await?;
    let (mut planner, planner_pid) = posting_session(&database).await?;
    let (mut probe, _) = posting_session(&database).await?;
    let [lower, higher] = &fixture.stock;

    for (action, field, target) in fixture.operations() {
        let mut blocker = writer.begin().await?;
        sqlx::query("SELECT id FROM inv.inventory WHERE id = $1 FOR UPDATE")
            .bind(&higher.id)
            .fetch_one(&mut *blocker)
            .await?;
        let lines = json!([higher.line(field, &target), lower.line(field, &target)]);
        let (plan, ()) = tokio::try_join!(
            plan_posting(&mut planner, action, lines, fixture.reason),
            async {
                wait_for_posting_lock(&mut reader, planner_pid, blocker_pid).await?;
                let lock = sqlx::query("SELECT id FROM inv.inventory WHERE id = $1 FOR UPDATE NOWAIT")
                    .bind(&lower.id)
                    .fetch_one(&mut probe)
                    .await;
                assert_posting_holds_lock(lock, &lower.id);
                blocker.rollback().await?;
                anyhow::Ok(())
            },
        )?;
        assert_eq!(plan.invalid_field, None, "{action}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_move_reads_destination_after_waiting_for_update() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, fixture, mut reader) =
        posting_fixture(&server, "inventory_destination_lock").await?;
    let (mut writer, blocker_pid) = posting_session(&database).await?;
    let (mut planner, planner_pid) = posting_session(&database).await?;
    let (mut probe, _) = posting_session(&database).await?;
    let [lower_stock, higher_stock] = &fixture.stock;
    let [lower_destination, higher_destination] = fixture.destinations;
    // Stock order is the reverse of destination order.
    let lines = || json!([
        lower_stock.line("dst_location_id", &json!(higher_destination)),
        higher_stock.line("dst_location_id", &json!(lower_destination)),
    ]);

    let mut stock_blocker = writer.begin().await?;
    sqlx::query("SELECT id FROM inv.inventory WHERE id = $1 FOR UPDATE")
        .bind(&higher_stock.id)
        .fetch_one(&mut *stock_blocker)
        .await?;
    let (plan, ()) = tokio::try_join!(
        plan_posting(&mut planner, "move", lines(), fixture.reason),
        async {
            wait_for_posting_lock(&mut reader, planner_pid, blocker_pid).await?;
            let unlocked: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM inv.location WHERE id = ANY($1) ORDER BY id FOR UPDATE NOWAIT",
            )
            .bind(fixture.destinations.as_slice())
            .fetch_all(&mut probe)
            .await
            .context("both destinations must be unlocked while the move waits for stock")?;
            assert_eq!(unlocked.as_slice(), fixture.destinations.as_slice());
            stock_blocker.rollback().await?;
            anyhow::Ok(())
        },
    )?;
    assert_eq!(plan.invalid_field, None);

    let mut blocker = writer.begin().await?;
    sqlx::query(
        "UPDATE inv.location
         SET status_id = (SELECT id FROM inv.location_status WHERE code = 'inactive')
         WHERE id = $1 RETURNING id",
    )
    .bind(higher_destination)
    .fetch_one(&mut *blocker)
    .await?;
    let (plan, ()) = tokio::try_join!(
        plan_posting(&mut planner, "move", lines(), fixture.reason),
        async {
            wait_for_posting_lock(&mut reader, planner_pid, blocker_pid).await?;
            for stock in &fixture.stock {
                let lock = sqlx::query("SELECT id FROM inv.inventory WHERE id = $1 FOR UPDATE NOWAIT")
                    .bind(&stock.id)
                    .fetch_one(&mut probe)
                    .await;
                assert_posting_holds_lock(lock, &stock.id);
            }
            let lock = sqlx::query("SELECT id FROM inv.location WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(lower_destination)
                .fetch_one(&mut probe)
                .await;
            assert_posting_holds_lock(lock, "lower destination");
            blocker.commit().await?;
            anyhow::Ok(())
        },
    )?;
    assert_eq!(
        plan.invalid_field.as_deref(),
        Some("value.line[].dst_location_id")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_split_reads_source_revision_after_waiting_for_update() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, fixture, mut reader) = posting_fixture(&server, "inventory_split_wait").await?;
    let source = &fixture.stock[0];
    assert_posting_reads_committed_revision(&database, &mut reader, source, None, async |planner| {
        plan_split(planner, source, fixture.reason).await
    })
    .await
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_merge_reads_participant_revision_after_waiting_for_update() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, mut fixture, mut reader) = posting_fixture(&server, "inventory_merge_wait").await?;
    let [source, destination] = &mut fixture.stock;

    assert_posting_reads_committed_revision(&database, &mut reader, source, None, async |planner| {
        plan_merge(planner, source, destination, fixture.reason).await
    })
    .await?;
    source.row_version = sqlx::query_scalar("SELECT row_version FROM inv.inventory WHERE id = $1")
        .bind(&source.id)
        .fetch_one(&mut reader)
        .await?;

    let (mut probe, _) = posting_session(&database).await?;

    assert_posting_reads_committed_revision(
        &database,
        &mut reader,
        destination,
        Some((&mut probe, source)),
        async |planner| plan_merge(planner, source, destination, fixture.reason).await,
    )
    .await
}

async fn assert_posting_reads_committed_revision(
    database: &url::Url,
    reader: &mut PgConnection,
    stock: &PostingStock,
    lower_lock: Option<(&mut PgConnection, &PostingStock)>,
    plan: impl AsyncFnOnce(&mut PgConnection) -> anyhow::Result<PostingPlan>,
) -> anyhow::Result<()> {
    let (mut writer, blocker_pid) = posting_session(database).await?;
    let (mut planner, planner_pid) = posting_session(database).await?;
    let mut blocker = writer.begin().await?;
    let observed_revision: i32 = sqlx::query_scalar(
        "UPDATE inv.inventory
         SET quantity = quantity + 1, row_version = row_version + 1
         WHERE id = $1
         RETURNING row_version",
    )
    .bind(&stock.id)
    .fetch_one(&mut *blocker)
    .await?;
    let (result, ()) = tokio::try_join!(plan(&mut planner), async {
        wait_for_posting_lock(reader, planner_pid, blocker_pid).await?;
        if let Some((probe, lower)) = lower_lock {
            let lock = sqlx::query("SELECT id FROM inv.inventory WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(&lower.id)
                .fetch_one(probe)
                .await;
            assert_posting_holds_lock(lock, &lower.id);
        }
        blocker.commit().await?;
        anyhow::Ok(())
    })?;
    assert_eq!(result.stale_id.as_deref(), Some(stock.id.as_str()));
    assert_eq!(result.expected_row_version, Some(stock.row_version));
    assert_eq!(result.observed_row_version, Some(observed_revision));
    assert_eq!(result.invalid_field, None);
    assert_eq!(result.changes, None);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_posting_refuses_bad_inputs_before_stock_locks() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, fixture, _) = posting_fixture(&server, "inventory_precheck").await?;
    let (mut writer, _) = posting_session(&database).await?;
    let (mut planner, _) = posting_session(&database).await?;
    sqlx::query("SET lock_timeout = '250ms'")
        .execute(&mut planner)
        .await?;
    let stock = &fixture.stock[0];
    let mut blocker = writer.begin().await?;
    sqlx::query("SELECT id FROM inv.inventory WHERE id = $1 FOR UPDATE")
        .bind(&stock.id)
        .fetch_one(&mut *blocker)
        .await?;

    for (action, field, target) in fixture.operations() {
        let line = stock.line(field, &target);
        for (lines, reason, expected) in [
            (json!([line]), fixture.unknown_reason, "value.reason_id"),
            (
                json!([line, line]),
                fixture.reason,
                "value.line[].inventory_id",
            ),
        ] {
            let plan = plan_posting(&mut planner, action, lines, reason).await?;
            assert_eq!(plan.invalid_field.as_deref(), Some(expected), "{action}");
        }
    }
    blocker.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_postings_refuse_inactive_reasons() -> anyhow::Result<()> {
    let package = prepare_source(&inventory_package())?;
    let server = start_postgres().await?;
    let (database, fixture, _) = posting_fixture(&server, "inventory_inactive_reason").await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    sqlx::query("UPDATE inv.inv_trx_reason SET active = false WHERE id = $1")
        .bind(fixture.reason)
        .execute(&mut writer)
        .await?;

    for action in posting_actions(&package) {
        let action = action?;
        if action == "open" {
            let header = inventory_generated_sql("command/inventory/open/add_header.sql")?;
            let opened = sqlx::query(AssertSqlSafe(header.as_str()))
                .bind(Utc::now())
                .bind(fixture.reason)
                .bind(None::<&str>)
                .fetch_optional(&mut writer)
                .await?;
            assert!(opened.is_none());
            continue;
        }
        let plan = plan_fixture_posting(&mut writer, &fixture, action).await?;
        assert_eq!(plan.invalid_field.as_deref(), Some("value.reason_id"), "{action}");
        assert!(plan.changes.is_none(), "{action}");
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct OpeningFixture {
    item_id: Uuid,
    item_revision_id: Option<Uuid>,
    location_id: Uuid,
    facility_id: Uuid,
    uom_id: Uuid,
    type_id: i32,
    status_id: i32,
    inv_trx_id: Uuid,
}

async fn opening_fixture(writer: &mut PgConnection, source: &PostingStock) -> anyhow::Result<OpeningFixture> {
    sqlx::raw_sql(
        "UPDATE inv.item SET status_id = (SELECT id FROM inv.item_status WHERE code = 'active');
         UPDATE inv.item_revision SET status_id = (SELECT id FROM inv.item_revision_status WHERE code = 'active');
         UPDATE inv.facility SET status_id = (SELECT id FROM inv.facility_status WHERE code = 'active');
         UPDATE inv.location SET status_id = (SELECT id FROM inv.location_status WHERE code = 'active');",
    ).execute(&mut *writer).await?;
    Ok(sqlx::query_as(
        "SELECT stock.item_id, stock.item_revision_id, stock.location_id, location.facility_id,
                stock.uom_id, stock.type_id, status.id AS status_id, effect.inv_trx_id
         FROM inv.inventory AS stock
         JOIN inv.location AS location ON location.id = stock.location_id
         JOIN inv.inv_trx_line AS effect ON effect.inventory_id = stock.id
         CROSS JOIN inv.inventory_status AS status
         WHERE stock.id = $1 AND status.code = 'active'",
    )
    .bind(&source.id)
    .fetch_one(writer)
    .await?)
}

async fn add_opening_line(
    writer: &mut PgConnection,
    sql: &str,
    stock: &OpeningFixture,
    status_id: i32,
) -> anyhow::Result<sqlx::postgres::PgRow> {
    Ok(sqlx::query(AssertSqlSafe(sql))
        .bind(stock.item_id)
        .bind(stock.item_revision_id)
        .bind(stock.location_id)
        .bind(stock.type_id)
        .bind(status_id)
        .bind(1_i32)
        .bind(stock.inv_trx_id)
        .bind(2_i32)
        .fetch_one(writer)
        .await?)
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_open_and_status_change_refuse_an_unusable_nonclosed_status() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, fixture, _) = posting_fixture(&server, "inventory_unusable_destination").await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let source = &fixture.stock[0];
    let stock = opening_fixture(&mut writer, source).await?;
    let status: i32 = sqlx::query_scalar(
        "UPDATE inv.inventory_status SET usable = false WHERE code = 'defective' RETURNING id",
    ).fetch_one(&mut writer).await?;

    let sql = inventory_generated_sql("command/inventory/open/add_line.sql")?;
    let opened = add_opening_line(&mut writer, &sql, &stock, status).await?;
    assert_eq!(opened.try_get::<Option<&str>, _>("invalid_field?")?, Some("value.line[].status_id"));
    assert_eq!(opened.try_get::<Option<&str>, _>("id?")?, None);

    let lines = json!([source.line("dst_status_id", &json!(status))]);
    let plan = plan_posting(&mut writer, "status_change", lines, fixture.reason).await?;
    assert_eq!(plan.invalid_field.as_deref(), Some("value.line[].dst_status_id"));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_open_refuses_an_active_item_of_an_untracked_type() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, fixture, _) = posting_fixture(&server, "inventory_untracked_item").await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let stock = opening_fixture(&mut writer, &fixture.stock[0]).await?;
    let item_id: Uuid = sqlx::query_scalar(
        "WITH untracked AS (
             INSERT INTO inv.item_type (code, name, inventory) VALUES ('untracked', 'Untracked', false)
             RETURNING id
         )
         INSERT INTO inv.item (number, name, uom_type_id, stock_uom_id, type_id, status_id,
                               created_at, created_by, updated_at, updated_by)
         SELECT 'untracked-item', source.name, source.uom_type_id, source.stock_uom_id,
                untracked.id, source.status_id, source.created_at, source.created_by,
                source.updated_at, source.updated_by
         FROM inv.item AS source CROSS JOIN untracked WHERE source.id = $1
         RETURNING id",
    )
    .bind(stock.item_id)
    .fetch_one(&mut writer)
    .await?;
    let stock = OpeningFixture { item_id, item_revision_id: None, ..stock };

    let sql = inventory_generated_sql("command/inventory/open/add_line.sql")?;
    let opened = add_opening_line(&mut writer, &sql, &stock, stock.status_id).await?;
    assert_eq!(opened.try_get::<Option<&str>, _>("invalid_field?")?, Some("value.line[].item_id"));
    assert_eq!(opened.try_get::<Option<&str>, _>("id?")?, None);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn inventory_inactive_references_block_open_but_allow_existing_stock_changes() -> anyhow::Result<()> {
    let package = prepare_source(&inventory_package())?;
    let server = start_postgres().await?;
    let name = "inventory_inactive_references";
    let database = identity::project(&server, name).await;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let principal = identity::platform_principal_id(&mut writer, "wamn:apply-package").await?;
    sqlx::raw_sql(
        r#"CREATE SCHEMA inv;
         SET search_path TO inv, public;
         INSERT INTO platform.login_principal (login, principal_id)
         VALUES (current_user, wamn_authority.platform_principal('wamn:apply-package'))
         ON CONFLICT (login) DO UPDATE SET principal_id = EXCLUDED.principal_id;
         INSERT INTO platform."user" (id, type, issuer, sub, email)
         VALUES ('00000000-0000-7000-8000-000000000001', 'user', 'https://fixture.example',
                 'inventory', 'inventory@example.test')"#,
    )
    .execute(&mut writer)
    .await?;
    let migrations = tempfile::tempdir()?;
    copy_migrations(&inventory_package(), migrations.path(), "migrations")?;
    wamn_postgres::package_migrations::migrator(migrations.path())
        .await?
        .run_direct(None, &mut writer, false)
        .await?;
    let (fixture, _) = seed_posting_fixture(&server, name, &mut writer).await?;
    for sequence in package.manifest().sequences.keys() {
        let pattern = format!("{sequence}-{{seq:n,gapless}}");
        let parts = wamn_number_pattern::postgres_parts(&wamn_number_pattern::parse(&pattern)?);
        sqlx::query(
            "INSERT INTO platform.number_sequence (app, name, pattern, pattern_parts)
             VALUES ('fixture', $1, $2, $3)",
        )
        .bind(sequence.as_str())
        .bind(pattern)
        .bind(parts)
        .execute(&mut writer)
        .await?;
    }
    let stock = opening_fixture(&mut writer, &fixture.stock[0]).await?;

    let add_line = inventory_generated_sql("command/inventory/open/add_line.sql")?;
    let cases = [
        (stock.item_id, "value.line[].item_id",
         "UPDATE inv.item SET status_id = (SELECT id FROM inv.item_status WHERE code = 'inactive') WHERE id = $1"),
        (stock.item_revision_id.context("opening fixture revision")?, "value.line[].item_revision_id",
         "UPDATE inv.item_revision SET status_id = (SELECT id FROM inv.item_revision_status WHERE code = 'inactive') WHERE id = $1"),
        (stock.location_id, "value.line[].location_id",
         "UPDATE inv.location SET status_id = (SELECT id FROM inv.location_status WHERE code = 'inactive') WHERE id = $1"),
        (stock.facility_id, "value.line[].location_id",
         "UPDATE inv.facility SET status_id = (SELECT id FROM inv.facility_status WHERE code = 'inactive') WHERE id = $1"),
        (stock.uom_id, "value.line[].item_id", "UPDATE inv.unit_of_measure SET active = false WHERE id = $1"),
    ];
    for (id, field, deactivate) in cases {
        let mut transaction = writer.begin().await?;
        sqlx::query(deactivate).bind(id).execute(&mut *transaction).await?;
        let line = add_opening_line(&mut transaction, &add_line, &stock, stock.status_id).await?;
        assert_eq!(line.try_get::<Option<&str>, _>("invalid_field?")?, Some(field), "{id}");
        assert_eq!(line.try_get::<Option<&str>, _>("id?")?, None);
        transaction.rollback().await?;
    }

    for (id, _, deactivate) in cases {
        sqlx::query(deactivate).bind(id).execute(&mut writer).await?;
    }
    // Install the package's stamp triggers before running the posting statements.
    let mut history = sqlx::migrate::Migrator::new(inventory_package().join("history")).await?;
    history.dangerous_set_table_name("_sqlx_inventory_history");
    history.run_direct(None, &mut writer, false).await?;
    let [source, destination] = &fixture.stock;
    let (status, closed): (i32, i32) = sqlx::query_as(
        "SELECT stock.status_id, closed.id FROM inv.inventory AS stock
         CROSS JOIN inv.inventory_status AS closed WHERE stock.id = $1 AND closed.code = 'closed'",
    ).bind(&source.id).fetch_one(&mut writer).await?;
    for action in posting_actions(&package) {
        let action = action?;
        if matches!(action, "open" | "move") {
            continue;
        }
        let operation = wamn_package::manifest::canonical_operation_identity(
            package.package(),
            &format!("inventory.{action}").parse()?,
        )?;
        let mut transaction =
            identity::transaction(&mut writer, &principal, operation.as_str()).await?;
        let plan = plan_fixture_posting(&mut transaction, &fixture, action).await?;
        assert_eq!(plan.invalid_field, None, "{action}");
        let changes = plan.changes.with_context(|| format!("missing changes for {action}"))?;
        let sql = inventory_generated_sql(&format!("command/inventory/{action}/post.sql"))?;
        let posted = sqlx::query(AssertSqlSafe(sql))
            .bind(Utc::now())
            .bind(fixture.reason)
            .bind(None::<&str>)
            .bind(changes)
            .fetch_all(&mut *transaction)
            .await?;
        let header: Uuid = posted
            .first()
            .context("posting returned no rows")?
            .try_get("transaction_id!")?;
        let (effect_code, mut expected) = match action {
            "adjust" => (
                "adjust",
                vec![(source.id.as_str(), "2", "3", status, source.row_version + 1)],
            ),
            "status_change" => (
                "status",
                vec![(
                    source.id.as_str(),
                    "2",
                    "2",
                    fixture.usable_status,
                    source.row_version + 1,
                )],
            ),
            "split" => {
                let mut child = None;
                for row in &posted {
                    let id: &str = row.try_get("id!")?;
                    if id != source.id {
                        child = Some(id);
                    }
                }
                (
                    "split",
                    vec![
                        (source.id.as_str(), "2", "1", status, source.row_version + 1),
                        (
                            child.context("posting returned no split inventory")?,
                            "0",
                            "1",
                            status,
                            1,
                        ),
                    ],
                )
            }
            "merge" => (
                "merge",
                vec![
                    (source.id.as_str(), "2", "0", closed, source.row_version + 1),
                    (
                        destination.id.as_str(),
                        "2",
                        "4",
                        status,
                        destination.row_version + 1,
                    ),
                ],
            ),
            _ => anyhow::bail!("missing stored posting expectations for {action}"),
        };
        type StoredEffect = (
            String,
            String,
            String,
            i32,
            i32,
            String,
            String,
            Option<i32>,
        );
        let effects: Vec<StoredEffect> = sqlx::query_as(
            "SELECT stock.id::text, effect.src_quantity::text, stock.quantity::text,
                    stock.status_id, stock.row_version, effect_type.code,
                    effect.dst_quantity::text, effect.dst_status_id
             FROM inv.inv_trx_line AS effect
             JOIN inv.inventory AS stock ON stock.id = effect.inventory_id
             JOIN inv.inv_trx_line_type AS effect_type ON effect_type.id = effect.type_id
             WHERE effect.inv_trx_id = $1 ORDER BY stock.id",
        ).bind(header).fetch_all(&mut *transaction).await?;
        expected.sort_unstable_by_key(|effect| effect.0);
        assert_eq!(effects.len(), expected.len(), "{action}");
        for (effect, (id, before, after, status, revision)) in effects.iter().zip(expected) {
            let (stock_id, src_quantity, quantity, stock_status, row_version, code, dst_quantity, dst_status) = effect;
            assert_eq!((stock_id.as_str(), quantity.as_str(), *stock_status, *row_version),
                       (id, after, status, revision), "{action} stored stock {id}");
            assert_eq!((code.as_str(), src_quantity.as_str(), dst_quantity.as_str(), *dst_status),
                       (effect_code, before, after, Some(status)), "{action} stored effect {id}");
        }
        transaction.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_posting_requires_its_own_status_attribute() -> anyhow::Result<()> {
    let server = start_postgres().await?;
    let (database, fixture, _) = posting_fixture(&server, "inventory_status_attributes").await?;
    let (mut writer, _) = posting_session(&database).await?;
    let [destination, source] = &fixture.stock;
    let cases = fixture.operations().into_iter()
        .map(|(action, field, target)| (action, Some(source.line(field, &target))))
        .chain([("split", None), ("merge", None)]);
    for (action, line) in cases {
        for allowed in [false, true] {
            sqlx::query(
                "UPDATE inv.inventory_status
                 SET usable = $1, adjust = $2, move = $3, status_change = $4, split = $5, merge = $6
                 WHERE code = 'a1'",
            )
            .bind(!allowed)
            .bind((action == "adjust") == allowed)
            .bind((action == "move") == allowed)
            .bind((action == "status_change") == allowed)
            .bind((action == "split") == allowed)
            .bind((action == "merge") == allowed)
            .execute(&mut writer)
            .await?;
            let plan = match &line {
                Some(line) => plan_posting(&mut writer, action, json!([line]), fixture.reason).await?,
                None if action == "split" => plan_split(&mut writer, source, fixture.reason).await?,
                None => plan_merge(&mut writer, source, destination, fixture.reason).await?,
            };
            if allowed {
                assert_eq!(
                    plan.invalid_field, None,
                    "source usability must not block {action}"
                );
                assert!(plan.changes.is_some(), "{action} must plan the change");
            } else {
                let field = if action == "split" { "value.inventory_id" } else { "value.line[].inventory_id" };
                assert_eq!(
                    plan.invalid_field.as_deref(),
                    Some(field),
                    "{action} must require its own status attribute",
                );
            }
        }
    }
    Ok(())
}

#[test]
fn inventory_posting_contracts_require_occurred_at() -> anyhow::Result<()> {
    let package = prepare_source(&inventory_package())?;
    let mut postings = package.manifest().custom_operations.iter()
        .filter(|(_, operation)| operation.type_ == OperationType::Command)
        .peekable();
    assert!(postings.peek().is_some(), "the package declares posting commands");
    for (name, operation) in postings {
        let field = operation.input.fields.iter()
            .find(|field| field.path == "value.occurred_at")
            .with_context(|| format!("{name} has no occurred_at input"))?;
        assert!(!field.nullable, "{name} must require occurred_at");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_package_builds_and_reads_current_stock() -> anyhow::Result<()> {
    use sqlx::Column as _;

    const PAGE_SIZE: i32 = 100;

    let server = start_postgres().await?;
    let database = server.create_database("inventory_reads").await?;
    let workspace = tempfile::tempdir()?;
    let package = workspace.path().join("source");
    copy_inventory_source(&package)?;
    let authored = prepare_source(&package)?;
    let output = workspace.path().join("output");
    let request = BuildRequest::new(&package, &output, DescribeMode::Refresh(database.as_str()));
    let (built, _) = generate_prepared(&request, &authored, &[], None).await?;

    let mut expected: BTreeSet<_> = authored
        .manifest()
        .custom_operations
        .keys()
        .map(ToString::to_string)
        .collect();
    for (model, declaration) in &authored.manifest().models {
        expected.extend(
            declaration
                .operations
                .keys()
                .map(|action| format!("{model}.{}", action.as_str())),
        );
    }
    let operations = &built.compiled_operations;
    assert_eq!(
        operations
            .keys()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>(),
        expected
    );
    // The read fixture supplies creation times so page order is independent of the system clock.
    let fixture = workspace.path().join("fixture");
    copy_migrations(&package, &fixture, "migrations")?;
    super::migrate(database.as_str(), &["inv".into()], &[&fixture], &[]).await?;
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    sqlx::raw_sql(include_str!("../support/inventory_rows.sql"))
        .execute(&mut writer)
        .await?;
    let (item, item_number, item_name): (Uuid, String, String) = sqlx::query_as(
        "UPDATE inv.item SET number = 'Read-ITEM', name = 'Read item' WHERE number = 'A1'
         RETURNING id, number, name",
    ).fetch_one(&mut writer).await?;
    let (facility, facility_number, facility_name): (Uuid, String, String) = sqlx::query_as(
        "UPDATE inv.facility SET name = 'Read warehouse' WHERE number = 'A1' RETURNING id, number, name",
    ).fetch_one(&mut writer).await?;
    let (location, location_number, location_name): (Uuid, String, String) = sqlx::query_as(
        "UPDATE inv.location SET number = 'Read-A01', name = 'Read staging location' WHERE number = 'A1'
         RETURNING id, number, name",
    ).fetch_one(&mut writer).await?;
    let (revision_id, revision): (Uuid, String) = sqlx::query_as(
        "UPDATE inv.item_revision SET revision = 'Read revision A' WHERE revision = 'A1' RETURNING id, revision",
    ).fetch_one(&mut writer).await?;
    let (unit, unit_code, unit_name): (Uuid, String, String) = sqlx::query_as(
        "UPDATE inv.unit_of_measure SET code = 'read-unit', name = 'Read unit' WHERE code = 'a1'
         RETURNING id, code, name",
    ).fetch_one(&mut writer).await?;
    let (stock_type, type_code, type_name): (i32, String, String) = sqlx::query_as(
        "UPDATE inv.inventory_type SET code = 'read-stock', name = 'Stock for reads' WHERE code = 'a1'
         RETURNING id, code, name",
    ).fetch_one(&mut writer).await?;
    sqlx::query(
        "WITH other_item AS (
             INSERT INTO inv.item (number, name, uom_type_id, stock_uom_id, type_id, status_id,
                                   created_at, created_by, updated_at, updated_by)
             SELECT 'Read-other-item', name, uom_type_id, stock_uom_id, type_id, status_id,
                    created_at, created_by, updated_at, updated_by FROM inv.item WHERE id = $1
             RETURNING id
         ), other_location AS (
             INSERT INTO inv.location (facility_id, number, type_id, status_id,
                                       created_at, created_by, updated_at, updated_by)
             SELECT facility_id, 'Read-A02', type_id, status_id,
                    created_at, created_by, updated_at, updated_by FROM inv.location WHERE id = $2
             RETURNING id
         )
         INSERT INTO inv.inventory (id, item_id, location_id, quantity, uom_id, type_id, status_id,
                                    created_at, created_by, updated_at, updated_by)
         SELECT candidate.id, candidate.item_id, candidate.location_id, stock.quantity,
                stock.uom_id, stock.type_id, stock.status_id,
                stock.created_at, stock.created_by, stock.updated_at, stock.updated_by
         FROM inv.inventory AS stock
         CROSS JOIN (VALUES ('Read-other-item', (SELECT id FROM other_item), $2::uuid),
                            ('Read-other-location', $1::uuid, (SELECT id FROM other_location)))
             AS candidate(id, item_id, location_id)
         WHERE stock.id = 'A1-inventory'",
    ).bind(item).bind(location).execute(&mut writer).await?;
    sqlx::raw_sql(
        "INSERT INTO inv.inventory
             (id, item_id, quantity, uom_id, location_id, type_id, status_id, created_at, created_by, updated_at, updated_by)
         SELECT 'A2-' || status.code, stock.item_id,
                CASE WHEN status.code = 'closed' THEN 0 ELSE 1.25 END,
                stock.uom_id, stock.location_id, stock.type_id, status.id,
                stock.created_at + CASE WHEN status.code = 'active' THEN interval '6 hours'
                                        ELSE interval '1 day' END,
                stock.created_by, stock.updated_at, stock.updated_by
         FROM inv.inventory AS stock CROSS JOIN inv.inventory_status AS status
         WHERE stock.id = 'A1-inventory' AND status.code IN ('active', 'defective', 'closed')",
    )
    .execute(&mut writer)
    .await?;
    sqlx::query(
        "INSERT INTO inv.inventory
             (id, item_id, quantity, uom_id, location_id, type_id, status_id, created_at, created_by, updated_at, updated_by)
         SELECT 'Z-' || lpad(number::text, 3, '0'), stock.item_id, stock.quantity,
                stock.uom_id, stock.location_id, stock.type_id, stock.status_id,
                stock.created_at + interval '6 hours', stock.created_by, stock.updated_at, stock.updated_by
         FROM inv.inventory AS stock CROSS JOIN generate_series(1, $1::integer) AS series(number)
         WHERE stock.id = 'A2-active'",
    )
    .bind(PAGE_SIZE - 1)
    .execute(&mut writer)
    .await?;
    let mut reader = observer(&server, "inventory_reads").await?;
    let (status, status_code, status_name): (i32, String, String) = sqlx::query_as(
        "SELECT id, code, name FROM inv.inventory_status WHERE code = 'active'",
    ).fetch_one(&mut reader).await?;
    let output = package_output(&output, &built.package.id);
    let read_sql = |name: &str, statement_name: Option<&str>| -> anyhow::Result<String> {
        let operation = &operations
            .get(name)
            .with_context(|| format!("missing {name}"))?
            .operation;
        let statement = operation
            .statements
            .iter()
            .find(|statement| statement_name.is_none_or(|name| statement.name == name))
            .with_context(|| format!("missing read statement for {name}"))?;
        let path = Path::new(&statement.path);
        Ok(fs::read_to_string(
            output.join(path.strip_prefix("generated").unwrap_or(path)),
        )?)
    };

    let get = format!("inventory.{}", CrudAction::Get.as_str());
    let id: String = sqlx::query(AssertSqlSafe(read_sql(&get, None)?))
        .bind("A2-active")
        .fetch_one(&mut reader)
        .await?
        .try_get("id")?;
    assert_eq!(id, "A2-active");
    let query = format!("inventory.{}", CrudAction::Query.as_str());
    let ids = sqlx::query(AssertSqlSafe(read_sql(&query, None)?))
        .bind(None::<DateTime<Utc>>)
        .bind(None::<String>)
        .bind(i64::from(PAGE_SIZE))
        .fetch_all(&mut reader)
        .await?
        .into_iter()
        .map(|row| row.try_get::<String, _>("id"))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(ids.contains(&id));

    let current = read_sql("inventory.current", Some("current"))?;
    let row = sqlx::query(AssertSqlSafe(current.as_str()))
        .bind(&id)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<i32>)
        .bind(None::<String>)
        .fetch_one(&mut reader)
        .await?;
    assert_eq!(row.try_get::<String, _>("id!")?, id);
    for (column, expected) in [
        ("item_number!", item_number), ("item_name!", item_name),
        ("facility_number!", facility_number), ("facility_name!", facility_name),
        ("location_number!", location_number), ("uom_code!", unit_code), ("uom_name!", unit_name),
        ("type_code!", type_code), ("type_name!", type_name),
        ("status_code!", status_code), ("status_name!", status_name),
    ] {
        assert_eq!(row.try_get::<String, _>(column)?, expected, "{column}");
    }
    for (column, expected) in [("item_id!", item), ("facility_id!", facility), ("location_id!", location), ("uom_id!", unit)] {
        assert_eq!(row.try_get::<Uuid, _>(column)?, expected, "{column}");
    }
    assert_eq!(row.try_get::<Option<String>, _>("location_name?")?, Some(location_name));
    assert_eq!(row.try_get::<i32, _>("type_id!")?, stock_type);
    assert_eq!(row.try_get::<i32, _>("status_id!")?, status);
    assert_eq!(row.try_get::<Option<Uuid>, _>("item_revision_id?")?, None);
    assert_eq!(row.try_get::<Option<String>, _>("item_revision?")?, None);
    assert!(row.try_get::<bool, _>("available!")?);

    let by_id = read_sql("inventory.current", Some("by_id"))?;
    let unknown = sqlx::query(AssertSqlSafe(by_id.as_str()))
        .bind(format!("{id}-absent"))
        .fetch_optional(&mut reader)
        .await?;
    assert!(unknown.is_none(), "an unknown ID returned a row");

    let missing = Some(Uuid::nil());
    for (item, facility, location, status) in [
        (missing, None, None, None),
        (None, missing, None, None),
        (None, None, missing, None),
        (None, None, None, Some(status)),
    ] {
        let excluded = sqlx::query(AssertSqlSafe(current.as_str()))
            .bind("A2-defective")
            .bind(item)
            .bind(facility)
            .bind(location)
            .bind(status)
            .bind(None::<String>)
            .fetch_optional(&mut reader)
            .await?;
        assert!(
            excluded.is_none(),
            "filter admitted a different stock row for {item:?}, {facility:?}, {location:?}, {status:?}"
        );
    }

    let current_page = |after: Option<String>| {
        sqlx::query(AssertSqlSafe(current.as_str()))
            .bind(None::<String>)
            .bind(item)
            .bind(facility)
            .bind(location)
            .bind(None::<i32>)
            .bind(after)
    };

    let first_page = current_page(None).fetch_all(&mut reader).await?;
    let first_ids = first_page
        .iter()
        .map(|row| row.try_get::<String, _>("id!"))
        .collect::<Result<Vec<_>, _>>()?;
    let expected_first = ["A1-inventory".to_owned(), id]
        .into_iter()
        .chain((1..=PAGE_SIZE - 2).map(|number| format!("Z-{number:03}")))
        .collect::<Vec<_>>();
    assert_eq!(first_ids, expected_first);
    let revised = first_page.first().context("empty first page")?;
    assert_eq!(revised.try_get::<Option<Uuid>, _>("item_revision_id?")?, Some(revision_id));
    assert_eq!(revised.try_get::<Option<String>, _>("item_revision?")?, Some(revision));

    for listed in [&row, revised] {
        let by_id_rows = sqlx::query(AssertSqlSafe(by_id.as_str()))
            .bind(listed.try_get::<&str, _>("id!")?)
            .fetch_all(&mut reader)
            .await?;
        let [by_id_row] = by_id_rows.as_slice() else {
            anyhow::bail!("an existing ID must return one row");
        };
        assert_eq!(by_id_row.columns().len(), listed.columns().len());
        for (actual, expected) in by_id_row.columns().iter().zip(listed.columns()) {
            assert_eq!(actual.name(), expected.name());
            assert_eq!(actual.type_info(), expected.type_info());
            let column = expected.name();
            let actual = by_id_row.try_get_raw(actual.ordinal())?;
            let expected = listed.try_get_raw(expected.ordinal())?;
            assert!(actual.as_bytes().ok() == expected.as_bytes().ok(), "column {column} differs");
        }
    }

    let cursor = first_page.last().context("empty first page")?.try_get("cursor!")?;
    let second_page = current_page(Some(cursor))
        .fetch_all(&mut reader)
        .await?
        .into_iter()
        .map(|row| Ok((row.try_get::<String, _>("id!")?, row.try_get::<bool, _>("available!")?)))
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    assert_eq!(
        second_page,
        [
            (format!("Z-{:03}", PAGE_SIZE - 1), true),
            ("A2-closed".into(), false),
            ("A2-defective".into(), false),
        ]
    );
    Ok(())
}
