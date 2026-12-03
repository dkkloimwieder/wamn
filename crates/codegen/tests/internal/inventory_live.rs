use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use pg_query::{NodeEnum, NodeRef, ParserOptions, protobuf};
use postgres_protocol::escape::escape_identifier;
use serde_json::{Map, Value};
use sqlx::types::Uuid;
use sqlx::types::chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, Connection as _, Row as _};
use wamn_package::manifest::CrudAction;
use wamn_scalar::{SqlValueType, postgres_type};
use wamn_test_infrastructure::{containers::start_postgres, database::observer};

use crate::build::{
    BuildRequest, DescribeMode, default_output_root, generate_prepared, package_output,
    prepare_source,
};

const ITEM_STOCK_UNIT_TYPE_FK: &str = "item_uom_type_id_stock_uom_id_fkey";

fn inventory_package() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/wamn_inventory")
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

#[tokio::test]
#[ignore = "requires: docker"]
async fn inventory_package_builds_and_reads_current_stock() -> anyhow::Result<()> {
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
    let output = package_output(&output, &built.package.id);
    let read_sql = |name: &str| -> anyhow::Result<String> {
        let operation = &operations
            .get(name)
            .with_context(|| format!("missing {name}"))?
            .operation;
        let statement = operation
            .statements
            .iter()
            .find(|statement| name != "inventory.current" || statement.name == "current")
            .with_context(|| format!("missing read statement for {name}"))?;
        let path = Path::new(&statement.path);
        Ok(fs::read_to_string(
            output.join(path.strip_prefix("generated").unwrap_or(path)),
        )?)
    };

    let get = format!("inventory.{}", CrudAction::Get.as_str());
    let id: String = sqlx::query(AssertSqlSafe(read_sql(&get)?))
        .bind("A2-active")
        .fetch_one(&mut reader)
        .await?
        .try_get("id")?;
    assert_eq!(id, "A2-active");
    let query = format!("inventory.{}", CrudAction::Query.as_str());
    let ids = sqlx::query(AssertSqlSafe(read_sql(&query)?))
        .bind(None::<DateTime<Utc>>)
        .bind(None::<String>)
        .bind(i64::from(PAGE_SIZE))
        .fetch_all(&mut reader)
        .await?
        .into_iter()
        .map(|row| row.try_get::<String, _>("id"))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(ids.contains(&id));

    let current = read_sql("inventory.current")?;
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
    assert_eq!(row.try_get::<String, _>("item_name!")?, "Test");
    assert_eq!(row.try_get::<String, _>("facility_number!")?, "A1");
    assert_eq!(row.try_get::<Option<String>, _>("item_revision?")?, None);
    assert!(row.try_get::<bool, _>("available!")?);

    let missing = Some(Uuid::nil());
    let status: i32 = row.try_get("status_id!")?;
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

    let item: Uuid = row.try_get("item_id!")?;
    let facility: Uuid = row.try_get("facility_id!")?;
    let location: Uuid = row.try_get("location_id!")?;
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
