//! Live PostgreSQL tests of `wamn build` (docs/operations/building.md#wamn-build).
//!
//! Each test copies the platform fixture, without its committed `generated/`,
//! into a directory of its own and builds it against a server of its own. The
//! build creates and drops its own verification database there.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sqlx::Row as _;
use tempfile::TempDir;
use wamn_build_output::COMPILED_MANIFEST_NAME;
use wamn_codegen::build::{
    BuildRequest, DescribeMode, generate_prepared, package_output, prepare_source,
};
use wamn_component_policy::PackageManifest;

async fn generate(request: &BuildRequest<'_>) -> anyhow::Result<()> {
    let source = prepare_source(&request.package_root)?;
    generate_prepared(request, &source, &[], None).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires: docker"]
async fn concurrent_builds_initialize_history_on_one_server() -> anyhow::Result<()> {
    use std::time::Duration;

    let server = wamn_test_infrastructure::containers::start_postgres().await?;
    let first = server.create_database("first").await?;
    let second = server.create_database("second").await?;
    let mut admin = wamn_postgres::connect(first.as_str()).await?;

    // Hold both creators after their absence tests, before either role insert.
    sqlx::raw_sql("BEGIN; LOCK TABLE pg_catalog.pg_authid IN SHARE MODE")
        .execute(&mut admin)
        .await
        .map(drop)?;
    let first_workspace = fixture_workspace("concurrent-first");
    let second_workspace = fixture_workspace("concurrent-second");
    let first_package = fixture_package(&first_workspace);
    let second_package = fixture_package(&second_workspace);
    let first_output = first_workspace.path().join("target/wamn");
    let second_output = second_workspace.path().join("target/wamn");
    let first_request = BuildRequest::new(
        &first_package,
        &first_output,
        DescribeMode::Refresh(first.as_str()),
    );
    let second_request = BuildRequest::new(
        &second_package,
        &second_output,
        DescribeMode::Refresh(second.as_str()),
    );
    let unlock = async {
        let waiting = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let waiting: i64 = sqlx::query(
                    "SELECT count(*) FROM pg_locks WHERE relation='pg_catalog.pg_authid'::regclass \
                         AND mode='RowExclusiveLock' AND NOT granted",
                )
                .fetch_one(&mut admin)
                .await?
                .get(0);
                if waiting == 2 {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        sqlx::raw_sql("COMMIT")
            .execute(&mut admin)
            .await
            .map(drop)?;
        waiting??;
        Ok::<_, anyhow::Error>(())
    };
    let (first_result, second_result, unlocked) =
        tokio::join!(generate(&first_request), generate(&second_request), unlock,);
    unlocked?;
    first_result?;
    second_result?;
    drop(admin);
    Ok(())
}

/// Copy the fixture and its overlay into one temporary directory.
fn fixture_workspace(name: &str) -> TempDir {
    let workspace = tempfile::Builder::new()
        .prefix(name)
        .tempdir()
        .expect("create the build test workspace");
    for (source, package) in [
        (
            wamn_fixture_package::package_root(),
            wamn_fixture_package::PACKAGE_ID,
        ),
        (
            wamn_fixture_package::overlay_root(),
            wamn_fixture_package::OVERLAY_PACKAGE_ID,
        ),
    ] {
        copy_source(&source, &workspace.path().join(package));
    }
    workspace
}

fn fixture_package(workspace: &TempDir) -> PathBuf {
    workspace.path().join(wamn_fixture_package::PACKAGE_ID)
}

fn edit_manifest(workspace: &TempDir, from: &str, to: &str) {
    let path = fixture_package(workspace).join("wamn.k");
    let source = fs::read_to_string(&path).expect("read the fixture wamn.k");
    fs::write(&path, source.replace(from, to)).expect("write the fixture wamn.k");
}

/// Copy a package's source tree: everything except build output.
fn copy_source(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create the package copy");
    for entry in fs::read_dir(source).expect("read the package") {
        let entry = entry.expect("read a package entry");
        let name = entry.file_name();
        if name == "generated" || name == "target" {
            continue;
        }
        let from = entry.path();
        let to = target.join(&name);
        if entry.file_type().expect("inspect a package entry").is_dir() {
            copy_source(&from, &to);
        } else {
            fs::copy(&from, &to).expect("copy a package file");
        }
    }
}

/// Every file below `root`, by its path relative to `root`.
async fn build(package: &Path, output_root: &Path, database: &str) -> anyhow::Result<Value> {
    generate(&BuildRequest::new(
        package,
        output_root,
        DescribeMode::Refresh(database),
    ))
    .await?;
    let path = package_output(
        output_root,
        &wamn_fixture_package::PACKAGE_ID
            .parse()
            .expect("valid fixture name"),
    )
    .join(COMPILED_MANIFEST_NAME);
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn statement<'a>(manifest: &'a Value, operation: &str, name: &str) -> &'a Value {
    &manifest["custom_operations"][operation]["statements"][name]
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn refresh_describes_control_relations() -> anyhow::Result<()> {
    let server = wamn_test_infrastructure::containers::start_postgres().await?;
    let database = server.create_database("tests").await?;
    let workspace = fixture_workspace("control-relations");
    let package = fixture_package(&workspace);
    fs::write(
        package.join("command/number/issue/count_widgets.sql"),
        "SELECT package_id FROM wamn_entity
         WHERE NOT EXISTS (SELECT relation_id FROM wamn_cdc_exclusion)",
    )?;
    build(
        &package,
        &workspace.path().join("target"),
        database.as_str(),
    )
    .await?;
    Ok(())
}

/// R10(2) and R10(3): the copy holds no generated verifier, so pass one
/// describes without one; two builds give the same bytes and build records; the
/// manifest is canonical and hashed once; an overlay records its base.
/// §6.1 row 3 with the owner's nullability rule (wamn-00rts.3): a left-out
/// type is derived; a nullable declaration over a column that SQLx says cannot
/// be null is kept; a not-null declaration over a column that SQLx says can be
/// null is refused.
#[tokio::test]
#[ignore = "requires: docker"]
async fn statement_types_are_derived_and_nullability_only_widens() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();

    let accepted = fixture_workspace("accepted");
    let archive_sql = fixture_package(&accepted).join("command/widget/archive/archive.sql");
    let sql = fs::read_to_string(&archive_sql).unwrap();
    fs::write(
        &archive_sql,
        sql.replace(
            "SELECT id, edit_version, note",
            r#"SELECT id, edit_version AS "edit_version?", note"#,
        ),
    )
    .unwrap();
    let manifest = build(
        &fixture_package(&accepted),
        &accepted.path().join("target"),
        database.as_str(),
    )
    .await
    .expect("build with a left-out type and a nullable declaration over NOT NULL");
    let record_batch = statement(&manifest, "widget.record_batch", "find_widget");
    assert_eq!(record_batch["row"][0]["type"], "uuid");
    let archive = statement(&manifest, "widget.archive", "archive");
    assert_eq!(archive["row"][1]["name"], "edit_version");
    assert_eq!(archive["row"][1]["type"], "int32");
    assert_eq!(archive["row"][1]["nullable"], true);

    let refused = fixture_workspace("refused");
    let archive_sql = fixture_package(&refused).join("command/widget/archive/archive.sql");
    let sql = fs::read_to_string(&archive_sql).unwrap();
    fs::write(
        &archive_sql,
        sql.replace(
            "SELECT id, edit_version, note",
            r#"SELECT id, edit_version, note AS "note!""#,
        ),
    )
    .unwrap();
    let _error = build(
        &fixture_package(&refused),
        &refused.path().join("target"),
        database.as_str(),
    )
    .await
    .expect_err("a not-null declaration on a nullable column was accepted");
}

/// The columns of the projection view, with the expression that computes each.
const PROJECTION_VIEW: [(&str, &str); 4] = [
    ("id", "id"),
    ("code", "code"),
    ("edit_version", "edit_version"),
    ("attributes", "to_jsonb(widget)"),
];

fn projection_view_workspace(name: &str) -> TempDir {
    let workspace = fixture_workspace(name);
    let migration = fixture_package(&workspace).join("migrations/0001_initial.sql");
    let sql = fs::read_to_string(&migration).unwrap();
    let columns = PROJECTION_VIEW
        .iter()
        .map(|(column, expression)| format!("{expression} AS {column}"))
        .collect::<Vec<_>>()
        .join(", ");
    fs::write(
        migration,
        format!(
            "{sql}\nCREATE VIEW inventory.widget_screen AS SELECT {columns} FROM inventory.widget;\n"
        ),
    )
    .unwrap();
    let selected = PROJECTION_VIEW
        .iter()
        .map(|(column, _)| format!(r#"{column} AS "{column}!""#))
        .collect::<Vec<_>>()
        .join(", ");
    fs::write(
        fixture_package(&workspace).join("query/widget/list/list.sql"),
        format!("SELECT {selected} FROM widget_screen ORDER BY id;"),
    )
    .unwrap();
    workspace
}

fn authored_changes_workspace(name: &str, definition: &str) -> TempDir {
    let workspace = fixture_workspace(name);
    edit_manifest(
        &workspace,
        "\"widget.list\" = manifest.Projection(\"widget.list\") {",
        "\"widget.list\" = manifest.Projection(\"widget.list\") {\n            changes = True",
    );
    edit_manifest(
        &workspace,
        "audit_log = {columns = [\"created_at\"]}",
        "audit_log = {columns = [\"created_at\"], retention = \"P30D\"}",
    );
    fs::write(fixture_package(&workspace).join("migrations/0002_changes.sql"), format!(
        "ALTER TABLE inventory.widget ADD COLUMN tag_id uuid CONSTRAINT widget_tag_id_fkey REFERENCES inventory.widget_tag(id);\n\
         CREATE VIEW inventory.widget_screen AS {definition};\n"
    )).unwrap();
    fs::write(
        fixture_package(&workspace).join("query/widget/list/list.sql"),
        r#"SELECT id AS "id!", code AS "code!", edit_version AS "edit_version!", attributes AS "attributes!" FROM widget_screen ORDER BY id;"#,
    )
    .unwrap();
    workspace
}

const ORDER_LINE_VIEW: &str = "SELECT line.id, line.code, line.edit_version,
    to_jsonb(line) AS attributes, line.maker_id, line.tag_id
    FROM inventory.widget AS line
    JOIN inventory.widget_maker AS orders ON orders.id = line.maker_id
    JOIN inventory.widget_tag AS items ON items.id = line.tag_id";

async fn authored_changes_build(database: &url::Url, workspace: &TempDir) -> anyhow::Result<()> {
    let output_root = workspace.path().join("target/wamn");
    generate(&BuildRequest::new(
        &fixture_package(workspace),
        &output_root,
        DescribeMode::Refresh(database.as_str()),
    ))
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn authored_changes_refuses_a_one_to_many_view_without_grouping() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    let workspace = authored_changes_workspace("changes-many", "SELECT orders.id, orders.name AS code,
        orders.edit_version::int4 AS edit_version, to_jsonb(orders) AS attributes
        FROM inventory.widget_maker AS orders JOIN inventory.widget AS line ON line.maker_id = orders.id");
    edit_manifest(
        &workspace,
        "lists = {\"model\" = \"widget\", \"key_field\" = [\"id\"], \"display_field\" = \"code\"}",
        "lists = {model = \"widget_maker\", key_field = \"id\", display_field = \"code\"}",
    );
    authored_changes_build(&database, &workspace)
        .await
        .unwrap_err();
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn authored_changes_refuses_a_base_table_without_a_link() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    let workspace = authored_changes_workspace("changes-no-link", "SELECT line.id, line.code, line.edit_version,
        to_jsonb(items) AS attributes FROM inventory.widget AS line CROSS JOIN inventory.widget_tag AS items");
    authored_changes_build(&database, &workspace)
        .await
        .unwrap_err();
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn authored_changes_refuses_statement_tables_and_joins() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    for (name, sql) in [
        (
            "table",
            "SELECT id, code, edit_version, to_jsonb(widget) AS attributes FROM widget",
        ),
        (
            "join",
            "SELECT screen.id, screen.code, screen.edit_version, screen.attributes FROM widget_screen AS screen JOIN widget ON widget.id = screen.id",
        ),
    ] {
        let workspace =
            authored_changes_workspace(&format!("changes-statement-{name}"), ORDER_LINE_VIEW);
        fs::write(
            fixture_package(&workspace).join("query/widget/list/list.sql"),
            sql,
        )
        .unwrap();
        authored_changes_build(&database, &workspace)
            .await
            .unwrap_err();
    }
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn authored_changes_refuses_statement_grouping_windows_and_limits() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    for (name, sql) in [
        (
            "group",
            "SELECT id, code, edit_version, attributes FROM widget_screen GROUP BY id, code, edit_version, attributes",
        ),
        (
            "limit",
            "SELECT id, code, edit_version, attributes FROM widget_screen LIMIT 5",
        ),
        (
            "window",
            "SELECT id, code, edit_version, to_jsonb(row_number() OVER ()) AS attributes FROM widget_screen",
        ),
    ] {
        let workspace =
            authored_changes_workspace(&format!("changes-statement-{name}"), ORDER_LINE_VIEW);
        fs::write(
            fixture_package(&workspace).join("query/widget/list/list.sql"),
            sql,
        )
        .unwrap();
        authored_changes_build(&database, &workspace)
            .await
            .unwrap_err();
    }
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn authored_changes_refuses_a_base_table_without_history() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    let workspace = authored_changes_workspace("changes-no-history", ORDER_LINE_VIEW);
    let original = r#"widget_tag = manifest.Model("widget_tag", _schema) {
            table = "widget_tag"
            owner = "platform_fixture"
            default_sort = {field = "id", direction = "ascending"}
            server_owned_fields = ["edit_version"]
            audit_log = {columns = [], retention = "P30D"}"#;
    edit_manifest(&workspace, original, &original.replace("P30D", "none"));
    authored_changes_build(&database, &workspace)
        .await
        .unwrap_err();
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn authored_changes_refuses_a_key_other_than_the_root_id() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    let workspace = authored_changes_workspace("changes-wrong-key", ORDER_LINE_VIEW);
    edit_manifest(
        &workspace,
        "lists = {\"model\" = \"widget\", \"key_field\" = [\"id\"], \"display_field\" = \"code\"}",
        "lists = {\"model\" = \"widget\", \"key_field\" = [\"code\"], \"display_field\" = \"code\"}",
    );
    authored_changes_build(&database, &workspace)
        .await
        .unwrap_err();
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires: docker"]
async fn projection_view_keeps_non_null_and_nullable_declarations() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    for nullable in [false, true] {
        let database = server
            .create_database(if nullable { "nullable" } else { "required" })
            .await
            .unwrap();
        let workspace = projection_view_workspace(if nullable {
            "view-nullable"
        } else {
            "view-required"
        });
        if nullable {
            let path = fixture_package(&workspace).join("query/widget/list/list.sql");
            let sql = fs::read_to_string(&path).unwrap();
            fs::write(&path, sql.replace('!', "?")).unwrap();
        }
        let output_root = workspace.path().join("target/wamn");
        generate(&BuildRequest::new(
            &fixture_package(&workspace),
            &output_root,
            DescribeMode::Refresh(database.as_str()),
        ))
        .await
        .expect("generate the projection over a migrated view");
        let output = package_output(
            &output_root,
            &wamn_fixture_package::PACKAGE_ID
                .parse()
                .expect("valid fixture name"),
        );
        let manifest: Value =
            serde_json::from_slice(&fs::read(output.join(COMPILED_MANIFEST_NAME)).unwrap())
                .unwrap();
        let projection = &manifest["custom_operations"]["widget.list"];
        assert_eq!(projection["statements"]["list"]["row"][1]["type"], "text");
        for field in projection["statements"]["list"]["row"].as_array().unwrap() {
            assert_eq!(field["nullable"], nullable, "{field}");
        }
        assert_eq!(projection["relations"][0]["table"], "widget_screen");
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires: docker"]
async fn read_tables_expand_views_and_omit_external_functions() -> anyhow::Result<()> {
    let server = wamn_test_infrastructure::containers::start_postgres().await?;
    let database = server.create_database("read_tables").await?;
    let workspace = projection_view_workspace("read-tables");
    let package = fixture_package(&workspace);
    let migration = package.join("migrations/0001_initial.sql");
    let sql = fs::read_to_string(&migration)?;
    fs::write(
        migration,
        format!(
            "{sql}\nCREATE FUNCTION inventory.visible_maker() RETURNS boolean LANGUAGE sql AS 'SELECT true';"
        ),
    )?;
    fs::write(
        package.join("query/widget_maker/list/list.sql"),
        "SELECT id, name FROM widget_maker WHERE visible_maker() ORDER BY name;",
    )?;
    let manifest = build(
        &package,
        &workspace.path().join("target/wamn"),
        database.as_str(),
    )
    .await?;
    let operations = &manifest["compiled_operations"];
    assert_eq!(
        operations["widget.list"]["operation"]["read_tables"],
        serde_json::json!([{"schema":"inventory","table":"widget"}])
    );
    assert!(
        operations["widget_maker.list"]["operation"]
            .as_object()
            .unwrap()
            .get("read_tables")
            .is_none()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn external_casts_and_domain_checks_omit_read_tables() -> anyhow::Result<()> {
    let server = wamn_test_infrastructure::containers::start_postgres().await?;
    let database = server.create_database("coercions").await?;
    for sql in [
        "CREATE TYPE inventory.label AS ENUM ('a');
         CREATE FUNCTION inventory.label_number(inventory.label) RETURNS integer LANGUAGE sql AS 'SELECT 1';
         CREATE CAST (inventory.label AS integer) WITH FUNCTION inventory.label_number(inventory.label) AS IMPLICIT;",
        "CREATE FUNCTION inventory.valid_label(text) RETURNS boolean LANGUAGE sql AS 'SELECT true';
         CREATE DOMAIN inventory.label AS text CHECK (inventory.valid_label(VALUE));",
        "CREATE OPERATOR inventory.=== (FUNCTION = pg_catalog.texteq, LEFTARG = text, RIGHTARG = text);
         CREATE DOMAIN inventory.label AS text CHECK (VALUE OPERATOR(inventory.===) 'a');",
    ] {
        let workspace = projection_view_workspace("coercions");
        let package = fixture_package(&workspace);
        let migration = package.join("migrations/0001_initial.sql");
        let initial = fs::read_to_string(&migration)?;
        fs::write(migration, format!("{initial}\n{sql}\n"))?;
        let manifest = build(
            &package,
            &workspace.path().join("target/wamn"),
            database.as_str(),
        )
        .await?;
        let operations = manifest["compiled_operations"].as_object().unwrap();
        assert!(operations.contains_key("widget.list"));
        for operation in operations.values() {
            let metadata = operation["operation"].as_object().unwrap();
            assert!(!metadata.contains_key("read_tables"));
        }
    }
    Ok(())
}

/// Owner declarations survive compilation at a caller-selected output root.
#[tokio::test]
#[ignore = "requires: docker"]
async fn overlay_builds_inherit_owner_fields_from_compiled_manifests() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();

    let workspace = fixture_workspace("inherited-fields");
    edit_manifest(
        &workspace,
        "audit_log = {columns = [\"created_at\"], retention = \"P30D\"}\n            # A hard delete:",
        "fields = {updated_by = {role = \"actor\"}}\n            audit_log = {columns = [\"created_at\", \"updated_at\", \"updated_by\"], retention = \"P30D\"}\n            # A hard delete:",
    );
    fs::write(
        fixture_package(&workspace).join("migrations/9999_actor.sql"),
        "ALTER TABLE inventory.widget
             ADD COLUMN updated_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP,
             ADD COLUMN updated_by uuid NOT NULL CONSTRAINT widget_updated_by_fkey
                 REFERENCES platform.\"user\" (id) ON DELETE RESTRICT;",
    )
    .unwrap();
    let output = workspace.path().join("selected-output");
    generate(&BuildRequest::new(
        &fixture_package(&workspace),
        &output,
        DescribeMode::Refresh(database.as_str()),
    ))
    .await
    .unwrap();
    let request = BuildRequest::new(
        &workspace
            .path()
            .join(wamn_fixture_package::OVERLAY_PACKAGE_ID),
        &output,
        DescribeMode::Refresh(database.as_str()),
    );
    let source = prepare_source(&request.package_root).unwrap();
    let base = source.bases().values().next().expect("fixture base");
    let base = package_output(&output, &base.package).join(COMPILED_MANIFEST_NAME);
    let base = PackageManifest::from_slice(&fs::read(base).unwrap()).unwrap();
    generate_prepared(&request, &source, &[base], None)
        .await
        .unwrap();
    let manifest: Value = serde_json::from_slice(
        &fs::read(
            package_output(
                &output,
                &wamn_fixture_package::OVERLAY_PACKAGE_ID
                    .parse()
                    .expect("valid fixture name"),
            )
            .join(COMPILED_MANIFEST_NAME),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["models"]["widget"]["fields"]["updated_by"]["role"],
        "actor"
    );
}

/// PostgreSQL describes the accessor's binds at the build interface.
#[tokio::test]
#[ignore = "requires: docker"]
async fn a_statement_takes_exactly_the_parameters_its_accessor_binds() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    for (label, path, sql) in [
        (
            "list-binds",
            "query/widget/list/list.sql",
            "SELECT id, code, edit_version, to_jsonb(widget) AS attributes FROM widget WHERE id = $1 ORDER BY id",
        ),
        (
            "archive-binds",
            "command/widget/archive/archive.sql",
            "SELECT id, edit_version, note FROM widget WHERE id = $1 AND edit_version = $2 FOR UPDATE",
        ),
    ] {
        let workspace = fixture_workspace(label);
        fs::write(fixture_package(&workspace).join(path), sql).unwrap();
        let request = BuildRequest::new(
            &fixture_package(&workspace),
            &workspace.path().join("output"),
            DescribeMode::Refresh(database.as_str()),
        );
        assert!(generate(&request).await.is_err());
    }
}

/// A declaration-only change appends a history migration without changing released checksums.
#[tokio::test]
#[ignore = "requires: docker"]
async fn history_changes_append_immutable_versions_and_execute_during_build() -> anyhow::Result<()>
{
    let server = wamn_test_infrastructure::containers::start_postgres().await?;
    let database = server.create_database("tests").await?;
    let workspace = fixture_workspace("history-versions");
    let package = fixture_package(&workspace);
    let output = workspace.path().join("target/wamn");
    let request = BuildRequest::new(&package, &output, DescribeMode::Refresh(database.as_str()));
    generate(&request).await?;
    let directory = package_output(
        &output,
        &wamn_fixture_package::PACKAGE_ID
            .parse()
            .expect("valid fixture name"),
    );
    let original = sqlx::migrate::Migrator::new(directory.join("history")).await?;
    generate(&request).await?;
    let repeated = sqlx::migrate::Migrator::new(directory.join("history")).await?;
    assert!(
        original
            .iter()
            .map(|migration| (&migration.version, &migration.checksum))
            .eq(repeated
                .iter()
                .map(|migration| (&migration.version, &migration.checksum)))
    );
    let previous = original.iter().last().unwrap().version;
    let duplicate = package.join(format!("migrations/{previous:04}_duplicate.sql"));
    fs::write(&duplicate, "SELECT 1;")?;
    assert!(generate(&request).await.is_err());
    fs::remove_file(duplicate)?;

    let authored_version = previous + 2;
    fs::write(
        package.join(format!("migrations/{authored_version:04}_append.sql")),
        "SELECT 1;",
    )?;
    generate(&request).await?;
    fs::remove_dir_all(&output)?;
    let inserted = package.join(format!("migrations/{:04}_insert.sql", previous + 1));
    fs::write(&inserted, "SELECT 1;")?;
    assert!(generate(&request).await.is_err());
    fs::remove_file(inserted)?;

    let highest = wamn_postgres::package_migrations::migrator(&package)
        .await?
        .iter()
        .map(|migration| migration.version)
        .max()
        .unwrap();

    let path = package.join("wamn.k");
    let source = fs::read_to_string(&path)?;
    fs::write(
        path,
        source.replacen("retention = \"P30D\"", "retention = \"unlimited\"", 1),
    )?;
    generate(&request).await?;
    let changed = sqlx::migrate::Migrator::new(directory.join("history")).await?;
    for released in original.iter() {
        assert!(
            changed
                .iter()
                .any(|migration| migration.version == released.version
                    && migration.checksum == released.checksum)
        );
    }
    assert_eq!(changed.iter().last().unwrap().version, highest + 1);
    Ok(())
}
