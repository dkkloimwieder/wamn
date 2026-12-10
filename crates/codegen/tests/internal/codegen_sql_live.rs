use serde_json::{Value, json};
use sqlx::Row as _;
use wamn_component_policy::PackageManifest;
use wamn_guest::data_access::{
    Page,
    cursor::{
        Direction,
        id::{decode_with_id, encode_with_id},
    },
};
use wamn_package::manifest::CursorDirection;

use super::{GenerationInput, StatementTransactionality, derive_model, sql_corpus};

use wamn_scalar::SqlValueType;
use wamn_schema::ir::{CatalogIr, Column, Constraint, Table};

fn generated_sql(
    catalog: &CatalogIr,
    operations: &Value,
    min_lengths: &Value,
    statement: &str,
) -> String {
    let table = &catalog.tables()[0];
    let relation = table.name();
    let path = format!("generated/sql/{relation}/{statement}.sql");
    let has_created_at = table
        .columns()
        .iter()
        .any(|column| column.name() == "created_at");
    let mut manifest = json!({
        "package": {"id": "fixture", "version": "1.0.0"},
        "models": {(relation): {
            "schema": table.schema(), "table": relation, "owner": "fixture",
            "default_sort": {"field": if has_created_at { "created_at" } else { "id" }, "direction": "ascending"},
            "audit_log": {"columns": if has_created_at { vec!["created_at"] } else { vec![] }, "retention": "none"},
            "min_lengths": min_lengths,
            "operations": operations
        }},
        "connections": {}, "components": {"fixture": {}}
    });
    if operations.get("delete").is_some() {
        manifest["models"][relation]["delete_mode"] = json!("hard");
    }
    let mut manifest =
        PackageManifest::parse_authored(&serde_json::to_vec(&manifest).unwrap()).unwrap();
    derive_model(catalog, &mut manifest, &[], &[]).unwrap();
    let transactionality = StatementTransactionality::default();
    let input = GenerationInput::new(catalog, &[], &transactionality);
    let corpus = sql_corpus(&input, &manifest).unwrap();
    std::str::from_utf8(&corpus.statements[&path])
        .unwrap()
        .to_owned()
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn exact_filters_accept_each_non_text_column_type() -> anyhow::Result<()> {
    const DATABASE: &str = "exact_filters";
    let server = wamn_test_infrastructure::containers::start_postgres().await?;
    let database = server.create_database(DATABASE).await?;
    let admin = wamn_postgres::pool(database.as_str(), 1).await?;
    sqlx::raw_sql(
        r"CREATE TABLE filter_row (
            id uuid CONSTRAINT filter_row_id_not_null NOT NULL CONSTRAINT filter_row_id_pkey PRIMARY KEY,
            flag boolean, small_number int4, large_number int8, ratio float8,
            payload bytea, amount numeric, moment timestamptz, reference uuid
        );
        INSERT INTO filter_row VALUES
            ('00000000-0000-0000-0000-000000000001', true, 42, 9007199254740993, 'Infinity',
             '\x00ff', 0.123456789012345678901, '2026-12-05T00:00:00Z',
             '00000000-0000-0000-0000-000000000003'),
            ('00000000-0000-0000-0000-000000000002', false, 43, 9007199254740992, 1.5,
             '\x00fe', 0.123456789012345678902, '2026-12-05T00:00:01Z',
             '00000000-0000-0000-0000-000000000004');
        INSERT INTO filter_row (id, ratio) VALUES ('00000000-0000-0000-0000-000000000003', 1.25);",
    )
    .execute(&admin)
    .await?;
    let catalog =
        crate::catalog::read_catalog_excluding_relations(&admin, &["public"], &[]).await?;
    let observer = wamn_test_infrastructure::database::observer_url(&server, DATABASE).await?;
    let package = exact_filter_package(&catalog)?;
    let consumer = compile_exact_filter_consumer(&package)?;
    for filter in package.operations["filter_row.query"]
        .input
        .filters
        .as_ref()
        .unwrap()
    {
        let output = std::process::Command::new(consumer.path().join("consumer"))
            .arg(&filter.field)
            .env("DATABASE_URL", observer.as_str())
            .output()?;
        assert!(
            output.status.success(),
            "generated query for {} failed: {}",
            filter.field,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

fn exact_filter_package(catalog: &CatalogIr) -> anyhow::Result<super::GeneratedPackage> {
    let table = catalog.table("public", "filter_row").unwrap();
    let filters = table
        .columns()
        .iter()
        .filter(|column| column.name() != "id")
        .map(|column| json!({"field": column.name()}))
        .collect::<Vec<_>>();
    let manifest = json!({
        "package": {"id": "fixture", "version": "1.0.0"},
        "models": {"filter_row": {
            "schema": "public", "table": "filter_row", "owner": "fixture",
            "default_sort": {"field": "id", "direction": "ascending"},
            "audit_log": {"columns": [], "retention": "none"},
            "operations": {"query": {
                "permission": "filter_row.query", "result": "page", "filters": filters,
            }},
        }},
        "components": {"fixture": {}}, "connections": {},
    });
    Ok(super::generation_fixture::run(catalog, &manifest, &[])?)
}

// Compile the actual generated adapter and data code for a native consumer.
fn compile_exact_filter_consumer(
    package: &super::GeneratedPackage,
) -> anyhow::Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    for file in package.files() {
        let path = root.path().join(file.path());
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, file.bytes())?;
    }
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let wit = repo.join("wit");
    let source = root.path().join("consumer.rs");
    std::fs::write(
        &source,
        format!(
            r#"#[path = {:?}]
            mod database_values;
            wit_bindgen::generate!({{
                world: "fixture:generated/generated",
                path: [{:?}, {:?}, "generated/wit"],
                generate_all,
                async: true,
            }});
            {}"#,
            repo.join("crates/plugin/src/operation_sql/values.rs"),
            wit.join("wamn-node"),
            wit.join("wamn-postgres"),
            include_str!("../common/exact_filter_consumer.rs"),
        ),
    )?;
    // Only the native builds of bytes, url (serde) and rustls (logging) have these features.
    let (libraries, dependencies) = super::sql_layout_tests::guest_artifacts(&[
        ("bytes", Some("serde")),
        ("chrono", Some("serde")),
        ("rustls", Some("logging")),
        ("serde_json", Some("alloc")),
        ("sqlx", None),
        ("tokio", Some("macros")),
        ("tokio_postgres", Some("with-serde_json-1")),
        ("tokio_postgres_rustls", None),
        ("url", Some("serde")),
        ("uuid", Some("v4")),
        ("wamn_guest", None),
        ("wamn_postgres", None),
        ("wamn_scalar", None),
        ("wit_bindgen", None),
    ]);
    super::sql_layout_tests::compile_guest_source(&source, &libraries, &dependencies, &[]);
    Ok(root)
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn create_returns_database_generated_integer_ids() {
    use wamn_schema::ir::{ColumnGeneration, IdentityMode};
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();

    let mut client = wamn_postgres::connect(database.as_str()).await.unwrap();

    for (ty, sql_type, expected) in [
        (SqlValueType::Int32, "int4", "2147483647"),
        (SqlValueType::Int64, "int8", "9007199254740993"),
    ] {
        for (generation, mode) in [
            (format!("DEFAULT {expected}"), None),
            (
                format!("GENERATED ALWAYS AS IDENTITY (START WITH {expected})"),
                Some(IdentityMode::Always),
            ),
            (
                format!("GENERATED BY DEFAULT AS IDENTITY (START WITH {expected})"),
                Some(IdentityMode::ByDefault),
            ),
        ] {
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "CREATE TABLE key_row (id {sql_type} {generation} PRIMARY KEY, label text DEFAULT 'default');"
            ))).execute(&mut client).await.map(drop).unwrap();
            let table = Table::new(
                "public",
                "key_row",
                vec![
                    Column::new(
                        "id",
                        ty,
                        false,
                        mode.is_none().then(|| expected.into()),
                        mode.map(|mode| ColumnGeneration::Identity { mode }),
                    ),
                    Column::new("label", SqlValueType::Text, true, None, None),
                ],
                vec![Constraint::primary_key("key_row_pkey", ["id"]).unwrap()],
                Vec::new(),
            );
            let sql = generated_sql(
                &CatalogIr::new(vec![table]),
                &json!({
                    "create": {"permission": "key_row.create", "result": "one", "writable_fields": ["label"]}
                }),
                &json!({}),
                "create",
            );
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("PREPARE create_row AS {sql}")))
                .execute(&mut client)
                .await
                .map(drop)
                .unwrap();
            let rows = sqlx::raw_sql("EXECUTE create_row('supplied')")
                .fetch_all(&mut client)
                .await
                .unwrap();
            let row = rows.first().unwrap();
            let actual = if ty == SqlValueType::Int32 {
                i64::from(row.get::<i32, _>("id"))
            } else {
                row.get::<i64, _>("id")
            };
            assert_eq!(actual, expected.parse::<i64>().unwrap());
            sqlx::raw_sql("DEALLOCATE create_row; DROP TABLE key_row;")
                .execute(&mut client)
                .await
                .map(drop)
                .unwrap();
        }
    }
    drop(client);
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn query_seeks_and_pages_tied_values_in_both_directions() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    let mut client = wamn_postgres::connect(database.as_str())
        .await
        .expect("connect to the query test database");

    sqlx::raw_sql(sqlx::AssertSqlSafe(
        ("CREATE TABLE page_row (id uuid PRIMARY KEY, rank bigint NOT NULL, created_at timestamptz NOT NULL DEFAULT now());
             CREATE INDEX page_row_rank_id ON page_row (rank, id);
             INSERT INTO page_row (id, rank) SELECT lpad(n::text, 32, '0')::uuid, n / 100
             FROM generate_series(1, 4000) AS n;
             ANALYZE page_row;")
            .to_string(),
    ))
    .execute(&mut client)
    .await
    .map(drop)
    .expect("seed ordered rows with tied sort values");
    let table = Table::new(
        "public",
        "page_row",
        vec![
            Column::new("id", SqlValueType::Uuid, false, None, None),
            Column::new("rank", SqlValueType::Int64, false, None, None),
            Column::new("created_at", SqlValueType::Timestamptz, false, None, None),
        ],
        vec![Constraint::primary_key("page_row_pkey", ["id"]).unwrap()],
        Vec::new(),
    );
    let catalog = CatalogIr::new(vec![table]);
    let operations = json!({"query": {
        "permission": "page_row.query", "result": "page",
        "sort": {"fields": ["created_at", "rank"], "directions": ["ascending", "descending"]},
        "display_field": "rank"
    }});
    for direction in [CursorDirection::Ascending, CursorDirection::Descending] {
        let ascending = matches!(direction, CursorDirection::Ascending);
        let suffix = if ascending { "ascending" } else { "descending" };
        let sql = generated_sql(
            &catalog,
            &operations,
            &json!({}),
            &format!("query_rank_{suffix}"),
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("PREPARE page AS {sql}")))
            .execute(&mut client)
            .await
            .map(drop)
            .expect("prepare the generated query");
        let mut cursor = "NULL, NULL".to_owned();
        for offset in (0_u32..126).step_by(21) {
            let rows = sqlx::raw_sql(sqlx::AssertSqlSafe(format!("EXECUTE page({cursor}, 21)")))
                .fetch_all(&mut client)
                .await
                .expect("read a generated page");
            let ids = rows
                .iter()
                .map(|row| {
                    row.get::<uuid::Uuid, _>("id")
                        .simple()
                        .to_string()
                        .parse::<u32>()
                        .unwrap()
                })
                .collect::<Vec<_>>();
            let expected = if ascending {
                (offset + 1..=offset + 21).collect::<Vec<_>>()
            } else {
                (4000 - offset - 20..=4000 - offset).rev().collect()
            };
            assert_eq!(
                ids, expected,
                "pages must neither skip nor repeat tied rows"
            );
            let last = rows.last().expect("a full page");
            cursor = format!(
                "{}, '{}'",
                last.get::<i64, _>("rank"),
                last.get::<uuid::Uuid, _>("id")
            );
        }
        let plan: serde_json::Value = sqlx::query("EXPLAIN (ANALYZE, FORMAT JSON) EXECUTE page(20, '00000000-0000-0000-0000-000000002000', 21)").fetch_one(&mut client)
            .await
            .expect("measure a page that starts inside the index")
            .get(0);
        assert!(scanned_rows(&plan[0]["Plan"]) <= 21.0, "{plan}");
        sqlx::raw_sql("DEALLOCATE page")
            .execute(&mut client)
            .await
            .map(drop)
            .unwrap();
    }
    drop(client);
}

fn scanned_rows(plan: &serde_json::Value) -> f64 {
    if plan["Relation Name"] == "page_row" {
        return plan["Actual Rows"].as_f64().unwrap()
            + plan["Rows Removed by Filter"].as_f64().unwrap_or(0.0);
    }
    plan["Plans"]
        .as_array()
        .map_or(0.0, |plans| plans.iter().map(scanned_rows).sum())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn text_keys_support_crud_and_tied_page_order() {
    const PAGE_SIZE: u16 = 2;
    const DATABASE: &str = "tests";
    const SORT: &str = "rank";

    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    // Give the database a different default collation from the key column.
    let mut admin = wamn_postgres::connect(server.admin_url()).await.unwrap();
    wamn_test_infrastructure::database::execute(
        &mut admin,
        &format!(
            "CREATE DATABASE {DATABASE} TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'en-US'"
        ),
    )
    .await
    .unwrap();
    drop(admin);
    let database =
        wamn_test_infrastructure::database::database_admin_url(&server, DATABASE).unwrap();
    let mut client = wamn_postgres::connect(database.as_str()).await.unwrap();
    sqlx::raw_sql(
        r#"CREATE TABLE key_row (
            id varchar(64) COLLATE "C"
                CONSTRAINT key_row_id_not_null NOT NULL
                CONSTRAINT key_row_id_pkey PRIMARY KEY
                CONSTRAINT key_row_id_check CHECK (char_length(btrim(id)) >= 1),
            rank bigint CONSTRAINT key_row_rank_not_null NOT NULL,
            row_version bigint CONSTRAINT key_row_row_version_not_null NOT NULL
        );"#,
    )
    .execute(&mut client)
    .await
    .unwrap();
    let mut entries = [
        (1_i64, "sku'02"),
        (1, "SKU-10"),
        (1, "sku/2"),
        (2, "sku_3"),
        (2, "SKU.01"),
        (2, "SKU-02"),
    ];
    for (rank, id) in entries {
        sqlx::query("INSERT INTO key_row (id, rank, row_version) VALUES ($1, $2, 1)")
            .bind(id)
            .bind(rank)
            .execute(&mut client)
            .await
            .unwrap();
    }
    let pool = wamn_postgres::pool(database.as_str(), 1).await.unwrap();
    let catalog = crate::catalog::read_catalog_excluding_relations(&pool, &["public"], &[])
        .await
        .unwrap();
    pool.close().await;
    let operations = json!({
        "get": {"permission": "key_row.get", "result": "one"},
        "update": {"permission": "key_row.update", "result": "one",
                   "writable_fields": ["rank"], "revision_field": "row_version"},
        "delete": {"permission": "key_row.delete", "result": "one",
                   "revision_field": "row_version"},
        "query": {"permission": "key_row.query", "result": "page",
                  "sort": {"fields": ["id", "rank"], "directions": ["ascending", "descending"]}}
    });
    let generated_sql =
        |statement: &str| generated_sql(&catalog, &operations, &json!({"id": 1}), statement);
    let (rank, id) = entries[0];
    let mut observer = wamn_test_infrastructure::database::observer(&server, DATABASE)
        .await
        .unwrap();
    let get = generated_sql("get");
    let row = sqlx::query(sqlx::AssertSqlSafe(get.as_str()))
        .bind(id)
        .fetch_one(&mut observer)
        .await
        .unwrap();
    assert_eq!(
        (row.get::<i64, _>("rank"), row.get::<&str, _>("id")),
        (rank, id)
    );

    entries.sort_unstable();
    for direction in [Direction::Ascending, Direction::Descending] {
        if direction == Direction::Descending {
            entries.reverse();
        }
        let suffix = direction.as_str();
        let query = generated_sql(&format!("query_{SORT}_{suffix}"));
        let mut cursor: Option<String> = None;
        let mut expected_pages = entries.chunks(usize::from(PAGE_SIZE)).peekable();
        while let Some(expected) = expected_pages.next() {
            let (cursor_rank, cursor_id) = cursor.as_deref().map_or((None, None), |cursor| {
                let (rank, id) = decode_with_id::<i64, String>(cursor, SORT, direction).unwrap();
                (Some(rank), Some(id))
            });
            let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
                .bind(cursor_rank)
                .bind(cursor_id.as_deref())
                .bind(i64::from(PAGE_SIZE) + 1)
                .fetch_all(&mut observer)
                .await
                .unwrap()
                .into_iter()
                .map(|row| (row.get::<i64, _>(SORT), row.get::<String, _>("id")))
                .collect::<Vec<_>>();
            let (page, next) = Page::new(rows, i64::from(PAGE_SIZE), |(rank, id)| {
                encode_with_id(SORT, direction, rank, id)
            })
            .unwrap()
            .into_parts();
            assert!(
                page.iter()
                    .map(|(rank, id)| (*rank, id.as_str()))
                    .eq(expected.iter().copied()),
                "{suffix}: expected {expected:?}, got {page:?}"
            );
            assert_eq!(next.is_some(), expected_pages.peek().is_some());
            cursor = next;
        }
    }

    let update = generated_sql("update");
    let revision = row.get::<i64, _>("row_version");
    let new_rank = rank + 10;
    let updated = sqlx::query(sqlx::AssertSqlSafe(update))
        .bind(id)
        .bind(revision)
        .bind(true)
        .bind(new_rank)
        .fetch_one(&mut client)
        .await
        .unwrap();
    assert_eq!(updated.get::<&str, _>("outcome"), "updated");
    assert_eq!(updated.get::<&str, _>("id"), id);
    assert_eq!(updated.get::<i64, _>("rank"), new_rank);
    let new_revision = updated.get::<i64, _>("row_version");
    assert_eq!(new_revision, revision + 1);

    let delete = generated_sql("delete");
    let deleted = sqlx::query(sqlx::AssertSqlSafe(delete.as_str()))
        .bind(id)
        .bind(new_revision)
        .fetch_one(&mut client)
        .await
        .unwrap();
    assert_eq!(deleted.get::<&str, _>("outcome"), "deleted");
    assert!(
        sqlx::query(sqlx::AssertSqlSafe(get))
            .bind(id)
            .fetch_optional(&mut observer)
            .await
            .unwrap()
            .is_none()
    );
    let missing = sqlx::query(sqlx::AssertSqlSafe(delete))
        .bind(id)
        .bind(new_revision)
        .fetch_one(&mut client)
        .await
        .unwrap();
    assert_eq!(missing.get::<&str, _>("outcome"), "not_found");
}
