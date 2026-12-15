//! Inventory operations through the deployed application.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, ensure};
use common::request::{self, read};
use common::{App, Observed, Routes};
use postgres_protocol::escape::escape_identifier;
use serde_json::{Value, json};
use sqlx::Row as _;
use wamn_number_pattern::{Counter, Part, Pattern, parse};
use wamn_package::sealed_operation_reference;
use wamn_routes::{HostOperation, HostRouteSet};

const PACKAGE: &str = "wamn_inventory";
const APP: &str = "wamn-inventory";
const OPEN: &str = "/inventory/open";
const CURRENT: &str = "/inventory/current";
const HISTORY: &str = "/inventory/history";
const TRANSACTION: &str = "/inventory/transaction";
const TRACE: &str = "/inventory/trace";
const ADJUST: &str = "/inventory/adjust";
const MOVE: &str = "/inventory/move";
const STATUS_CHANGE: &str = "/inventory/status-change";
const SPLIT: &str = "/inventory/split";
const MERGE: &str = "/inventory/merge";
const INVENTORY_SEQUENCE: &str = "inventory";
const TRANSACTION_SEQUENCE: &str = "inv_trx";
const PAST: &str = "2020-01-02T03:04:05Z";
const FUTURE: &str = "2999-01-02T03:04:05Z";

common::journey! {
    async fn inventory_open_posts_atomically_and_reads_text_ids() -> anyhow::Result<()> {
        let source = request::application(PACKAGE);
        let mut fresh = App::prepare_without_grant_cache(&source, APP).await.context("install current inventory in an empty environment")?;
        let actor = fresh.caller().to_string();
        exercise_inventory(&mut fresh, &source, &actor, &InventoryRecords::default()).await?;

        let previous = previous_inventory_source()?;
        let previous_migrations = inventory_source_migrations(&previous).await?;
        let current_migrations = inventory_source_migrations(&source).await?;
        let expected_new = current_migrations.iter()
            .filter(|(version, _)| !previous_migrations.contains_key(version))
            .map(|(version, checksum)| (*version, checksum)).collect::<BTreeMap<_, _>>();
        ensure!(!expected_new.is_empty(), "the upgrade package must introduce a migration");

        let mut upgraded = App::prepare_without_grant_cache(&previous, APP).await.context("deploy previous inventory")?;
        let (postings, lineage, labels) = post_before_upgrade(&upgraded.routes).await?;
        let mut database = upgraded.env.observe().await?;
        let baseline = inventory_records(&mut database).await?;
        let before = applied_inventory_migrations(&upgraded, &mut database).await?;
        drop(database);
        upgraded.env.deploy(&source, APP).await.context("upgrade inventory in the same environment")?;
        let actor = authorize_upgraded_caller(&mut upgraded, &source).await?;

        let mut database = upgraded.env.observe().await?;
        let after = applied_inventory_migrations(&upgraded, &mut database).await?;
        assert!(after.starts_with(&before), "upgrade preserves installed migrations");
        let installed = before.iter().map(|(version, checksum, _)| (*version, checksum))
            .collect::<BTreeMap<_, _>>();
        let previous = previous_migrations.iter().map(|(version, checksum)| (*version, checksum))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(installed, previous, "previous install uses the pinned package migrations");
        let applied_new = after[before.len()..].iter().map(|(version, checksum, _)| (*version, checksum))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(applied_new, expected_new, "upgrade applies exactly the new package migrations");
        assert_eq!(inventory_records(&mut database).await?, baseline);
        assert_reads_after_upgrade(&upgraded.routes, &mut database, &baseline, &postings, &lineage, &labels).await?;
        drop(database);
        exercise_inventory(&mut upgraded, &source, &actor, &baseline).await?;

        let upgraded_schema = inventory_schema(&mut upgraded.env.observe().await?).await?;
        let fresh_schema = inventory_schema(&mut fresh.env.observe().await?).await?;
        assert_eq!(upgraded_schema, fresh_schema);
        Ok(())
    }
}

fn previous_inventory_source() -> anyhow::Result<PathBuf> {
    let source = std::env::var_os("WAMN_INVENTORY_PREVIOUS_SOURCE")
        .map(PathBuf::from)
        .context("use WAMN_INVENTORY_PREVIOUS_SOURCE from cargo xtask prepare-tests")?;
    ensure!(
        source.ends_with(PACKAGE) && source.join("wamn.k").is_file(),
        "WAMN_INVENTORY_PREVIOUS_SOURCE must name the staged inventory package",
    );
    Ok(source)
}

#[derive(Debug, Default, PartialEq, serde::Deserialize)]
struct InventoryRecords {
    inventory: Vec<Value>,
    headers: Vec<Value>,
    effects: Vec<Value>,
}

async fn inventory_records(database: &mut Observed) -> anyhow::Result<InventoryRecords> {
    let records: sqlx::types::Json<InventoryRecords> = sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'inventory', to_jsonb(ARRAY(SELECT to_jsonb(stock)
                 || jsonb_build_object('quantity', stock.quantity::text)
                 FROM inv.inventory AS stock ORDER BY stock.id)),
             'headers', to_jsonb(ARRAY(SELECT to_jsonb(header) FROM inv.inv_trx AS header ORDER BY header.id)),
             'effects', to_jsonb(ARRAY(SELECT to_jsonb(effect)
                 || jsonb_build_object('src_quantity', effect.src_quantity::text, 'dst_quantity', effect.dst_quantity::text)
                 FROM inv.inv_trx_line AS effect ORDER BY effect.id)))",
    ).fetch_one(&mut database.connection).await?;
    Ok(records.0)
}

async fn applied_inventory_migrations(
    app: &App,
    database: &mut Observed,
) -> anyhow::Result<Vec<(i64, Vec<u8>, String)>> {
    let triple = &app.env.triple;
    let project = wamn_registry::project_env_key(&triple.org, &triple.project, &triple.env);
    let table = wamn_env::project_migration::history_table(&project, &PACKAGE.parse()?);
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT version, checksum, installed_on::text FROM {table} WHERE success ORDER BY version"
    ))).fetch_all(&mut database.connection).await?)
}

async fn inventory_source_migrations(source: &Path) -> anyhow::Result<BTreeMap<i64, Vec<u8>>> {
    let migrations = wamn_postgres::package_migrations::migrator(source).await
        .with_context(|| format!("read migrations from {}", source.display()))?;
    Ok(migrations.iter()
        .filter(|migration| migration.migration_type.is_up_migration())
        .map(|migration| (migration.version, migration.checksum.to_vec()))
        .collect())
}

async fn inventory_schema(database: &mut Observed) -> anyhow::Result<Vec<(String, String, String, Value)>> {
    Ok(sqlx::query_as(
        "WITH relations AS (
             SELECT relation.oid, relation.relname::text AS name, relation.relkind, relation.relpersistence,
                    relation.reloptions, relation.relacl, relation.relowner
             FROM pg_catalog.pg_class AS relation
             JOIN pg_catalog.pg_namespace AS namespace ON namespace.oid = relation.relnamespace
             WHERE namespace.nspname = 'inv' AND relation.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')
         ), app_triggers AS (
             SELECT relation.name, trigger_row.oid, trigger_row.tgname, trigger_row.tgenabled, trigger_row.tgfoid
             FROM relations AS relation
             JOIN pg_catalog.pg_trigger AS trigger_row ON trigger_row.tgrelid = relation.oid
             WHERE NOT trigger_row.tgisinternal
         ), app_functions AS (
             SELECT routine.oid, routine.proowner, routine.proacl, namespace.nspname::text AS schema_name,
                    routine.proname || '(' || pg_get_function_identity_arguments(routine.oid) || ')' AS signature
             FROM pg_catalog.pg_proc AS routine
             JOIN pg_catalog.pg_namespace AS namespace ON namespace.oid = routine.pronamespace
             WHERE routine.prokind IN ('f', 'w')
               AND (namespace.nspname = 'inv'
                    OR routine.oid IN (SELECT tgfoid FROM app_triggers))
         ), objects(category, relation_name, object_name, details) AS (
             SELECT 'relation', name, name,
                    jsonb_build_object('type', relkind, 'persistence', relpersistence,
                        'options', ARRAY(SELECT option FROM unnest(reloptions) AS option ORDER BY option),
                        'view', CASE WHEN relkind IN ('v', 'm') THEN pg_get_viewdef(oid, false) END)
             FROM relations
             WHERE relkind <> 'S'
             UNION ALL
             SELECT 'privilege', relation.name,
                    CASE WHEN entry.grantee = 0 THEN 'PUBLIC'
                         WHEN entry.grantee = relation.relowner THEN 'owner'
                         ELSE pg_get_userbyid(entry.grantee)::text END,
                    jsonb_build_object('grantee_is_owner', entry.grantee = relation.relowner,
                        'privilege', entry.privilege_type, 'grantable', entry.is_grantable)
             FROM relations AS relation
             CROSS JOIN LATERAL aclexplode(relation.relacl) AS entry
             UNION ALL
             SELECT 'column', relation.name, attribute.attname::text,
                    jsonb_build_object('position', attribute.attnum,
                        'type', format_type(attribute.atttypid, attribute.atttypmod),
                        'not_null', attribute.attnotnull, 'identity', attribute.attidentity,
                        'generated', attribute.attgenerated, 'collation', collation_row.collname,
                        'default', pg_get_expr(definition.adbin, definition.adrelid))
             FROM relations AS relation
             JOIN pg_catalog.pg_attribute AS attribute ON attribute.attrelid = relation.oid
             LEFT JOIN pg_catalog.pg_attrdef AS definition
                 ON definition.adrelid = relation.oid AND definition.adnum = attribute.attnum
             LEFT JOIN pg_catalog.pg_collation AS collation_row ON collation_row.oid = attribute.attcollation
             WHERE relation.relkind <> 'S' AND attribute.attnum > 0 AND NOT attribute.attisdropped
             UNION ALL
             SELECT 'constraint', relation.name, constraint_row.conname::text,
                    jsonb_build_object('type', constraint_row.contype, 'validated', constraint_row.convalidated,
                        'definition', pg_get_constraintdef(constraint_row.oid, false))
             FROM relations AS relation
             JOIN pg_catalog.pg_constraint AS constraint_row ON constraint_row.conrelid = relation.oid
             UNION ALL
             SELECT 'index', relation.name, index_relation.relname::text,
                    jsonb_build_object('unique', index_row.indisunique, 'valid', index_row.indisvalid,
                        'definition', pg_get_indexdef(index_row.indexrelid))
             FROM relations AS relation
             JOIN pg_catalog.pg_index AS index_row ON index_row.indrelid = relation.oid
             JOIN pg_catalog.pg_class AS index_relation ON index_relation.oid = index_row.indexrelid
             UNION ALL
             SELECT 'trigger', name, tgname::text,
                    jsonb_build_object('enabled', tgenabled, 'definition', pg_get_triggerdef(oid, false))
             FROM app_triggers
             UNION ALL
             SELECT 'function', schema_name, signature, jsonb_build_object('definition', pg_get_functiondef(oid))
             FROM app_functions
             UNION ALL
             SELECT 'function privilege', routine.schema_name, routine.signature,
                    jsonb_build_object('grantee', CASE WHEN entry.grantee = 0 THEN 'PUBLIC'
                        WHEN entry.grantee = routine.proowner THEN 'owner'
                        ELSE pg_get_userbyid(entry.grantee)::text END,
                        'grantee_is_owner', entry.grantee = routine.proowner,
                        'privilege', entry.privilege_type, 'grantable', entry.is_grantable)
             FROM app_functions AS routine
             CROSS JOIN LATERAL aclexplode(COALESCE(routine.proacl, acldefault('f', routine.proowner))) AS entry
             UNION ALL
             SELECT 'sequence', sequence_class.relname::text, sequence_class.relname::text,
                    jsonb_build_object('type', format_type(sequence.seqtypid, NULL),
                        'start', sequence.seqstart, 'increment', sequence.seqincrement,
                        'minimum', sequence.seqmin, 'maximum', sequence.seqmax,
                        'cache', sequence.seqcache, 'cycle', sequence.seqcycle,
                        'owner_schema', owner_schema.nspname, 'owner_table', owner_table.relname,
                        'owner_column', owner_column.attname)
             FROM pg_catalog.pg_sequence AS sequence
             JOIN pg_catalog.pg_class AS sequence_class ON sequence_class.oid = sequence.seqrelid
             JOIN pg_catalog.pg_namespace AS sequence_schema ON sequence_schema.oid = sequence_class.relnamespace
             LEFT JOIN pg_catalog.pg_depend AS dependency
                 ON dependency.classid = 'pg_catalog.pg_class'::regclass AND dependency.objid = sequence_class.oid
                 AND dependency.objsubid = 0 AND dependency.refclassid = 'pg_catalog.pg_class'::regclass
                 AND dependency.refobjsubid > 0 AND dependency.deptype IN ('a', 'i')
             LEFT JOIN pg_catalog.pg_class AS owner_table ON owner_table.oid = dependency.refobjid
             LEFT JOIN pg_catalog.pg_namespace AS owner_schema ON owner_schema.oid = owner_table.relnamespace
             LEFT JOIN pg_catalog.pg_attribute AS owner_column
                 ON owner_column.attrelid = owner_table.oid AND owner_column.attnum = dependency.refobjsubid
             WHERE sequence_schema.nspname = 'inv'
         )
         SELECT category, relation_name, object_name, details
         FROM objects ORDER BY category, relation_name, object_name, details",
    ).fetch_all(&mut database.connection).await?)
}

async fn post_before_upgrade(routes: &Routes) -> anyhow::Result<([Value; 5], [String; 2], StockLabels)> {
    let mut master = create_stock_inputs(routes, "PRE-").await?;
    let opened = success(routes.post(
        OPEN, open_request("previous-open", PAST, &master.reason, &master.lines),
    ).await?)?;
    let original = rows(&opened, "inventory")?.first().context("previous opening stock")?;
    let adjusted = success(routes.post(ADJUST, posting_input(
        "previous-adjust", Some(&master.reason), &[posting_line(original, "target_quantity", &json!("7.5"))],
    )).await?)?;
    let stock = posting_row(&adjusted, original)?;
    let location = read_value(routes, "/location/get", &json!({"id": stock["location_id"]})).await?;
    let destination = create(routes, "location", json!({
        "facility_id": location["facility_id"], "status_id": location["status_id"],
        "type_id": location["type_id"], "number": "A02",
    })).await?;
    master.labels.locations.push(destination.clone());
    let moved = success(routes.post(MOVE, posting_input(
        "previous-move", None, &[posting_line(stock, "dst_location_id", &destination["id"])],
    )).await?)?;
    let stock = posting_row(&moved, stock)?;
    let split = success(routes.post(SPLIT, split_input("previous-split", stock, "2.25")).await?)?;
    let source = posting_row(&split, stock)?;
    let source_id = field(source, "id")?;
    let child_id = split_child(&split, source_id)?;
    let child = rows(&split, "inventory")?.iter().find(|row| row["id"] == child_id)
        .context("previous split child row")?;
    let merged = success(routes.post(
        MERGE, merge_input("previous-merge", source, &[source, child], None),
    ).await?)?;
    let lineage = [source_id.to_owned(), child_id.to_owned()];
    Ok(([opened, adjusted, moved, split, merged], lineage, master.labels))
}

async fn authorize_upgraded_caller(app: &mut App, source: &Path) -> anyhow::Result<String> {
    let current: Value = serde_json::from_slice(&common::compiled_manifest(source)?)?;
    let tokens = common::fixture_operation_tokens(source)?;
    let env = &app.env;
    let app_url = env.app_api_url(APP)?;
    for operation in current["compiled_operations"].as_object().context("current operations")?.keys() {
        let token = tokens(operation)?;
        request::wamn(&env.org, &[
            "grant-permission", "--app-url", &app_url, "--role", common::CALLER_ROLE,
            "--operation", sealed_operation_reference(token.as_str()),
        ]).await?;
    }
    let (caller, bearer) = request::caller(
        &env.org, &env.triple, &env.file, "upgraded-reader", "Upgraded inventory reader",
    ).await?;
    app.routes.bearer = bearer;
    Ok(caller.to_string())
}

async fn assert_reads_after_upgrade(
    routes: &Routes,
    database: &mut Observed,
    baseline: &InventoryRecords,
    postings: &[Value; 5],
    [source, child]: &[String; 2],
    labels: &StockLabels,
) -> anyhow::Result<()> {
    for stock in &baseline.inventory {
        let id = field(stock, "id")?;
        let result = read_value(routes, HISTORY, &json!({"inventory_id": id})).await?;
        let expected = ledger_facts(database, Some(&[id]), None).await?;
        let returned = rows(&result, "rows")?;
        assert_ledger_fields(returned.iter().map(|row| &row["effect"]), &expected, labels);
        assert_business_order(returned.iter().map(|row| &row["effect"]));
    }
    for posting in postings {
        let id = field(posting, "transaction_id")?;
        let result = read_value(routes, TRANSACTION, &json!({"transaction_id": id})).await?;
        let expected = ledger_facts(database, None, Some(id)).await?;
        let detail = rows(&result, "rows")?;
        assert_transaction_posting(detail, posting)?;
        assert_ledger_fields(detail.iter(), &expected, labels);
    }
    let result = read_value(routes, TRACE, &json!({
        "direction": "forward", "inventory_id": source,
    })).await?;
    assert_eq!(result["truncated"], false);
    let [_, _, _, split, merge] = postings;
    assert_trace_rows(database, &result, &[(split, source, child), (merge, child, source)], labels).await
}

async fn exercise_inventory(
    app: &mut App,
    source: &Path,
    actor: &str,
    baseline: &InventoryRecords,
) -> anyhow::Result<()> {
    let manifest: Value = serde_json::from_slice(&common::compiled_manifest(source)?)?;
    let (_, set_counter) = HostRouteSet::App.attachments()
        .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberCounterSet)
        .context("number_counter.set attachment")?;
    let (_, set_pattern) = HostRouteSet::App.attachments()
        .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberSequenceSet)
        .context("number_sequence.set attachment")?;
    let app_url = app.env.app_api_url(APP)?;
    for attachment in [set_counter, set_pattern] {
        request::wamn(&app.env.org, &[
            "grant-permission", "--app-url", &app_url,
            "--role", common::CALLER_ROLE, "--operation", &attachment.reference,
        ]).await?;
    }
    let routes = &app.routes;
    let mut master = create_stock_inputs(routes, "").await?;
    let original = open_request("opening", PAST, &master.reason, &master.lines);
    let mut nul_key = original.clone();
    nul_key["value"]["idempotency_key"] = json!("open\0ing");
    let response = routes.client.post(format!("{}{OPEN}", routes.endpoint))
        .header("Host", &routes.host)
        .bearer_auth(&routes.bearer)
        .json(&json!([nul_key]))
        .send().await?;
    let status = response.status();
    let answer: Value = serde_json::from_slice(&common::response_body(response).await?)?;
    assert_eq!(status, hyper::StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["code"], "invalid_input", "{answer}");
    assert!(field(&answer["error"], "message")?
        .split(|character: char| !(character.is_alphanumeric() || matches!(character, '_' | '.')))
        .any(|part| part.trim_matches('.') == "value.idempotency_key"), "{answer}");

    let first = routes.post(OPEN, original.clone()).await?;
    let mut replay = original.clone();
    replay["request_id"] = json!("opening-replay");
    assert_eq!(routes.post(OPEN, replay).await?, first);
    let mut changed = original;
    changed["request_id"] = json!("opening-changed-intent");
    changed["value"]["memo"] = json!("Different request");
    refusal(&routes.post(OPEN, changed).await?, "idempotency_conflict", "value.idempotency_key");
    let first = success(first)?;
    assert_opened(&first, &master.lines, &master.unit)?;

    let mut invalid = open_request("invalid-line", PAST, &master.reason, &master.lines);
    invalid["value"]["line"][1]["quantity"] = json!("0");
    refusal(&routes.post(OPEN, invalid).await?, "invalid_input", "value.line[].quantity");

    let out_of_range_key = "quantity-out-of-range";
    let mut out_of_range = open_request(out_of_range_key, PAST, &master.unknown_reason, &master.lines);
    out_of_range["value"]["line"][1]["quantity"] = json!("9".repeat(131_073));
    refusal(&routes.post(OPEN, out_of_range.clone()).await?, "invalid_input", "value.reason_id");
    out_of_range["value"]["reason_id"] = master.reason.clone();
    refusal(&routes.post(OPEN, out_of_range).await?, "invalid_input", "value.line[].quantity");

    let mut missing_reason = open_request("missing-reason", PAST, &master.reason, &master.lines);
    missing_reason["value"].as_object_mut().context("open value")?.remove("reason_id");
    refusal(&routes.post(OPEN, missing_reason).await?, "invalid_input", "input");
    let mut closed = open_request("closed", PAST, &master.reason, &master.lines);
    closed["value"]["line"][0]["status_id"] = master.closed_status.clone();
    refusal(&routes.post(OPEN, closed).await?, "invalid_input", "value.line[].status_id");

    let mut future_lines = master.lines[..2].to_vec();
    future_lines[1]["quantity"] = json!("9".repeat(131_069));
    let future = success(routes.post(OPEN, open_request("future", FUTURE, &master.reason, &future_lines)).await?)?;
    assert_opened(&future, &future_lines, &master.unit)?;
    let ordinary_line = &future_lines[0];
    let future_stock = rows(&future, "inventory")?.iter()
        .find(|row| row["item_id"] == ordinary_line["item_id"])
        .context("future opening is missing the item with the ordinary quantity")?;
    let future_id = field(future_stock, "id")?;
    let current = read_value(routes, CURRENT, &json!({"id": future_id})).await?;
    let [stock] = rows(&current, "rows")? else {
        anyhow::bail!("inventory.current did not answer one row for {future_id}: {current}");
    };
    assert_eq!(stock["id"], future_id);
    assert_eq!(stock["quantity"], ordinary_line["quantity"]);

    let pattern = parse(field(&manifest["sequences"][INVENTORY_SEQUENCE], "pattern")?)?;
    let (counter, issued_value) = counter_value(&pattern, future_id)?;
    let path = set_counter.path().context("number_counter.set path")?;
    let mut database = app.env.observe().await?;
    let next = next_counter(&mut database, INVENTORY_SEQUENCE, counter).await?;
    let mut set_request = counter_request("reuse\0-inventory-counter", INVENTORY_SEQUENCE, counter, issued_value);
    let answer = routes.post(path, set_request.clone()).await?;
    refusal(&answer, "invalid_input", "request_id");

    set_request["request_id"] = json!("reuse-inventory-counter");
    let set = success(routes.post(path, set_request).await?)?;
    assert_eq!(set["value"], issued_value);
    let collision = open_request(
        "inventory-number-collision", FUTURE, &master.reason, std::slice::from_ref(ordinary_line),
    );
    let answer = routes.post(OPEN, collision).await?;
    assert_eq!(answer["error"]["code"], "unique_violation", "{answer}");

    let postings = [(&first, PAST), (&future, FUTURE)];
    let inventory = &manifest["models"]["inventory"];
    let constraint = primary_key_constraint(&mut database, field(inventory, "schema")?, field(inventory, "table")?).await?;
    assert_eq!(answer["error"]["detail"]["constraint"], constraint);
    let ids = assert_ledger(&mut database, actor, &postings, baseline).await?;
    let operation = common::fixture_operation_tokens(source)?("inventory.open")?;
    let logged: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM platform.write_log WHERE operation = $1 AND idempotency_key = $2)",
    )
    .bind(sealed_operation_reference(operation.as_str()))
    .bind(out_of_range_key)
    .fetch_one(&mut database.connection)
    .await?;
    assert!(!logged, "the out-of-range opening cannot leave a write log entry");
    assert_sequence_numbers(&mut database, &manifest, &postings, &ids).await?;
    success(routes.post(path, counter_request("resume-inventory-counter", INVENTORY_SEQUENCE, counter, next)).await?)?;
    assert_transaction_number_collision(routes, &mut database, path, &first, future_stock, &master).await?;

    let mut all_ids = ids.clone();
    for stock in &baseline.inventory {
        assert!(all_ids.insert(field(stock, "id")?));
    }
    let generated = read_value(routes, "/inventory/get", &json!({"id": future_id})).await?;
    assert_eq!(generated["id"], future_stock["id"]);
    assert_eq!(generated["row_version"], future_stock["row_version"]);

    let missing_id = "missing/INV-7";
    let (status, answer) = read(routes, CURRENT, &json!({"after_cursor": missing_id})).await?;
    assert_eq!(status, 200);
    refusal(&answer[0], "invalid_input", "cursor");

    exercise_postings(
        app, &mut database, actor, &mut master, [&first, &future], future_stock,
        (path, &pattern, &all_ids), set_pattern.path().context("number_sequence.set path")?,
        &manifest, baseline,
    ).await?;
    exercise_other_master_updates(routes, &manifest).await?;

    exercise_read_permissions(app, &manifest, future_id, field(&first, "transaction_id")?).await
}

struct StockInputs {
    facility: Value,
    lines: Vec<Value>,
    unit: Value,
    reason: Value,
    unknown_reason: Value,
    closed_status: Value,
    labels: StockLabels,
}

struct StockLabels {
    items: Vec<Value>,
    locations: Vec<Value>,
    statuses: Vec<Value>,
    inventory_type: Value,
    revisions: Vec<Value>,
    reasons: Vec<Value>,
    actions: Vec<Value>,
}

fn fixture_label<'a>(records: &'a [Value], id: &Value, field: &str) -> &'a Value {
    if id.is_null() {
        return &Value::Null;
    }
    records
        .iter()
        .find(|record| record.get("id") == Some(id))
        .and_then(|record| record.get(field))
        .unwrap_or_else(|| panic!("no {field} in the fixture record for {id}"))
}

async fn create_stock_inputs(routes: &Routes, prefix: &str) -> anyhow::Result<StockInputs> {
    let status = lookup_id(routes, "facility_status", "active").await?;
    let site = create(routes, "facility", json!({"number": format!("{prefix}WH01"), "name": "Main Warehouse", "status_id": status})).await?;
    let status = lookup_id(routes, "location_status", "active").await?;
    let storage = lookup_id(routes, "location_type", "storage").await?;
    let place = create(routes, "location", json!({
        "facility_id": site["id"], "status_id": status, "type_id": storage, "number": "A01",
    })).await?;

    let unit = lookup(routes, "unit_of_measure", "EA").await?;
    let item_status = lookup_id(routes, "item_status", "active").await?;
    let revision_status = lookup_id(routes, "item_revision_status", "active").await?;
    let inventory_type = lookup(routes, "inventory_type", "stock").await?;
    let status_page = read_value(routes, "/inventory_status/query", &json!({})).await?;
    let statuses = rows(&status_page, "item")?.to_vec();
    let stock_status = &row_by_code(&statuses, "active")?["id"];
    let closed_status = row_by_code(&statuses, "closed")?["id"].clone();
    let page = read_value(routes, "/item_type/query", &json!({})).await?;
    let mut lines = Vec::new();
    let mut items = Vec::new();
    let mut revisions = Vec::new();
    for item_type in rows(&page, "item")?.iter().filter(|row| row["inventory"] == true) {
        let item = create(routes, "item", json!({
            "number": format!("{prefix}{}", field(item_type, "code")?),
            "name": item_type["name"],
            "type_id": item_type["id"],
            "status_id": item_status,
            "stock_uom_id": unit["id"],
            "uom_type_id": unit["uom_type_id"],
        })).await?;
        assert_eq!(item["stock_uom_id"], unit["id"]);
        let mut revision_id = Value::Null;
        if item_type["code"] == "inventory" {
            let revision = create(routes, "item_revision", json!({
                "item_id": item["id"], "revision": "A", "status_id": revision_status,
            })).await?;
            revision_id = revision["id"].clone();
            revisions.push(revision);
        }
        lines.push(json!({
            "item_id": item["id"],
            "item_revision_id": revision_id,
            "location_id": place["id"],
            "type_id": inventory_type["id"],
            "status_id": stock_status,
            "quantity": format!("{}.125", lines.len() + 1),
        }));
        items.push(item);
    }
    ensure!(lines.len() >= 2, "multiline open needs the tracked item types");
    let reasons = read_value(routes, "/inv_trx_reason/query", &json!({})).await?;
    let reasons = rows(&reasons, "item")?;
    let unknown_reason = reasons.iter().filter_map(|row| row["id"].as_i64()).max()
        .context("seeded reasons")? + 1;
    let action_page = read_value(routes, "/inv_trx_line_type/query", &json!({})).await?;
    Ok(StockInputs {
        facility: site,
        lines,
        unit: unit["id"].clone(),
        reason: row_by_code(reasons, "opening_balance")?["id"].clone(),
        unknown_reason: json!(unknown_reason),
        closed_status,
        labels: StockLabels {
            items,
            locations: vec![place],
            statuses,
            inventory_type,
            revisions,
            reasons: reasons.to_vec(),
            actions: rows(&action_page, "item")?.to_vec(),
        },
    })
}

async fn create(routes: &Routes, model: &str, mut fields: Value) -> anyhow::Result<Value> {
    let id = uuid::Uuid::now_v7().to_string();
    fields["id"] = json!(id);
    fields["request_id"] = json!(id);
    fields["idempotency_key"] = json!(id);
    let row = success(routes.post(&wamn_routes::route_path("", model, "create"), fields).await?)?;
    assert_eq!(row["id"], id);
    Ok(row)
}

async fn lookup_id(routes: &Routes, model: &str, code: &str) -> anyhow::Result<Value> {
    Ok(lookup(routes, model, code).await?["id"].take())
}

async fn lookup(routes: &Routes, model: &str, code: &str) -> anyhow::Result<Value> {
    let page = read_value(routes, &wamn_routes::route_path("", model, "query"), &json!({})).await?;
    Ok(row_by_code(rows(&page, "item")?, code)?.clone())
}

fn row_by_code<'a>(rows: &'a [Value], code: &str) -> anyhow::Result<&'a Value> {
    rows.iter().find(|row| row["code"] == code).with_context(|| format!("no row for {code}"))
}

fn open_request(key: &str, occurred_at: &str, reason: &Value, line: &[Value]) -> Value {
    json!({"request_id": key, "value": {
        "idempotency_key": key, "occurred_at": occurred_at, "reason_id": reason, "memo": null, "line": line,
    }})
}

fn refusal(answer: &Value, code: &str, field: &str) {
    assert_eq!(answer["error"]["code"], code, "{answer}");
    assert_eq!(answer["error"]["detail"]["field"], field, "{answer}");
}

fn success(mut answer: Value) -> anyhow::Result<Value> {
    let Some(value) = answer.get_mut("value") else {
        anyhow::bail!("operation failed: {answer}");
    };
    Ok(value.take())
}

async fn read_value(routes: &Routes, path: &str, input: &Value) -> anyhow::Result<Value> {
    let (status, mut answer) = read(routes, path, input).await?;
    ensure!(status == 200, "{path} answered {status}: {answer}");
    success(answer[0].take())
}

fn field<'a>(value: &'a Value, name: &str) -> anyhow::Result<&'a str> {
    value[name].as_str().with_context(|| format!("missing text field {name}: {value}"))
}

fn rows<'a>(value: &'a Value, name: &str) -> anyhow::Result<&'a [Value]> {
    value[name].as_array().map(Vec::as_slice).with_context(|| format!("missing list {name}: {value}"))
}

fn assert_opened(posting: &Value, lines: &[Value], uom: &Value) -> anyhow::Result<()> {
    let opened = rows(posting, "inventory")?;
    assert_eq!(opened.len(), lines.len());
    for line in lines {
        let row = opened.iter().find(|row| row["item_id"] == line["item_id"])
            .with_context(|| format!("no inventory opened for item {}", line["item_id"]))?;
        for name in line.as_object().context("open line object")?.keys() {
            assert_eq!(row[name], line[name], "{name} differs for {}", row["id"]);
        }
        assert_eq!(&row["uom_id"], uom);
        assert_eq!(row["row_version"], 1);
    }
    Ok(())
}

async fn assert_headers(
    database: &mut Observed,
    actor: &str,
    postings: &[(&Value, &str, Option<&Value>)],
    previous_headers: usize,
) -> anyhow::Result<()> {
    let stored = sqlx::query(
        "SELECT id::text, number, reason_id, created_by = $1::text::uuid AND updated_by = created_by
             AND updated_at = created_at AS stamped,
             occurred_at = $2::text::timestamptz AND created_at < occurred_at AS future,
             occurred_at = $3::text::timestamptz AS past
         FROM inv.inv_trx",
    ).bind(actor).bind(FUTURE).bind(PAST).fetch_all(&mut database.connection).await?;
    assert_eq!(stored.len(), previous_headers + postings.len(), "only successful original requests record headers");
    for (posting, date, reason) in postings {
        let id = field(posting, "transaction_id")?;
        let row = stored.iter().find(|row| row.get::<&str, _>("id") == id)
            .with_context(|| format!("no stored header for {id}"))?;
        assert_eq!(row.get::<&str, _>("number"), field(posting, "transaction_number")?);
        assert_eq!(&json!(row.get::<Option<i32>, _>("reason_id")), reason.unwrap_or(&Value::Null));
        assert!(row.get::<bool, _>("stamped"), "header must be stamped for {id}");
        assert!(row.get::<bool, _>(if *date == FUTURE { "future" } else { "past" }), "wrong business time for {id}");
    }
    Ok(())
}

async fn assert_ledger<'a>(
    database: &mut Observed,
    actor: &str,
    postings: &[(&'a Value, &str)],
    baseline: &InventoryRecords,
) -> anyhow::Result<BTreeSet<&'a str>> {
    let current = sqlx::query(
        "SELECT stock.id, stock.quantity::text, stock.row_version,
             stock.created_by = $1::text::uuid AND stock.updated_by = stock.created_by
                 AND stock.updated_at = stock.created_at AS stamped,
             stock.quantity = (SELECT sum(effect.dst_quantity - effect.src_quantity)
                 FROM inv.inv_trx_line AS effect WHERE effect.inventory_id = stock.id) AS reconciles
         FROM inv.inventory AS stock",
    ).bind(actor).fetch_all(&mut database.connection).await?;
    let ledger = sqlx::query(
        "SELECT effect.inventory_id, effect.inv_trx_id::text AS transaction_id, effect_type.code,
             effect.dst_quantity::text, effect.src_quantity = 0 AS starts_at_zero,
             effect.src_location_id IS NULL AND effect.src_parent_inventory_id IS NULL
                 AND effect.src_status_id IS NULL AND effect.src_inventory_type_id IS NULL
                 AND effect.src_item_revision_id IS NULL AND effect.ref IS NULL AS new_identity,
             effect.dst_location_id IS NOT DISTINCT FROM stock.location_id
                 AND effect.dst_parent_inventory_id IS NOT DISTINCT FROM stock.parent_inventory_id
                 AND effect.dst_status_id IS NOT DISTINCT FROM stock.status_id
                 AND effect.dst_inventory_type_id IS NOT DISTINCT FROM stock.type_id
                 AND effect.dst_item_revision_id IS NOT DISTINCT FROM stock.item_revision_id AS matches_current,
             effect.created_by = $1::text::uuid AND effect.updated_by = effect.created_by
                 AND effect.updated_at = effect.created_at AS stamped
         FROM inv.inv_trx_line AS effect
         JOIN inv.inv_trx_line_type AS effect_type ON effect_type.id = effect.type_id
         JOIN inv.inventory AS stock ON stock.id = effect.inventory_id",
    ).bind(actor).fetch_all(&mut database.connection).await?;
    let mut ids = BTreeSet::new();
    for (posting, _) in postings {
        let transaction = field(posting, "transaction_id")?;
        for opened in rows(posting, "inventory")? {
            let id = field(opened, "id")?;
            assert!(ids.insert(id), "inventory number reused: {id}");
            let quantity = field(opened, "quantity")?;
            let stock = current.iter().find(|row| row.get::<&str, _>("id") == id)
                .with_context(|| format!("no current row for {id}"))?;
            assert_eq!(stock.get::<&str, _>("quantity"), quantity);
            assert_eq!(stock.get::<i32, _>("row_version"), 1);
            assert!(stock.get::<bool, _>("reconciles"), "quantity and ledger differ for {id}");
            assert!(stock.get::<bool, _>("stamped"), "current row must be stamped for {id}");

            let mut effects = ledger.iter().filter(|row| row.get::<&str, _>("inventory_id") == id);
            let effect = effects.next().with_context(|| format!("no opening effect for {id}"))?;
            assert!(effects.next().is_none(), "more than one opening effect for {id}");
            assert_eq!(effect.get::<&str, _>("transaction_id"), transaction);
            assert_eq!(effect.get::<&str, _>("code"), "create");
            assert_eq!(effect.get::<&str, _>("dst_quantity"), quantity);
            assert!(effect.get::<bool, _>("starts_at_zero"), "opening quantity starts at zero for {id}");
            assert!(effect.get::<bool, _>("new_identity"), "opening has no source state or reference for {id}");
            assert!(effect.get::<bool, _>("matches_current"), "destination state and current state differ for {id}");
            assert!(effect.get::<bool, _>("stamped"), "effect must be stamped for {id}");
        }
    }
    assert_eq!(current.len(), baseline.inventory.len() + ids.len(), "refused posts cannot add stock");
    assert_eq!(ledger.len(), baseline.effects.len() + ids.len(), "refused posts cannot add effects");
    Ok(ids)
}

async fn assert_sequence_numbers(
    database: &mut Observed,
    manifest: &Value,
    postings: &[(&Value, &str)],
    ids: &BTreeSet<&str>,
) -> anyhow::Result<()> {
    let sequences: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT sequence.name, sequence.pattern, counter.counter
         FROM platform.number_sequence AS sequence
         JOIN platform.number_counter AS counter ON counter.sequence_id = sequence.id
         WHERE sequence.app = $1 AND counter.key_value = '' AND counter.last_issued IS NOT NULL",
    )
    .bind(APP)
    .fetch_all(&mut database.connection)
    .await?;
    let sequences: BTreeMap<_, _> = sequences.into_iter()
        .map(|(name, pattern, counter)| (name, (pattern, counter)))
        .collect();
    let declared = manifest["sequences"].as_object().context("package sequences")?;
    assert_eq!(sequences.len(), declared.len(), "every declared sequence must allocate numbers");
    for (name, (pattern, _)) in &sequences {
        assert_eq!(declared[name]["pattern"], *pattern);
    }
    let transactions = postings.iter().map(|(posting, _)| field(posting, "transaction_number"))
        .collect::<anyhow::Result<BTreeSet<_>>>()?;
    assert_eq!(transactions.len(), postings.len(), "transaction numbers must be unique");
    for (name, numbers) in [("inventory", ids), ("inv_trx", &transactions)] {
        let (pattern, counter_name) = &sequences[name];
        let pattern = parse(pattern)?;
        for number in numbers {
            let (counter, _) = counter_value(&pattern, number)?;
            assert_eq!(counter.name(), counter_name);
        }
    }
    Ok(())
}

fn counter_value<'a>(pattern: &'a Pattern, number: &str) -> anyhow::Result<(&'a Counter, i64)> {
    let [Part::Literal(prefix), Part::Counter(counter)] = pattern.parts() else {
        anyhow::bail!("the default number pattern needs a prefix and counter");
    };
    let digits = number
        .strip_prefix(prefix.as_ref())
        .with_context(|| format!("{number} does not start with {prefix}"))?;
    let value = digits.parse::<i64>()?;
    Ok((counter, value))
}

async fn next_counter(database: &mut Observed, sequence: &str, counter: &Counter) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT counter.next_value
         FROM platform.number_sequence AS sequence
         JOIN platform.number_counter AS counter ON counter.sequence_id = sequence.id
         WHERE sequence.app = $1 AND sequence.name = $2 AND counter.counter = $3
           AND counter.key_value = ''",
    )
    .bind(APP)
    .bind(sequence)
    .bind(counter.name())
    .fetch_one(&mut database.connection)
    .await?)
}

fn counter_request(request_id: &str, sequence: &str, counter: &Counter, value: i64) -> Value {
    json!({"request_id": request_id, "value": {
        "app": APP, "sequence": sequence, "counter": counter.name(), "key": "", "value": value,
    }})
}

async fn exercise_pattern_changes(
    routes: &Routes,
    database: &mut Observed,
    path: &str,
    manifest: &Value,
    master: &StockInputs,
    location_id: &Value,
) -> anyhow::Result<()> {
    let set = async |request_id: &str, sequence: &str, pattern: &str| -> anyhow::Result<()> {
        success(routes.post(path, json!({"request_id": request_id, "value": {
            "app": APP, "sequence": sequence, "pattern": pattern,
        }})).await?)?;
        Ok(())
    };
    let default_pattern = field(&manifest["sequences"][INVENTORY_SEQUENCE], "pattern")?;
    let pattern = parse(default_pattern)?;
    let counter = pattern.counters().next().context("the inventory sequence has a counter")?;
    let prefix = "INV-2/";
    let width = 6;
    let punctuation = format!("{prefix}{{seq:{},width={width}}}", counter.name());
    let next = next_counter(database, INVENTORY_SEQUENCE, counter).await?;
    set("pattern-punctuation", INVENTORY_SEQUENCE, &punctuation).await?;
    let mut lines = master.lines[..2].to_vec();
    for line in &mut lines {
        line["location_id"] = location_id.clone();
    }
    let opened = success(routes.post(OPEN, open_request("pattern-opening", PAST, &master.reason, &lines)).await?)?;
    let new_stock = rows(&opened, "inventory")?;
    assert_eq!(new_stock.len(), lines.len());
    let following = next_counter(database, INVENTORY_SEQUENCE, counter).await?;
    assert_eq!(following, next + i64::try_from(lines.len())?);
    let expected: BTreeSet<_> = (next..following)
        .map(|value| format!("{prefix}{value:0width$}"))
        .collect();
    let returned = new_stock.iter().map(|stock| field(stock, "id"))
        .collect::<anyhow::Result<BTreeSet<_>>>()?;
    assert_eq!(returned, expected.iter().map(String::as_str).collect::<BTreeSet<_>>());

    let stock = &new_stock[0];
    set("pattern-existing-id", INVENTORY_SEQUENCE, field(stock, "id")?).await?;
    let before = posting_records(database).await?;
    let inventory = &manifest["models"]["inventory"];
    let constraint = primary_key_constraint(database, field(inventory, "schema")?, field(inventory, "table")?).await?;
    for (route, request) in [
        (OPEN, open_request("pattern-open-collision", PAST, &master.reason, &lines[..1])),
        (SPLIT, split_input("pattern-split-collision", stock, "1")),
    ] {
        let answer = routes.post(route, request).await?;
        assert_eq!(answer["error"]["code"], "unique_violation", "{route}: {answer}");
        assert_eq!(answer["error"]["detail"]["constraint"], constraint, "{route}");
        assert_eq!(posting_records(database).await?, before, "{route} must preserve postings");
    }

    // The pattern renders spaces, so inventory.id fails its trimmed length check.
    set("pattern-blank-id", INVENTORY_SEQUENCE, " ").await?;
    for (route, request) in [
        (OPEN, open_request("pattern-open-blank-id", PAST, &master.reason, &lines[..1])),
        (SPLIT, split_input("pattern-split-blank-id", stock, "1")),
    ] {
        let answer = routes.post(route, request).await?;
        assert_eq!(answer["error"]["code"], "check_violation", "{route}: {answer}");
        assert_eq!(answer["error"]["detail"]["constraint"], "inventory_id_check", "{route}: {answer}");
        assert_eq!(posting_records(database).await?, before, "{route} must preserve postings");
    }
    set("pattern-restore-id", INVENTORY_SEQUENCE, default_pattern).await?;

    let transaction_pattern = field(&manifest["sequences"][TRANSACTION_SEQUENCE], "pattern")?;
    set("pattern-blank-transaction", TRANSACTION_SEQUENCE, " ").await?;
    let adjustment = posting_input("pattern-adjust-blank-transaction", Some(&master.reason), &[
        posting_line(stock, "target_quantity", &json!("13")),
    ]);
    let answer = routes.post(ADJUST, adjustment).await?;
    assert_eq!(answer["error"]["code"], "check_violation", "{answer}");
    assert_eq!(answer["error"]["detail"]["constraint"], "inv_trx_number_check", "{answer}");
    assert_eq!(posting_records(database).await?, before, "adjust must preserve postings");
    set("pattern-restore-transaction", TRANSACTION_SEQUENCE, transaction_pattern).await?;

    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM inv.inventory")
        .fetch_all(&mut database.connection).await?;
    let expected = ids.iter().map(String::as_str).collect();
    let sort_field = manifest["compiled_operations"]["inventory.query"]["input"]["pagination"]["default_sort"]["field"]
        .as_str().context("inventory query default sort field")?;
    let forward = walk_inventory(routes, sort_field, "ascending", &expected).await?;
    let backward = walk_inventory(routes, sort_field, "descending", &expected).await?;
    assert!(backward.iter().eq(forward.iter().rev()), "descending query must reverse ascending order");

    let missing_id = "missing/INV-7";
    let (status, answer) = read(routes, "/inventory/get", &json!({"id": missing_id})).await?;
    assert_eq!(status, 200);
    refusal(&answer[0], "not_found", "id");
    assert_eq!(answer[0]["error"]["detail"]["id"], missing_id);
    Ok(())
}

async fn walk_inventory(
    routes: &Routes,
    field_name: &str,
    direction: &str,
    expected: &BTreeSet<&str>,
) -> anyhow::Result<Vec<String>> {
    let mut input = json!({"limit": 1, "sort": {"field": field_name, "direction": direction}});
    let mut ids = Vec::new();
    loop {
        let page = read_value(routes, "/inventory/query", &input).await?;
        let [item] = rows(&page, "item")? else {
            anyhow::bail!("{direction} cursor walk must answer a single row per page: {page}");
        };
        let id = field(item, "id")?;
        ensure!(expected.contains(id), "{direction} query answered unexpected id {id}");
        ensure!(!ids.iter().any(|seen| seen == id), "{direction} query repeated {id}");
        ids.push(id.to_owned());
        match page.get("next_cursor") {
            Some(Value::Null) => break,
            Some(Value::String(cursor)) => input["cursor"] = json!(cursor),
            _ => anyhow::bail!("no next_cursor in {page}"),
        }
    }
    assert_eq!(ids.len(), expected.len(), "{direction} query skipped rows");
    Ok(ids)
}

async fn exercise_postings(
    app: &App,
    database: &mut Observed,
    actor: &str,
    master: &mut StockInputs,
    [open, future]: [&Value; 2],
    unchanged: &Value,
    inventory_numbers: (&str, &Pattern, &BTreeSet<&str>),
    pattern_path: &str,
    manifest: &Value,
    baseline: &InventoryRecords,
) -> anyhow::Result<()> {
    let routes = &app.routes;
    let opened = rows(open, "inventory")?;
    let one = opened.iter().find(|row| row["item_revision_id"].is_string())
        .context("the split needs stock opened with an item revision")?;
    let two = opened.iter().find(|row| row["id"] != one["id"])
        .context("the opening needs a second identity")?;
    let source = read_value(routes, "/location/get", &json!({"id": one["location_id"]})).await?;
    let destination = create(routes, "location", json!({
        "facility_id": source["facility_id"], "status_id": source["status_id"],
        "type_id": source["type_id"], "number": "A02",
    })).await?;

    let same_item = opened.iter().find(|row| row["item_id"] == unchanged["item_id"])
        .context("the ordinary future opening has a matching merge participant")?;
    assert_denied_writes(app, database, manifest, master, [unchanged, same_item], &destination).await?;

    master.labels.locations.push(destination.clone());
    let move_request = posting_input("move", None, &[
        posting_line(two, "dst_location_id", &destination["id"]),
        posting_line(unchanged, "dst_location_id", &unchanged["location_id"]),
        posting_line(one, "dst_location_id", &destination["id"]),
    ]);
    let moved = success(routes.post(MOVE, move_request.clone()).await?)?;
    assert_posting(database, &moved, "move", &[
        (one, json!({"location_id": destination["id"]})),
        (two, json!({"location_id": destination["id"]})),
    ]).await?;
    assert_posting_replay(routes, database, MOVE, move_request, &moved).await?;

    let defective = row_by_code(&master.labels.statuses, "defective")?["id"].clone();
    let moved_one = posting_row(&moved, one)?;
    let moved_two = posting_row(&moved, two)?;
    let status_request = posting_input("defective", Some(&master.reason), &[
        posting_line(moved_one, "dst_status_id", &defective),
        posting_line(unchanged, "dst_status_id", &unchanged["status_id"]),
        posting_line(moved_two, "dst_status_id", &defective),
    ]);
    let changed_status = success(routes.post(STATUS_CHANGE, status_request.clone()).await?)?;
    assert_posting(database, &changed_status, "status", &[
        (moved_one, json!({"status_id": defective})),
        (moved_two, json!({"status_id": defective})),
    ]).await?;
    assert_posting_replay(routes, database, STATUS_CHANGE, status_request, &changed_status).await?;
    let defective_one = posting_row(&changed_status, one)?;
    let defective_two = posting_row(&changed_status, two)?;
    let positive = read_stock(routes, defective_one).await?;
    assert_eq!(positive["status_code"], "defective");
    assert_eq!(positive["quantity"], one["quantity"]);

    let target = json!("3.625");
    let zero = json!("0");
    let mut adjustment = posting_input("adjust", Some(&master.reason), &[
        posting_line(unchanged, "target_quantity", &unchanged["quantity"]),
        posting_line(defective_two, "target_quantity", &zero),
        posting_line(defective_one, "target_quantity", &target),
    ]);
    let memo = "Balance after count";
    adjustment["value"]["memo"] = json!(memo);
    let answer = routes.post(ADJUST, adjustment.clone()).await?;
    adjustment["request_id"] = json!("adjust-replay");
    assert_eq!(routes.post(ADJUST, adjustment.clone()).await?, answer);
    adjustment["request_id"] = json!("adjust-changed-intent");
    adjustment["value"]["line"][2]["target_quantity"] = json!("4.625");
    refusal(&routes.post(ADJUST, adjustment).await?, "idempotency_conflict", "value.idempotency_key");
    let adjusted = success(answer)?;
    assert_posting(database, &adjusted, "adjust", &[
        (defective_one, json!({"quantity": target})),
        (defective_two, json!({"quantity": zero, "status_id": master.closed_status})),
    ]).await?;
    let updated = posting_row(&adjusted, one)?;
    let closed = posting_row(&adjusted, two)?;
    let retained = read_stock(routes, closed).await?;
    assert_eq!(retained["id"], closed["id"]);
    assert_eq!(retained["quantity"], zero);
    assert_eq!(retained["status_code"], "closed");

    let reason = Some(&master.reason);
    let (headers_before, _) = posting_counts(database).await?;
    for (path, field, state, target, changes_reason) in [
        (ADJUST, "target_quantity", "quantity", json!("4.125"), reason),
        (MOVE, "dst_location_id", "location_id", source["id"].clone(), None),
        (STATUS_CHANGE, "dst_status_id", "status_id", one["status_id"].clone(), reason),
    ] {
        let change = posting_line(updated, field, &target);
        let same = posting_line(updated, field, &updated[state]);
        let all_same = posting_input("no-change", changes_reason, &[same]);
        refusal(&routes.post(path, all_same).await?, "invalid_input", "value.line");
        let all_same = posting_input("two-unchanged-lines", changes_reason, &[
            posting_line(updated, field, &updated[state]),
            posting_line(unchanged, field, &unchanged[state]),
        ]);
        refusal(&routes.post(path, all_same).await?, "invalid_input", "value.line");

        let mut stale = posting_line(unchanged, field, &unchanged[state]);
        stale["expected_row_version"] = json!(revision(unchanged)? + 1);
        let stale_post = posting_input("stale", changes_reason, &[change.clone(), stale.clone()]);
        let reply = routes.post(path, stale_post).await?;
        assert_stale(&reply, unchanged, &stale["expected_row_version"]);

        let direct = posting_line(closed, field, &target);
        let closed_post = posting_input("closed", changes_reason, &[direct]);
        refusal(&routes.post(path, closed_post).await?, "invalid_input", "value.line[].inventory_id");
        let closed_noop = posting_line(closed, field, &closed[state]);
        let mixed = posting_input("closed-no-change", changes_reason, &[change.clone(), closed_noop]);
        refusal(&routes.post(path, mixed).await?, "invalid_input", "value.line[].inventory_id");

        let duplicate = posting_input("duplicate", changes_reason, &[change.clone(), change.clone()]);
        refusal(&routes.post(path, duplicate).await?, "invalid_input", "value.line[].inventory_id");
        let response = routes.client.post(format!("{}{path}", routes.endpoint))
            .header("Host", &routes.host)
            .bearer_auth(&routes.bearer)
            .json(&json!([
                posting_input("outer-one", changes_reason, std::slice::from_ref(&change)),
                posting_input("outer-two", changes_reason, std::slice::from_ref(&change)),
            ]))
            .send().await?;
        assert_eq!(response.status(), hyper::StatusCode::BAD_REQUEST);
        let reply: Value = serde_json::from_slice(&common::response_body(response).await?)?;
        assert_eq!(reply["error"]["code"], "invalid_input", "{reply}");

        if changes_reason.is_some() {
            let missing = posting_input("missing-reason", None, std::slice::from_ref(&change));
            refusal(&routes.post(path, missing).await?, "invalid_input", "input");
        }
        let unknown = posting_input("unknown-reason", Some(&master.unknown_reason), &[change]);
        refusal(&routes.post(path, unknown).await?, "invalid_input", "value.reason_id");
    }
    assert_eq!(posting_counts(database).await?.0, headers_before);
    let negative = posting_input("negative", reason, &[
        posting_line(updated, "target_quantity", &json!("-1.25")),
    ]);
    refusal(&routes.post(ADJUST, negative).await?, "invalid_input", "value.line[].target_quantity");
    let unusable = posting_input("unusable", reason, &[
        posting_line(updated, "dst_status_id", &master.closed_status),
    ]);
    refusal(&routes.post(STATUS_CHANGE, unusable).await?, "invalid_input", "value.line[].dst_status_id");

    exercise_location_update(routes, &source).await?;
    let inactive_move = posting_input("inactive-destination", None, &[
        posting_line(updated, "dst_location_id", &source["id"]),
    ]);
    refusal(&routes.post(MOVE, inactive_move).await?, "invalid_input", "value.line[].dst_location_id");

    let targets = [
        [json!("10.000000000000000000001"), json!("8.25")],
        [json!("20.000000000000000000001"), json!("10.25")],
    ];
    let forward = posting_input("pair-forward", reason, &[
        posting_line(updated, "target_quantity", &targets[0][0]),
        posting_line(unchanged, "target_quantity", &targets[0][1]),
    ]);
    let reverse = posting_input("pair-reverse", reason, &[
        posting_line(unchanged, "target_quantity", &targets[1][1]),
        posting_line(updated, "target_quantity", &targets[1][0]),
    ]);
    let (first, second) = tokio::try_join!(routes.post(ADJUST, forward), routes.post(ADJUST, reverse))?;
    let (pair, refused, winner_index) = if first.get("value").is_some() {
        (success(first)?, second, 0)
    } else {
        (success(second)?, first, 1)
    };
    let stale_before = [updated, unchanged].into_iter()
        .find(|row| row["id"] == refused["error"]["detail"]["id"])
        .with_context(|| format!("the overlapping pair must name one of its identities as stale: {refused}"))?;
    assert_stale(&refused, posting_row(&pair, stale_before)?, &stale_before["row_version"]);
    assert_posting(database, &pair, "adjust", &[
        (updated, json!({"quantity": targets[winner_index][0]})),
        (unchanged, json!({"quantity": targets[winner_index][1]})),
    ]).await?;
    let adjusted_pair = rows(&pair, "inventory")?.iter()
        .map(|row| Ok((field(row, "id")?, row)))
        .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
    let adjusted_ids: Vec<_> = adjusted_pair.keys().copied().collect();
    assert_stored_inventory(database, &adjusted_pair, Some(&adjusted_ids), &BTreeSet::new()).await?;

    let merge_reason = lookup_id(routes, "inv_trx_reason", "consolidation").await?;
    let [split, second_split, incompatible, merge, after_merge] = exercise_split_merge(
        routes,
        database,
        master,
        &merge_reason,
        posting_row(&pair, updated)?,
        [
            ["6.666666666666666666668", "5.666666666666666666668"],
            ["16.666666666666666666668", "15.666666666666666666668"],
        ][winner_index],
        inventory_numbers,
    ).await?;
    let postings = [
        (open, PAST, reason),
        (future, FUTURE, reason),
        (&moved, PAST, None),
        (&changed_status, PAST, reason),
        (&adjusted, PAST, reason),
        (&pair, PAST, reason),
        (&split, PAST, None),
        (&second_split, PAST, reason),
        (&incompatible, PAST, reason),
        (&merge, PAST, Some(&merge_reason)),
        (&after_merge, PAST, None),
    ];
    assert_headers(database, actor, &postings, baseline.headers.len()).await?;
    assert_reconciled(database, &postings, &[&merge, &after_merge], baseline).await?;

    let source_id = field(updated, "id")?;
    let first_child = split_child(&split, source_id)?;
    let second_child = split_child(&second_split, source_id)?;
    let [merge_destination, child] = rows(&after_merge, "inventory")? else {
        anyhow::bail!("expected two inventory identities after the split");
    };
    let (merge_destination, child) = if merge_destination["id"] == first_child {
        (merge_destination, child)
    } else {
        (child, merge_destination)
    };
    let final_child = field(child, "id")?;
    let second_merge = success(routes.post(
        MERGE, merge_input("merge-after-split", merge_destination, &[merge_destination, child], None),
    ).await?)?;
    let merged_quantity = &posting_row(&merge, merge_destination)?["quantity"];
    assert_posting(database, &second_merge, "merge", &[
        (merge_destination, json!({"quantity": merged_quantity})),
        (child, json!({"quantity": "0", "status_id": master.closed_status})),
    ]).await?;

    let transaction_id = field(&adjusted, "transaction_id")?;
    let effects = ledger_facts(database, None, Some(transaction_id)).await?;
    let result = read_value(routes, TRANSACTION, &json!({"transaction_id": transaction_id})).await?;
    let detail = rows(&result, "rows")?;
    assert_transaction_posting(detail, &adjusted)?;
    assert_ledger_fields(detail.iter(), &effects, &master.labels);
    let action = row_by_code(&master.labels.actions, "adjust")?;
    for effect in detail {
        assert_eq!(effect["reason_id"], master.reason);
        assert_eq!(effect["memo"], memo);
        assert_eq!(effect.get("action_id"), action.get("id"));
    }
    let unknown = read_value(routes, TRANSACTION, &json!({"transaction_id": uuid::Uuid::nil()})).await?;
    assert!(rows(&unknown, "rows")?.is_empty());

    let lineage = [
        (&split, source_id, first_child),
        (&second_split, source_id, second_child),
        (&merge, source_id, first_child),
        (&merge, second_child, first_child),
        (&after_merge, first_child, final_child),
        (&second_merge, final_child, first_child),
    ];
    exercise_trace(
        routes, database, [source_id, second_child, final_child], field(unchanged, "id")?, &lineage, &master.labels,
    ).await?;
    exercise_history(
        routes,
        database,
        posting_row(&pair, unchanged)?,
        future,
        &master.reason,
        [source_id, first_child],
        field(&effects[0], "id")?,
        &master.labels,
    ).await?;

    exercise_pattern_changes(routes, database, pattern_path, manifest, master, &destination["id"]).await?;
    let mut opening_line = master.lines.first().context("inventory opening line")?.clone();
    opening_line["location_id"] = destination["id"].clone();
    let merge_line_maximum = usize::try_from(
        manifest["compiled_operations"]["inventory.merge"]["input"]["line"]["maximum"]
            .as_u64().context("inventory.merge line maximum")?,
    )?;
    exercise_merge_trace_limits(routes, database, &master.reason, opening_line, merge_line_maximum, &master.labels).await?;
    assert_move_with_reason(routes, database, unchanged, &destination, &master.reason).await
}

fn operation_http_path<'a>(manifest: &'a Value, operation: &Value) -> anyhow::Result<&'a str> {
    let registered = field(operation, "operation")?;
    let routes = manifest["deploy"]["routes"].as_object().context("deployed routes")?;
    let route = routes.values().find(|route| {
        route["definition"]["type"] == "http" && route["registered-operation"] == registered
    }).with_context(|| format!("missing HTTP route for {registered}"))?;
    field(&route["definition"]["route"], "path")
}

async fn assert_denied_writes(
    app: &App,
    database: &mut Observed,
    manifest: &Value,
    master: &StockInputs,
    [stock, same_item]: [&Value; 2],
    destination: &Value,
) -> anyhow::Result<()> {
    let env = &app.env;
    let app_url = env.app_api_url(APP)?;
    let routes = &app.routes;
    let operations = manifest["compiled_operations"].as_object().context("compiled operations")?;
    let defective = &row_by_code(&master.labels.statuses, "defective")?["id"];
    let mut requests = Vec::new();
    let mut master_tables = Vec::new();
    let mut keys = Vec::new();
    for (name, compiled) in operations {
        let operation = &compiled["operation"];
        let key = format!("{name}-denied");
        let input = match field(operation, "type")? {
            "create" | "update" => {
                let (model, action) = name.rsplit_once('.').context("generated write names its model")?;
                let declaration = &manifest["models"][model];
                if action == "create" {
                    let schema = escape_identifier(field(declaration, "schema")?);
                    let table = escape_identifier(field(declaration, "table")?);
                    master_tables.push(format!(
                        "ARRAY(SELECT to_jsonb(entry) FROM {schema}.{table} AS entry ORDER BY entry.id)",
                    ));
                }
                denied_master_input(master, declaration, model, action, &key)?
            }
            "command" => match name.as_str() {
                "inventory.open" => open_request(&key, PAST, &master.reason, &master.lines),
                "inventory.adjust" => posting_input(&key, Some(&master.reason), &[
                    posting_line(stock, "target_quantity", &json!("13")),
                ]),
                "inventory.move" => posting_input(&key, None, &[
                    posting_line(stock, "dst_location_id", &destination["id"]),
                ]),
                "inventory.status_change" => posting_input(&key, Some(&master.reason), &[
                    posting_line(stock, "dst_status_id", defective),
                ]),
                "inventory.split" => split_input(&key, stock, "1"),
                "inventory.merge" => merge_input(&key, stock, &[stock, same_item], None),
                _ => anyhow::bail!("missing permission test input for {name}"),
            },
            _ => continue,
        };
        requests.push((
            name, field(operation, "operation")?, operation_http_path(manifest, operation)?, input,
        ));
        keys.push(key);
    }

    let master_sql = format!("SELECT jsonb_build_array({})", master_tables.join(", "));
    let select_master = || sqlx::query_scalar::<_, Value>(sqlx::AssertSqlSafe(master_sql.as_str()));
    let select_counters = || sqlx::query_scalar::<_, Value>(
        "SELECT to_jsonb(ARRAY(SELECT to_jsonb(entry) FROM platform.number_counter AS entry
                              ORDER BY entry.sequence_id, entry.counter, entry.key_value))",
    );
    let stock_before = inventory_records(database).await?;
    let master_before = select_master().fetch_one(&mut database.connection).await?;
    let counters_before = select_counters().fetch_one(&mut database.connection).await?;
    for (name, operation, path, input) in requests {
        let reference = sealed_operation_reference(operation);
        let permission_command = |verb| [
            verb, "--app-url", &app_url, "--role", common::CALLER_ROLE, "--operation", reference,
        ];
        request::wamn(&env.org, &permission_command("revoke-permission")).await?;
        let response = routes.client.post(format!("{}{path}", routes.endpoint))
            .header("Host", &routes.host)
            .bearer_auth(&routes.bearer)
            .json(&json!([input]))
            .send().await?;
        let status = response.status();
        let answer: Value = serde_json::from_slice(&common::response_body(response).await?)?;
        assert_eq!(status, hyper::StatusCode::FORBIDDEN, "{name}");
        assert_eq!(answer["error"]["code"], "permission-denied", "{name}");
        assert_eq!(answer["error"]["operation"], operation);
        request::wamn(&env.org, &permission_command("grant-permission")).await?;
    }
    assert_eq!(inventory_records(database).await?, stock_before);
    assert_eq!(select_master().fetch_one(&mut database.connection).await?, master_before);
    assert_eq!(select_counters().fetch_one(&mut database.connection).await?, counters_before);
    let claimed: Vec<String> = sqlx::query_scalar(
        "SELECT idempotency_key FROM platform.write_log WHERE idempotency_key = ANY($1::text[])",
    ).bind(&keys).fetch_all(&mut database.connection).await?;
    assert!(claimed.is_empty(), "denied requests claimed keys {claimed:?}");
    Ok(())
}

fn denied_master_input(
    master: &StockInputs,
    declaration: &Value,
    model: &str,
    action: &str,
    request_id: &str,
) -> anyhow::Result<Value> {
    let record = match model {
        "facility" => Some(&master.facility),
        "location" => master.labels.locations.first(),
        "item" => master.labels.items.first(),
        "item_revision" => master.labels.revisions.first(),
        _ => None,
    }.with_context(|| format!("missing fixture for {model}"))?;
    let columns = rows(&declaration["operations"][action], "writable_fields")?;
    if action == "create" {
        let id = uuid::Uuid::now_v7();
        let mut input = json!({"request_id": request_id, "id": id, "idempotency_key": request_id});
        for column in columns {
            let column = column.as_str().context("writable column name")?;
            input[column] = match column {
                "number" | "revision" => json!("Denied create"),
                _ => record[column].clone(),
            };
        }
        return Ok(input);
    }
    let column = columns.iter().filter_map(Value::as_str)
        .find(|column| matches!(*column, "name" | "description"))
        .with_context(|| format!("{model} has a writable name or description"))?;
    Ok(json!({
        "request_id": request_id, "id": record["id"],
        "expected_row_version": record["row_version"], "change": {(column): "Denied update"},
    }))
}

async fn exercise_split_merge(
    routes: &Routes,
    database: &mut Observed,
    master: &StockInputs,
    merge_reason: &Value,
    source: &Value,
    remaining: [&str; 2],
    (counter_path, pattern, opening_ids): (&str, &Pattern, &BTreeSet<&str>),
) -> anyhow::Result<[Value; 5]> {
    const SPLIT_QUANTITY: &str = "3.333333333333333333333";

    let mut issued_ids = opening_ids.clone();
    let original_quantity = field(source, "quantity")?;
    for (index, quantity) in ["0", "-1", "NaN", "Infinity", "invalid", original_quantity, "100"]
        .into_iter().enumerate()
    {
        let request = split_input(&format!("split-quantity-{index}"), source, quantity);
        refusal(&routes.post(SPLIT, request).await?, "invalid_input", "value.split_quantity");
    }
    let mut unknown_reason = split_input("split-unknown-reason", source, SPLIT_QUANTITY);
    unknown_reason["value"]["reason_id"] = master.unknown_reason.clone();
    refusal(&routes.post(SPLIT, unknown_reason).await?, "invalid_input", "value.reason_id");

    let source_id = field(source, "id")?;
    let issued_id = opening_ids.iter().copied().find(|id| *id != source_id)
        .context("a second issued identity for the split collision")?;
    assert_split_collision(routes, database, counter_path, counter_value(pattern, issued_id)?, source, SPLIT_QUANTITY).await?;

    let first_request = split_input("split-first", source, SPLIT_QUANTITY);
    let second_request = split_input("split-second", source, SPLIT_QUANTITY);
    let (first, second) = tokio::try_join!(
        routes.post(SPLIT, first_request.clone()),
        routes.post(SPLIT, second_request.clone()),
    )?;
    let (split, refused, split_winner) = if first.get("value").is_some() {
        (success(first)?, second, first_request)
    } else {
        (success(second)?, first, second_request)
    };
    let split_source = posting_row(&split, source)?;
    assert_stale(&refused, split_source, &source["row_version"]);
    let first_new = assert_split(database, &split, source, remaining[0], SPLIT_QUANTITY, pattern, &mut issued_ids).await?;

    let mut request = split_input("split-again", split_source, "1");
    request["value"]["reason_id"] = master.reason.clone();
    let second_split = success(routes.post(SPLIT, request).await?)?;
    let second_new = assert_split(database, &second_split, split_source, remaining[1], "1", pattern, &mut issued_ids).await?;
    let remainder = posting_row(&second_split, split_source)?;
    let destination = first_new;
    let destination_id = field(destination, "id")?;
    assert!(field(remainder, "id")? < destination_id && destination_id < field(second_new, "id")?);
    let participants = [destination, remainder, second_new];

    let request = merge_input("merge-one-line", destination, &[destination], None);
    refusal(&routes.post(MERGE, request).await?, "invalid_input", "value.line[]");

    for (key, selector, lines, field) in [
        ("merge-missing", destination, [second_new, remainder], "value.dst_inventory_id"),
        ("merge-duplicate", destination, [destination, destination], "value.line[].inventory_id"),
    ] {
        let request = merge_input(key, selector, &lines, None);
        refusal(&routes.post(MERGE, request).await?, "invalid_input", field);
    }
    let incompatible = exercise_merge_mismatches(routes, destination, &master.reason).await?;
    for row in rows(&incompatible, "inventory")? {
        let id = field(row, "id")?;
        assert!(issued_ids.insert(id), "opening reused inventory identity {id}");
    }
    let request = merge_input("merge-unknown-reason", destination, &participants, Some(&master.unknown_reason));
    refusal(&routes.post(MERGE, request).await?, "invalid_input", "value.reason_id");
    for (index, participant) in participants.iter().enumerate() {
        let mut request = merge_input(&format!("merge-stale-{index}"), destination, &participants, None);
        let stale = json!(revision(participant)? + 1);
        request["value"]["line"][index]["expected_row_version"] = stale.clone();
        assert_stale(&routes.post(MERGE, request).await?, participant, &stale);
    }

    let mut reversed = participants;
    reversed.reverse();
    let forward = merge_input("merge-forward", destination, &participants, Some(merge_reason));
    let reverse = merge_input("merge-reverse", destination, &reversed, Some(merge_reason));
    let (first, second) = tokio::try_join!(
        routes.post(MERGE, forward.clone()),
        routes.post(MERGE, reverse.clone()),
    )?;
    let (merge, refused, merge_winner) = if first.get("value").is_some() {
        (success(first)?, second, forward)
    } else {
        (success(second)?, first, reverse)
    };
    let stale = participants.iter()
        .find(|row| row["id"] == refused["error"]["detail"]["id"])
        .with_context(|| format!("the refused merge must name a participant: {refused}"))?;
    assert_stale(&refused, posting_row(&merge, stale)?, &stale["row_version"]);

    let expected: Vec<_> = participants.iter().map(|&row| {
        let change = if row["id"] == destination["id"] {
            json!({"quantity": original_quantity})
        } else {
            json!({"quantity": "0", "status_id": master.closed_status})
        };
        (row, change)
    }).collect();
    assert_posting(database, &merge, "merge", &expected).await?;
    assert_posting_replay(routes, database, SPLIT, split_winner, &split).await?;
    let merged_destination = posting_row(&merge, destination)?;
    assert_ne!(merged_destination["status_id"], master.closed_status);
    for prior in [second_new, remainder] {
        let closed = posting_row(&merge, prior)?;
        let stored = read_stock(routes, closed).await?;
        assert_eq!(stored["id"], closed["id"]);
        assert_eq!(stored["status_code"], "closed");
        assert_eq!(decimal_value(field(&stored, "quantity")?), "0");
    }

    let closed = posting_row(&merge, second_new)?;
    let request = split_input("split-closed", closed, "1");
    refusal(&routes.post(SPLIT, request).await?, "invalid_input", "value.inventory_id");
    for (key, selector) in [("merge-closed-destination", closed), ("merge-closed-source", merged_destination)] {
        let request = merge_input(key, selector, &[merged_destination, closed], None);
        refusal(&routes.post(MERGE, request).await?, "invalid_input", "value.line[].inventory_id");
    }
    let request = split_input("split-after-merge", merged_destination, SPLIT_QUANTITY);
    let after_merge = success(routes.post(SPLIT, request).await?)?;
    assert_split(database, &after_merge, merged_destination, remaining[0], SPLIT_QUANTITY, pattern, &mut issued_ids).await?;
    assert_posting_replay(routes, database, MERGE, merge_winner, &merge).await?;
    Ok([split, second_split, incompatible, merge, after_merge])
}

async fn assert_split_collision(
    routes: &Routes,
    database: &mut Observed,
    path: &str,
    (counter, issued_value): (&Counter, i64),
    source: &Value,
    quantity: &str,
) -> anyhow::Result<()> {
    let next = next_counter(database, INVENTORY_SEQUENCE, counter).await?;
    let before = posting_records(database).await?;
    success(routes.post(path, counter_request("force-split-collision", INVENTORY_SEQUENCE, counter, issued_value)).await?)?;
    let answer = routes.post(SPLIT, split_input("split-number-collision", source, quantity)).await;
    success(routes.post(path, counter_request("restore-after-split-collision", INVENTORY_SEQUENCE, counter, next)).await?)?;
    assert_eq!(next_counter(database, INVENTORY_SEQUENCE, counter).await?, next, "restored inventory counter");
    let answer = answer?;
    assert_eq!(answer["error"]["code"], "unique_violation", "{answer}");
    let constraint = primary_key_constraint(database, "inv", "inventory").await?;
    assert_eq!(answer["error"]["detail"]["constraint"], constraint);

    let id = field(source, "id")?;
    assert_stored_inventory(database, &BTreeMap::from([(id, source)]), Some(&[id]), &BTreeSet::new()).await?;
    assert_eq!(posting_records(database).await?, before, "failed split preserves headers, effects, and identity count");
    Ok(())
}

async fn assert_transaction_number_collision(
    routes: &Routes,
    database: &mut Observed,
    counter_path: &str,
    issued: &Value,
    source: &Value,
    master: &StockInputs,
) -> anyhow::Result<()> {
    let pattern: String = sqlx::query_scalar(
        "SELECT pattern FROM platform.number_sequence WHERE app = $1 AND name = $2",
    ).bind(APP).bind(TRANSACTION_SEQUENCE).fetch_one(&mut database.connection).await?;
    let pattern = parse(&pattern)?;
    let (counter, issued_value) = counter_value(&pattern, field(issued, "transaction_number")?)?;
    let next = next_counter(database, TRANSACTION_SEQUENCE, counter).await?;
    let constraint: String = sqlx::query_scalar(
        "SELECT constraint_row.conname::text FROM pg_catalog.pg_constraint AS constraint_row
         JOIN pg_catalog.pg_attribute AS attribute ON attribute.attrelid = constraint_row.conrelid
         WHERE constraint_row.conrelid = 'inv.inv_trx'::regclass AND constraint_row.contype = 'u'
           AND attribute.attname = 'number' AND constraint_row.conkey = ARRAY[attribute.attnum]",
    ).fetch_one(&mut database.connection).await?;

    let adjustment = posting_input("adjust-transaction-number-collision", Some(&master.reason), &[
        posting_line(source, "target_quantity", &json!("13")),
    ]);
    let opening = open_request("open-transaction-number-collision", PAST, &master.reason, &master.lines);
    let before = inventory_records(database).await?;
    for (operation, route, request) in [("adjust", ADJUST, adjustment), ("open", OPEN, opening)] {
        let set = counter_request(
            &format!("{operation}-reuse-transaction-number"), TRANSACTION_SEQUENCE, counter, issued_value,
        );
        assert_eq!(success(routes.post(counter_path, set).await?)?["value"], issued_value);
        let answer = routes.post(route, request).await;
        let restore = counter_request(
            &format!("{operation}-restore-transaction-counter"), TRANSACTION_SEQUENCE, counter, next,
        );
        assert_eq!(success(routes.post(counter_path, restore).await?)?["value"], next);

        let answer = answer?;
        assert_eq!(answer["error"]["code"], "unique_violation", "{route}: {answer}");
        assert_eq!(answer["error"]["detail"]["constraint"], constraint, "{route}");
        assert_eq!(inventory_records(database).await?, before, "{route} preserves stock, headers, and effects");
    }
    Ok(())
}

async fn primary_key_constraint(database: &mut Observed, schema: &str, table: &str) -> anyhow::Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT conname::text FROM pg_catalog.pg_constraint
         WHERE contype = 'p' AND conrelid = to_regclass(format('%I.%I', $1::text, $2::text))",
    )
    .bind(schema)
    .bind(table)
    .fetch_one(&mut database.connection)
    .await?)
}

async fn posting_records(database: &mut Observed) -> anyhow::Result<(Vec<String>, Vec<String>, i64)> {
    Ok(sqlx::query_as(
        "SELECT ARRAY(SELECT to_jsonb(header)::text FROM inv.inv_trx AS header ORDER BY header.id),
                ARRAY(SELECT to_jsonb(effect)::text FROM inv.inv_trx_line AS effect ORDER BY effect.id),
                (SELECT count(*) FROM inv.inventory)",
    ).fetch_one(&mut database.connection).await?)
}

async fn exercise_merge_mismatches(
    routes: &Routes,
    destination: &Value,
    reason: &Value,
) -> anyhow::Result<Value> {
    let location = read_value(routes, "/location/get", &json!({"id": destination["location_id"]})).await?;
    let alternate = create(routes, "location", json!({
        "facility_id": location["facility_id"], "status_id": location["status_id"],
        "type_id": location["type_id"], "number": "A03",
    })).await?;
    let active = lookup_id(routes, "inventory_status", "active").await?;
    let cases = [
        ("merge-different-location", "location_id", &alternate["id"]),
        ("merge-different-status", "status_id", &active),
    ];
    let lines = cases.map(|(_, attribute, value)| {
        let mut line = json!({
            "item_id": destination["item_id"], "item_revision_id": destination["item_revision_id"],
            "location_id": destination["location_id"], "status_id": destination["status_id"],
            "type_id": destination["type_id"], "quantity": destination["quantity"],
        });
        line[attribute] = value.clone();
        line
    });
    let opening = success(routes.post(OPEN, open_request("merge-mismatch-stock", PAST, reason, &lines)).await?)?;
    let opened = rows(&opening, "inventory")?;
    assert_eq!(opened.len(), lines.len());
    for (key, attribute, value) in cases {
        assert_ne!(&destination[attribute], value, "{attribute} must differ from the destination");
        let candidate = opened.iter().find(|row| &row[attribute] == value)
            .with_context(|| format!("no merge participant with {attribute} {value}"))?;
        let mut expected = destination.clone();
        expected[attribute] = value.clone();
        expected["id"] = candidate["id"].clone();
        expected["row_version"] = json!(1);
        assert_decimal_quantity(candidate, field(destination, "quantity")?)?;
        expected["quantity"] = candidate["quantity"].clone();
        assert_eq!(candidate, &expected);

        let request = merge_input(key, destination, &[destination, candidate], None);
        refusal(&routes.post(MERGE, request).await?, "invalid_input", "value.line[].inventory_id");
    }
    Ok(opening)
}

async fn assert_posting_replay(
    routes: &Routes,
    database: &mut Observed,
    path: &str,
    mut request: Value,
    original: &Value,
) -> anyhow::Result<()> {
    let before = posting_counts(database).await?;
    let transaction_id = field(original, "transaction_id")?;
    let effects = stored_effects(database, transaction_id).await?;
    let request_id = field(&request, "request_id")?;
    let mut retry = request.clone();
    retry["request_id"] = json!(format!("{request_id}-replay"));
    let changed_request_id = format!("{request_id}-changed-intent");
    let replay = success(routes.post(path, retry).await?)?;
    assert_eq!(&replay, original, "{path} replay returns the original posting");
    assert_eq!(posting_counts(database).await?, before, "{path} replay adds no header or identity");
    assert_eq!(stored_effects(database, transaction_id).await?, effects, "{path} replay preserves effects");

    request["request_id"] = json!(changed_request_id);
    request["value"]["memo"] = json!("Changed intent");
    refusal(&routes.post(path, request).await?, "idempotency_conflict", "value.idempotency_key");
    assert_eq!(stored_effects(database, transaction_id).await?, effects, "{path} changed intent preserves effects");
    Ok(())
}

async fn stored_effects(database: &mut Observed, transaction_id: &str) -> anyhow::Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT to_jsonb(effect) || jsonb_build_object(
                    'src_quantity', effect.src_quantity::text, 'dst_quantity', effect.dst_quantity::text)
         FROM inv.inv_trx_line AS effect
         WHERE effect.inv_trx_id = $1::text::uuid
         ORDER BY effect.line_number",
    ).bind(transaction_id).fetch_all(&mut database.connection).await?)
}

async fn posting_counts(database: &mut Observed) -> anyhow::Result<(i64, i64)> {
    Ok(sqlx::query_as("SELECT (SELECT count(*) FROM inv.inv_trx), (SELECT count(*) FROM inv.inventory)")
        .fetch_one(&mut database.connection)
        .await?)
}

async fn exercise_location_update(routes: &Routes, location: &Value) -> anyhow::Result<()> {
    let path = wamn_routes::route_path("", "location", "update");
    let inactive = lookup_id(routes, "location_status", "inactive").await?;
    let name = "Inactive location";
    let updated = success(routes.post(&path, json!({
        "request_id": "deactivate-source", "id": location["id"],
        "expected_row_version": location["row_version"],
        "change": {"name": name, "status_id": inactive},
    })).await?)?;
    assert_eq!(updated["id"], location["id"]);
    assert_eq!(updated["name"], name);
    assert_eq!(updated["status_id"], inactive);
    assert_eq!(revision(&updated)?, revision(location)? + 1);

    let stale = routes.post(&path, json!({
        "request_id": "stale-location", "id": location["id"],
        "expected_row_version": location["row_version"], "change": {"name": "Stale name"},
    })).await?;
    assert_eq!(stale["error"]["code"], "concurrency_conflict", "{stale}");
    assert_eq!(stale["error"]["detail"]["expected_row_version"], location["row_version"]);
    assert_eq!(stale["error"]["detail"]["observed_row_version"], updated["row_version"]);

    let non_writable = routes.post(&path, json!({
        "request_id": "change-facility", "id": location["id"],
        "expected_row_version": updated["row_version"], "change": {"facility_id": location["facility_id"]},
    })).await?;
    refusal(&non_writable, "invalid_input", "input");
    let stored = read_value(routes, "/location/get", &json!({"id": location["id"]})).await?;
    assert_eq!(stored["name"], name);
    assert_eq!(stored["status_id"], inactive);
    assert_eq!(stored["facility_id"], location["facility_id"]);
    assert_eq!(stored["row_version"], updated["row_version"]);
    Ok(())
}

async fn exercise_other_master_updates(
    routes: &Routes,
    manifest: &Value,
) -> anyhow::Result<()> {
    let models = manifest["models"].as_object().context("package models")?;
    let operations = manifest["compiled_operations"].as_object().context("compiled operations")?;
    for (name, compiled) in operations {
        if compiled["operation"]["type"] != "create" {
            continue;
        }
        let model = name.strip_suffix(".create").context("generated create names its model")?;
        operation_http_path(manifest, &compiled["operation"])?;
        let operation = operations.get(&format!("{model}.update"))
            .with_context(|| format!("missing update for {model}"))?;
        let update = operation_http_path(manifest, &operation["operation"])?;
        if model == "location" {
            continue;
        }
        let ops = &models.get(model).with_context(|| format!("missing model {model}"))?["operations"];
        let writable = rows(&ops["update"], "writable_fields")?;
        let field = writable.iter().filter_map(Value::as_str)
            .find(|field| matches!(*field, "name" | "description"))
            .with_context(|| format!("{model} has a writable description or name"))?;
        let query = wamn_routes::route_path("", model, "query");
        let page = read_value(routes, &query, &json!({"limit": 1})).await?;
        let row = rows(&page, "item")?.first().with_context(|| format!("a fixture row for {model}"))?;
        let get = wamn_routes::route_path("", model, "get");
        let record = read_value(routes, &get, &json!({"id": row["id"]})).await?;
        let id = record["id"].as_str().context("master data ID")?;
        let non_writable = rows(&ops["create"], "writable_fields")?.iter()
            .filter(|column| !writable.contains(column)).filter_map(Value::as_str)
            .find(|column| !record[*column].is_null())
            .with_context(|| format!("{model} has a populated field writable only on create"))?;
        let non_writable_value = &record[non_writable];
        let value = "Updated for acceptance";
        let updated = success(routes.post(update, json!({
            "request_id": id, "id": id,
            "expected_row_version": record["row_version"], "change": {(field): value},
        })).await?)?;
        assert_eq!(updated["id"], record["id"]);
        assert_eq!(updated[field], value);
        assert_eq!(revision(&updated)?, revision(&record)? + 1);

        let stale = routes.post(update, json!({
            "request_id": format!("{id}-stale"), "id": id,
            "expected_row_version": record["row_version"], "change": {(field): "Stale value"},
        })).await?;
        assert_eq!(stale["error"]["code"], "concurrency_conflict", "{model}");
        assert_eq!(stale["error"]["detail"]["expected_row_version"], record["row_version"]);
        assert_eq!(stale["error"]["detail"]["observed_row_version"], updated["row_version"]);

        let invalid = routes.post(update, json!({
            "request_id": format!("{id}-non-writable"), "id": id,
            "expected_row_version": updated["row_version"], "change": {(non_writable): non_writable_value},
        })).await?;
        refusal(&invalid, "invalid_input", "input");

        let stored = read_value(routes, &get, &json!({"id": id})).await?;
        assert_eq!(stored["id"], record["id"]);
        assert_eq!(stored[field], value);
        assert_eq!(&stored[non_writable], non_writable_value);
        assert_eq!(stored["row_version"], updated["row_version"]);
    }
    Ok(())
}

async fn assert_move_with_reason(
    routes: &Routes,
    database: &mut Observed,
    stock: &Value,
    destination: &Value,
    reason: &Value,
) -> anyhow::Result<()> {
    let current = read_stock(routes, stock).await?;
    let moved = success(routes.post(MOVE, posting_input("move-with-reason", Some(reason), &[
        posting_line(&current, "dst_location_id", &destination["id"]),
    ])).await?)?;
    let updated = posting_row(&moved, &current)?;
    assert_eq!(updated["location_id"], destination["id"]);
    let generated = read_value(routes, "/inventory/get", &json!({"id": stock["id"]})).await?;
    assert_eq!(generated["id"], stock["id"]);
    assert_eq!(generated["row_version"], updated["row_version"]);
    assert_eq!(revision(&generated)?, revision(&current)? + 1);
    let stored: i32 = sqlx::query_scalar("SELECT reason_id FROM inv.inv_trx WHERE id = $1::text::uuid")
        .bind(field(&moved, "transaction_id")?)
        .fetch_one(&mut database.connection)
        .await?;
    assert_eq!(&json!(stored), reason);
    Ok(())
}

fn posting_input(key: &str, reason: Option<&Value>, line: &[Value]) -> Value {
    let mut input = json!({"request_id": key, "value": {
        "idempotency_key": key, "occurred_at": PAST, "line": line,
    }});
    if let Some(reason) = reason {
        input["value"]["reason_id"] = reason.clone();
    }
    input
}

fn posting_line(stock: &Value, field: &str, value: &Value) -> Value {
    json!({"inventory_id": stock["id"], "expected_row_version": stock["row_version"], field: value})
}

fn split_input(key: &str, stock: &Value, quantity: &str) -> Value {
    json!({"request_id": key, "value": {
        "idempotency_key": key, "occurred_at": PAST, "inventory_id": stock["id"],
        "expected_row_version": stock["row_version"], "split_quantity": quantity,
    }})
}

fn merge_input(key: &str, destination: &Value, participants: &[&Value], reason: Option<&Value>) -> Value {
    let lines: Vec<_> = participants.iter().map(|row| {
        json!({"inventory_id": row["id"], "expected_row_version": row["row_version"]})
    }).collect();
    let mut input = posting_input(key, reason, &lines);
    input["value"]["dst_inventory_id"] = destination["id"].clone();
    input
}

fn revision(stock: &Value) -> anyhow::Result<i64> {
    stock["row_version"].as_i64().context("inventory row version")
}

fn posting_row<'a>(posting: &'a Value, stock: &Value) -> anyhow::Result<&'a Value> {
    rows(posting, "inventory")?.iter().find(|row| row["id"] == stock["id"])
        .with_context(|| format!("no effect for {}", stock["id"]))
}

fn assert_stale(answer: &Value, observed: &Value, expected_revision: &Value) {
    assert_eq!(answer["error"]["code"], "stale_revision", "{answer}");
    let detail = &answer["error"]["detail"];
    assert_eq!(detail["id"], observed["id"]);
    assert_eq!(&detail["expected_row_version"], expected_revision);
    assert_eq!(detail["observed_row_version"], observed["row_version"]);
}

async fn read_stock(routes: &Routes, stock: &Value) -> anyhow::Result<Value> {
    let answer = read_value(routes, CURRENT, &json!({"id": stock["id"]})).await?;
    let [row] = rows(&answer, "rows")? else {
        anyhow::bail!("inventory.current did not answer one row for {}", stock["id"]);
    };
    Ok(row.clone())
}

async fn assert_posting(
    database: &mut Observed,
    result: &Value,
    effect: &str,
    expected: &[(&Value, Value)],
) -> anyhow::Result<()> {
    assert_eq!(rows(result, "inventory")?.len(), expected.len());
    let mut effects = Vec::with_capacity(expected.len());
    for (before, changes) in expected {
        let after = posting_row(result, before)?;
        let mut expected_state = before.as_object().context("prior inventory state")?.clone();
        expected_state.extend(changes.as_object().context("inventory changes")?.clone());
        expected_state.insert("row_version".into(), json!(revision(before)? + 1));
        if effect == "merge" {
            let quantity = expected_state.get("quantity").and_then(Value::as_str).context("expected quantity")?;
            assert_decimal_quantity(after, quantity)?;
            expected_state.insert("quantity".into(), after["quantity"].clone());
        }
        assert_eq!(after.as_object().context("result inventory state")?, &expected_state, "state for {}", before["id"]);
        effects.push((Some(*before), after));
    }
    assert_effects(database, result, effect, &effects).await
}

fn decimal_value(quantity: &str) -> &str {
    if quantity.contains('.') {
        quantity.trim_end_matches('0').trim_end_matches('.')
    } else {
        quantity
    }
}

fn assert_decimal_quantity(row: &Value, expected: &str) -> anyhow::Result<()> {
    assert_eq!(decimal_value(field(row, "quantity")?), decimal_value(expected), "quantity for {}", row["id"]);
    Ok(())
}

async fn assert_split<'a>(
    database: &mut Observed,
    result: &'a Value,
    source: &Value,
    remaining: &str,
    split_quantity: &str,
    pattern: &Pattern,
    issued_ids: &mut BTreeSet<&'a str>,
) -> anyhow::Result<&'a Value> {
    let inventory = rows(result, "inventory")?;
    assert_eq!(inventory.len(), 2);
    let updated = posting_row(result, source)?;
    let opened = inventory.iter().find(|row| row["id"] != source["id"]).context("new split identity")?;
    let id = field(opened, "id")?;
    counter_value(pattern, id)?;
    assert!(issued_ids.insert(id), "split reused inventory identity {id}");
    let mut expected = source.clone();
    expected["row_version"] = json!(revision(source)? + 1);
    assert_decimal_quantity(updated, remaining)?;
    expected["quantity"] = updated["quantity"].clone();
    assert_eq!(updated, &expected);
    expected["id"] = opened["id"].clone();
    expected["row_version"] = json!(1);
    assert_decimal_quantity(opened, split_quantity)?;
    expected["quantity"] = opened["quantity"].clone();
    assert_eq!(opened, &expected);
    assert_effects(database, result, "split", &[(Some(source), updated), (None, opened)]).await?;
    Ok(opened)
}

async fn assert_effects(
    database: &mut Observed,
    result: &Value,
    effect: &str,
    expected: &[(Option<&Value>, &Value)],
) -> anyhow::Result<()> {
    let ledger = sqlx::query(
        "SELECT effect.inventory_id, effect_type.code, effect.ref,
                sign(effect.dst_quantity - effect.src_quantity)::integer AS direction,
                sum(effect.dst_quantity - effect.src_quantity) OVER () = 0 AS conserved,
                stock.row_version,
                CASE WHEN effect_type.code IN ('split', 'merge') THEN
                    stock.quantity = effect.dst_quantity
                    AND stock.quantity = (SELECT sum(history.dst_quantity - history.src_quantity)
                        FROM inv.inv_trx_line AS history WHERE history.inventory_id = stock.id)
                END AS reconciles,
                jsonb_build_object('quantity', effect.src_quantity::text, 'status_id', effect.src_status_id,
                    'location_id', effect.src_location_id, 'type_id', effect.src_inventory_type_id,
                    'parent_inventory_id', effect.src_parent_inventory_id,
                    'item_revision_id', effect.src_item_revision_id) AS before,
                jsonb_build_object('quantity', effect.dst_quantity::text, 'status_id', effect.dst_status_id,
                    'location_id', effect.dst_location_id, 'type_id', effect.dst_inventory_type_id,
                    'parent_inventory_id', effect.dst_parent_inventory_id,
                    'item_revision_id', effect.dst_item_revision_id) AS after
         FROM inv.inv_trx_line AS effect
         JOIN inv.inv_trx_line_type AS effect_type ON effect_type.id = effect.type_id
         JOIN inv.inventory AS stock ON stock.id = effect.inventory_id
         WHERE effect.inv_trx_id = $1::text::uuid",
    ).bind(field(result, "transaction_id")?).fetch_all(&mut database.connection).await?;
    assert_eq!(ledger.len(), expected.len());
    let opening = json!({"quantity": "0"});
    let grouped = matches!(effect, "split" | "merge");
    for (before, changes) in expected {
        let id = field(changes, "id")?;
        let stored = ledger.iter().find(|row| row.get::<&str, _>("inventory_id") == id)
            .with_context(|| format!("no stored {effect} effect for {id}"))?;
        assert_eq!(stored.get::<&str, _>("code"), effect);
        assert_eq!(stored.get::<Option<&str>, _>("ref"), grouped.then_some("1"));
        if grouped {
            let gains_stock = if effect == "split" {
                before.is_none()
            } else {
                decimal_value(field(changes, "quantity")?) != "0"
            };
            assert_eq!(stored.get::<i32, _>("direction"), if gains_stock { 1 } else { -1 });
            assert!(stored.get::<bool, _>("conserved"), "{effect} must conserve quantity");
            assert_eq!(i64::from(stored.get::<i32, _>("row_version")), revision(changes)?);
            assert!(stored.get::<bool, _>("reconciles"), "{effect} quantity and ledger differ for {id}");
        }
        for (column, expected_state) in [("before", before.unwrap_or(&opening)), ("after", *changes)] {
            let state: Value = stored.try_get(column)?;
            for (name, value) in state.as_object().context("stored effect state")? {
                if grouped && name == "quantity" {
                    assert_eq!(
                        decimal_value(field(&state, name)?),
                        decimal_value(field(expected_state, name)?),
                        "{column} {name} for {id}"
                    );
                } else {
                    assert_eq!(value, &expected_state[name], "{column} {name} for {id}");
                }
            }
        }
    }
    Ok(())
}

async fn assert_reconciled(
    database: &mut Observed,
    postings: &[(&Value, &str, Option<&Value>)],
    decimal_postings: &[&Value],
    baseline: &InventoryRecords,
) -> anyhow::Result<()> {
    let mut decimal_ids = BTreeSet::new();
    for posting in decimal_postings {
        for row in rows(posting, "inventory")? {
            decimal_ids.insert(field(row, "id")?);
        }
    }
    let mut expected = baseline.inventory.iter().map(|row| Ok((field(row, "id")?, row)))
        .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
    for (posting, _, _) in postings {
        for row in rows(posting, "inventory")? {
            expected.insert(field(row, "id")?, row);
        }
    }
    assert_stored_inventory(database, &expected, None, &decimal_ids).await
}

async fn assert_stored_inventory(
    database: &mut Observed,
    expected: &BTreeMap<&str, &Value>,
    selected_ids: Option<&[&str]>,
    decimal_ids: &BTreeSet<&str>,
) -> anyhow::Result<()> {
    let stored = sqlx::query(
        "SELECT stock.id,
                to_jsonb(stock) || jsonb_build_object('quantity', stock.quantity::text) AS state,
                stock.quantity = (SELECT sum(effect.dst_quantity - effect.src_quantity)
                    FROM inv.inv_trx_line AS effect WHERE effect.inventory_id = stock.id) AS reconciles
         FROM inv.inventory AS stock
         WHERE $1::text[] IS NULL OR stock.id = ANY($1::text[])",
    ).bind(selected_ids).fetch_all(&mut database.connection).await?;
    assert_eq!(stored.len(), expected.len());
    for row in stored {
        let id: &str = row.try_get("id")?;
        let state = expected.get(id).with_context(|| format!("unexpected inventory id {id}"))?;
        let stored_state: Value = row.try_get("state")?;
        let stored_quantity = field(&stored_state, "quantity")?;
        let expected_quantity = field(state, "quantity")?;
        if decimal_ids.contains(id) {
            assert_eq!(decimal_value(stored_quantity), decimal_value(expected_quantity), "quantity for {id}");
        } else {
            assert_eq!(stored_quantity, expected_quantity, "quantity for {id}");
        }
        for (name, value) in state.as_object().context("posting inventory row")? {
            if name != "quantity" {
                assert_eq!(stored_state.get(name), Some(value), "{name} for {id}");
            }
        }
        assert!(row.try_get::<bool, _>("reconciles")?, "quantity and ledger differ for {id}");
    }
    Ok(())
}

async fn exercise_read_permissions(
    app: &mut App,
    manifest: &Value,
    inventory_id: &str,
    transaction_id: &str,
) -> anyhow::Result<()> {
    let app_url = app.env.app_api_url(APP)?;
    let inputs = BTreeMap::from([
        ("inventory.current", json!({"id": inventory_id})),
        ("inventory.history", json!({"inventory_id": inventory_id})),
        ("inventory.transaction", json!({"transaction_id": transaction_id})),
        ("inventory.trace", json!({"inventory_id": inventory_id, "direction": "forward"})),
    ]);
    let operations = manifest["compiled_operations"].as_object().context("compiled operations")?;
    let routes = manifest["deploy"]["routes"].as_object().context("deployed routes")?;
    let http_paths = |operation: &str| -> anyhow::Result<Vec<&str>> {
        let paths = routes.values().filter(|route| {
            route["definition"]["type"] == "http" && route["registered-operation"] == operation
        }).map(|route| field(&route["definition"]["route"], "path"))
            .collect::<anyhow::Result<Vec<_>>>()?;
        ensure!(!paths.is_empty(), "missing HTTP routes for {operation}");
        Ok(paths)
    };
    let mut reads = Vec::new();
    for (name, compiled) in operations {
        let operation = &compiled["operation"];
        let read_type = field(operation, "type")?;
        let input = match read_type {
            "projection" => inputs.get(name.as_str())
                .with_context(|| format!("missing permission test input for {name}"))?.clone(),
            "query" => json!({}),
            "get" => {
                let (model, _) = name.rsplit_once('.').context("generated get names its model")?;
                let query = operations.get(&format!("{model}.query"))
                    .with_context(|| format!("missing query to find an ID for {name}"))?;
                let query_paths = http_paths(field(&query["operation"], "operation")?)?;
                let page = read_value(&app.routes, query_paths[0], &json!({})).await?;
                let id = rows(&page, "item")?.first().and_then(|row| row.get("id"))
                    .filter(|id| !id.is_null()).with_context(|| format!("missing fixture ID for {name}"))?;
                json!({"id": id})
            }
            _ => continue,
        };
        let (model, _) = name.rsplit_once('.').context("a read names its model or interface")?;
        ensure!(
            !matches!(model, "inv_trx" | "inv_trx_line"),
            "ledger model exposes a direct read: {name}",
        );
        let operation = field(operation, "operation")?;
        let paths = http_paths(operation)?;
        for path in &paths {
            read_value(&app.routes, path, &input).await?;
        }
        reads.push((read_type, operation, paths, input));
    }
    assert!(!reads.is_empty(), "the manifest declares reads");

    for (index, (read_type, operation, paths, input)) in reads.iter().enumerate() {
        let reference = sealed_operation_reference(operation);
        request::wamn(&app.env.org, &[
            "revoke-permission", "--app-url", &app_url,
            "--role", common::CALLER_ROLE, "--operation", reference,
        ]).await?;
        let reader = format!("inventory-reader-{index}");
        let (_, bearer) = request::caller(
            &app.env.org, &app.env.triple, &app.env.file, &reader, "Inventory reader",
        ).await?;
        app.routes.bearer = bearer;
        for path in paths {
            let (status, answer) = read(&app.routes, path, input).await?;
            assert_eq!(status, 403, "{path}");
            assert_eq!(answer["error"]["code"], "permission-denied");
            assert_eq!(answer["error"]["operation"], *operation);
        }
        if *read_type == "projection" {
            for (_, other, other_paths, other_input) in &reads {
                if operation != other {
                    for path in other_paths {
                        read_value(&app.routes, path, other_input).await?;
                    }
                }
            }
        }

        request::wamn(&app.env.org, &[
            "grant-permission", "--app-url", &app_url,
            "--role", common::CALLER_ROLE, "--operation", reference,
        ]).await?;
    }
    Ok(())
}

async fn ledger_facts(
    database: &mut Observed,
    inventory_ids: Option<&[&str]>,
    transaction_id: Option<&str>,
) -> anyhow::Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        r#"SELECT jsonb_build_object(
                 'id', line.id, 'inventory_id', line.inventory_id, 'transaction_id', header.id,
                 'line_number', line.line_number, 'ref', line.ref, 'reason_id', header.reason_id,
                 'action_id', line.type_id,
                 'src_quantity', line.src_quantity::text, 'dst_quantity', line.dst_quantity::text,
                 'src_location_id', line.src_location_id, 'dst_location_id', line.dst_location_id,
                 'src_status_id', line.src_status_id, 'dst_status_id', line.dst_status_id,
                 'src_inventory_type_id', line.src_inventory_type_id, 'dst_inventory_type_id', line.dst_inventory_type_id,
                 'src_item_revision_id', line.src_item_revision_id, 'dst_item_revision_id', line.dst_item_revision_id,
                 'occurred_at', to_char(header.occurred_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
                 'created_at', to_char(header.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'))
           FROM inv.inv_trx_line AS line
           JOIN inv.inv_trx AS header ON header.id = line.inv_trx_id
           WHERE ($1::text[] IS NULL OR line.inventory_id = ANY($1::text[]))
             AND ($2::text IS NULL OR header.id = $2::text::uuid)"#,
    ).bind(inventory_ids).bind(transaction_id).fetch_all(&mut database.connection).await?)
}

fn assert_business_order<'a>(effects: impl Iterator<Item = &'a Value>) {
    let mut previous = None;
    for effect in effects {
        let key = (
            effect["occurred_at"].as_str(),
            effect["created_at"].as_str(),
            effect["transaction_id"].as_str(),
            effect["line_number"].as_i64(),
        );
        assert!(previous.is_none_or(|prior| prior < key), "effect is out of business order: {}", effect["id"]);
        previous = Some(key);
    }
}

fn assert_ledger_fields<'a>(actual: impl Iterator<Item = &'a Value>, observed: &[Value], labels: &StockLabels) {
    let mut by_id: BTreeMap<_, _> = observed.iter()
        .map(|effect| (effect["id"].as_str().expect("stored effect ID"), effect.as_object().expect("effect facts")))
        .collect();
    for effect in actual {
        let id = effect["id"].as_str().expect("returned effect ID");
        let stored = by_id.remove(id).unwrap_or_else(|| panic!("unexpected or repeated effect {id}"));
        for (name, value) in stored {
            assert_eq!(effect.get(name), Some(value), "effect {id} field {name}");
        }
        for (name, column) in [("reason_code", "code"), ("reason_name", "name")] {
            let expected = fixture_label(&labels.reasons, &stored["reason_id"], column);
            assert_eq!(effect.get(name), Some(expected), "effect {id} field {name}");
        }
        for (name, column) in [("action", "code"), ("action_name", "name")] {
            let expected = fixture_label(&labels.actions, &stored["action_id"], column);
            assert_eq!(effect.get(name), Some(expected), "effect {id} field {name}");
        }
        for side in ["src", "dst"] {
            for (column, records, label_column, result_column) in [
                ("location_id", labels.locations.as_slice(), "number", "location_number"),
                ("status_id", labels.statuses.as_slice(), "code", "status_code"),
                ("inventory_type_id", std::slice::from_ref(&labels.inventory_type), "code", "inventory_type_code"),
                ("item_revision_id", labels.revisions.as_slice(), "revision", "item_revision"),
            ] {
                let id_column = format!("{side}_{column}");
                let expected = fixture_label(records, &stored[&id_column], label_column);
                let name = format!("{side}_{result_column}");
                assert_eq!(effect.get(&name), Some(expected), "effect {id} field {name}");
            }
        }
    }
    assert!(by_id.is_empty(), "read includes every stored effect");
}

fn assert_transaction_posting(detail: &[Value], posting: &Value) -> anyhow::Result<()> {
    let changed = rows(posting, "inventory")?;
    assert_eq!(detail.len(), changed.len());
    assert!(detail.windows(2).all(|pair| pair[0]["line_number"].as_i64() < pair[1]["line_number"].as_i64()));
    let mut posted = changed.iter().map(|stock| Ok((field(stock, "id")?, &stock["quantity"])))
        .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
    for effect in detail {
        let id = field(effect, "inventory_id")?;
        let quantity = posted.remove(id).with_context(|| format!("posting changed {id} once"))?;
        assert_eq!(effect["transaction_id"], posting["transaction_id"]);
        assert_eq!(effect["transaction_number"], posting["transaction_number"]);
        assert_eq!(&effect["dst_quantity"], quantity);
    }
    Ok(())
}

async fn exercise_history(
    routes: &Routes,
    database: &mut Observed,
    initial: &Value,
    future: &Value,
    reason: &Value,
    retained_ids: [&str; 2],
    foreign_cursor: &str,
    labels: &StockLabels,
) -> anyhow::Result<()> {
    const PAGE_SIZE: usize = 100;
    const BACKDATED: &str = "2019-01-02T03:04:05Z";
    const FINAL_QUANTITY: &str = "12.5";

    let id = field(initial, "id")?;
    let existing = ledger_facts(database, Some(&[id]), None).await?;
    let mut stock = initial.clone();
    let mut adjustments = Vec::new();
    for index in existing.len()..=PAGE_SIZE {
        let target = json!(if index % 2 == 0 { "2" } else { "3" });
        let posting = success(routes.post(ADJUST, posting_input(
            &format!("history-adjust-{index}"),
            Some(reason),
            &[posting_line(&stock, "target_quantity", &target)],
        )).await?)?;
        adjustments.push(field(&posting, "transaction_id")?.to_owned());
        stock = posting_row(&posting, &stock)?.clone();
    }
    let mut input = posting_input("history-backdated", Some(reason), &[
        posting_line(&stock, "target_quantity", &json!(FINAL_QUANTITY)),
    ]);
    input["value"]["occurred_at"] = json!(BACKDATED);
    let backdated = success(routes.post(ADJUST, input).await?)?;
    let current = read_stock(routes, &stock).await?;
    assert_decimal_quantity(&current, FINAL_QUANTITY)?;

    let expected = ledger_facts(database, Some(&[id]), None).await?;
    assert!(expected.len() > PAGE_SIZE);
    let first = read_value(routes, HISTORY, &json!({"inventory_id": id})).await?;
    let first_page = rows(&first, "rows")?;
    assert_eq!(first_page.len(), PAGE_SIZE);
    let after = field(first_page.last().context("last effect on first page")?, "cursor")?;
    let second = read_value(routes, HISTORY, &json!({"inventory_id": id, "after_cursor": after})).await?;
    let last_page = rows(&second, "rows")?;
    let first_transaction = field(&backdated, "transaction_id")?;
    let last_transaction = field(future, "transaction_id")?;
    let prior = existing.iter().filter(|effect| effect["transaction_id"] != last_transaction)
        .map(|effect| field(effect, "transaction_id")).collect::<anyhow::Result<Vec<_>>>()?;
    let expected_order = std::iter::once(first_transaction).chain(prior)
        .chain(adjustments.iter().map(String::as_str)).chain(std::iter::once(last_transaction));
    let actual_order = first_page.iter().chain(last_page)
        .map(|row| field(&row["effect"], "transaction_id")).collect::<anyhow::Result<Vec<_>>>()?;
    assert!(actual_order.into_iter().eq(expected_order), "history follows the posted business times");
    let before = field(last_page.first().context("first effect on final page")?, "cursor")?;
    let previous = read_value(routes, HISTORY, &json!({"inventory_id": id, "before_cursor": before})).await?;

    let backward = rows(&previous, "rows")?;
    assert_ledger_fields(first_page.iter().chain(last_page).map(|row| &row["effect"]), &expected, labels);
    assert_business_order(first_page.iter().chain(last_page).map(|row| &row["effect"]));
    assert_eq!(backward, first_page);
    let forward: Vec<_> = first_page.iter().chain(last_page).collect();
    let end = forward.len() - 1;
    let before = field(last_page.last().context("last effect on final page")?, "cursor")?;
    let nearest = read_value(routes, HISTORY, &json!({"inventory_id": id, "before_cursor": before})).await?;
    assert!(rows(&nearest, "rows")?.iter().eq(forward[end - PAGE_SIZE..end].iter().copied()));
    for row in first_page.iter().chain(last_page.iter()).chain(backward.iter()) {
        assert_eq!(row["cursor"], row["effect"]["id"]);
    }
    for (name, boundary) in [
        ("after_cursor", last_page.last()),
        ("before_cursor", backward.first()),
    ] {
        let cursor = field(boundary.context("page boundary")?, "cursor")?;
        let empty = read_value(routes, HISTORY, &json!({"inventory_id": id, (name): cursor})).await?;
        assert!(rows(&empty, "rows")?.is_empty());
    }

    let earlier = &first_page[0]["effect"];
    let later = last_page.iter().map(|row| &row["effect"])
        .find(|effect| effect["transaction_id"] == future["transaction_id"])
        .context("future opening appears after backdated history")?;
    assert_eq!(earlier["transaction_id"], backdated["transaction_id"]);
    assert_eq!(earlier["src_quantity"], stock["quantity"]);
    assert_eq!(earlier["dst_quantity"], FINAL_QUANTITY);
    assert!(field(earlier, "created_at")? > field(later, "created_at")?);

    let unknown = uuid::Uuid::nil().to_string();
    for (name, cursor) in [("after_cursor", unknown.as_str()), ("before_cursor", foreign_cursor)] {
        let (status, answer) = read(routes, HISTORY, &json!({"inventory_id": id, (name): cursor})).await?;
        assert_eq!(status, 200);
        refusal(&answer[0], "invalid_input", "cursor");
    }
    for retained in retained_ids {
        let stored = ledger_facts(database, Some(&[retained]), None).await?;
        let history = read_value(routes, HISTORY, &json!({"inventory_id": retained})).await?;
        let returned = rows(&history, "rows")?;
        assert_ledger_fields(returned.iter().map(|row| &row["effect"]), &stored, labels);
        assert_business_order(returned.iter().map(|row| &row["effect"]));
    }
    Ok(())
}

fn split_child<'a>(posting: &'a Value, source: &str) -> anyhow::Result<&'a str> {
    let child = rows(posting, "inventory")?.iter().find(|stock| stock["id"] != source)
        .context("split posting has a new identity")?;
    field(child, "id")
}

async fn exercise_merge_trace_limits(
    routes: &Routes,
    database: &mut Observed,
    opening_reason: &Value,
    opening_line: Value,
    merge_line_maximum: usize,
    labels: &StockLabels,
) -> anyhow::Result<()> {
    const IDENTITY_MAXIMUM: usize = 128;
    let extra_count = (IDENTITY_MAXIMUM + 1).checked_sub(merge_line_maximum)
        .context("the full merge fits the trace identity maximum")?;

    let first_open = success(routes.post(OPEN, open_request(
        "trace-full-open", PAST, opening_reason, &vec![opening_line.clone(); merge_line_maximum],
    )).await?)?;
    let participants: Vec<_> = rows(&first_open, "inventory")?.iter().collect();
    assert_eq!(participants.len(), merge_line_maximum);
    let destination = *participants.first().context("the full merge has a destination")?;
    let destination_id = field(destination, "id")?;
    let first_merge = success(routes.post(
        MERGE, merge_input("trace-full-merge", destination, &participants, None),
    ).await?)?;
    assert_backward_merge_trace(
        routes, database, destination_id, &[&first_merge], merge_line_maximum, IDENTITY_MAXIMUM, labels,
    ).await?;

    let extra_open = success(routes.post(OPEN, open_request(
        "trace-extra-open", PAST, opening_reason, &vec![opening_line; extra_count],
    )).await?)?;
    let destination = posting_row(&first_merge, destination)?;
    let participants: Vec<_> = std::iter::once(destination)
        .chain(rows(&extra_open, "inventory")?).collect();
    let second_merge = success(routes.post(
        MERGE, merge_input("trace-extra-merge", destination, &participants, None),
    ).await?)?;
    assert_backward_merge_trace(
        routes, database, destination_id, &[&first_merge, &second_merge],
        IDENTITY_MAXIMUM + 1, IDENTITY_MAXIMUM, labels,
    ).await
}

async fn assert_backward_merge_trace(
    routes: &Routes,
    database: &mut Observed,
    destination: &str,
    merges: &[&Value],
    participant_count: usize,
    identity_maximum: usize,
    labels: &StockLabels,
) -> anyhow::Result<()> {
    let mut links = Vec::new();
    for &merge in merges {
        for stock in rows(merge, "inventory")? {
            let id = field(stock, "id")?;
            if id != destination {
                links.push((merge, id, destination));
            }
        }
    }
    let members: BTreeSet<_> = std::iter::once(destination)
        .chain(links.iter().map(|(_, source, _)| *source)).collect();
    assert_eq!(members.len(), participant_count);

    let result = read_value(routes, TRACE, &json!({
        "direction": "backward", "inventory_id": destination,
    })).await?;
    assert_eq!(result["truncated"], participant_count > identity_maximum);
    let identities = rows(&result, "identities")?;
    let retained = identities.iter().map(|identity| field(identity, "id"))
        .collect::<anyhow::Result<BTreeSet<_>>>()?;
    assert_eq!(retained.len(), participant_count.min(identity_maximum));
    assert!(retained.contains(destination));
    assert!(retained.is_subset(&members));
    links.retain(|(_, source, _)| retained.contains(source));
    assert_trace_rows(database, &result, &links, labels).await
}

async fn assert_trace_rows(
    database: &mut Observed,
    result: &Value,
    links: &[(&Value, &str, &str)],
    labels: &StockLabels,
) -> anyhow::Result<()> {
    let ids: Vec<_> = links.iter().flat_map(|(_, from, to)| [*from, *to])
        .collect::<BTreeSet<_>>().into_iter().collect();
    let stored = ledger_facts(database, Some(&ids), None).await?;
    let effects = rows(result, "effects")?;
    assert_ledger_fields(effects.iter(), &stored, labels);
    assert_business_order(effects.iter());

    let mut seen_ids = BTreeSet::new();
    let ordered_ids = effects.iter().map(|effect| field(effect, "inventory_id"))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let ordered_ids: Vec<_> = ordered_ids.into_iter().filter(|id| seen_ids.insert(*id)).collect();
    let identities = rows(result, "identities")?;
    let actual_ids = identities.iter().map(|row| field(row, "id"))
        .collect::<anyhow::Result<Vec<_>>>()?;
    assert_eq!(actual_ids, ordered_ids);
    let states: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'id', stock.id, 'item_id', stock.item_id, 'status_id', stock.status_id, 'quantity', stock.quantity::text)
         FROM inv.inventory AS stock
         WHERE stock.id = ANY($1::text[])",
    ).bind(&ids[..]).fetch_all(&mut database.connection).await?;
    for identity in identities {
        let state = states.iter().find(|row| row["id"] == identity["id"])
            .context("trace includes the stored identity")?;
        for (name, value) in state.as_object().context("stored identity facts")? {
            assert_eq!(identity.get(name), Some(value), "trace identity {} field {name}", state["id"]);
        }
        let item_number = fixture_label(&labels.items, &state["item_id"], "number");
        let status_code = fixture_label(&labels.statuses, &state["status_id"], "code");
        assert_eq!(identity.get("item_number"), Some(item_number));
        assert_eq!(identity.get("status_code"), Some(status_code));
    }

    let effect_positions = effects.iter().enumerate().map(|(index, effect)| {
        Ok((field(effect, "id")?, index))
    }).collect::<anyhow::Result<BTreeMap<_, _>>>()?;
    let mut expected_edges = BTreeMap::new();
    for (posting, from, to) in links {
        let transaction_id = field(posting, "transaction_id")?;
        let stored_effect = |id: &str| stored.iter().find(|effect| {
            effect["transaction_id"] == transaction_id && effect["inventory_id"] == id
        }).context("trace edge has a stored contributing effect");
        let source = stored_effect(from)?;
        let destination = stored_effect(to)?;
        let source_id = field(source, "id")?;
        let destination_id = field(destination, "id")?;
        expected_edges.insert((source_id, destination_id), json!({
            "transaction_id": transaction_id,
            "ref": source["ref"],
            "occurred_at": source["occurred_at"],
            "created_at": source["created_at"],
            "source_inventory_id": from,
            "destination_inventory_id": to,
            "source_effect_id": source_id,
            "destination_effect_id": destination_id,
        }));
    }
    let mut previous = None;
    for edge in rows(result, "edges")? {
        let source = field(edge, "source_effect_id")?;
        let destination = field(edge, "destination_effect_id")?;
        let expected = expected_edges.remove(&(source, destination)).context("unexpected trace edge")?;
        assert_eq!(edge, &expected);
        let position = (effect_positions[source], effect_positions[destination]);
        assert!(previous.is_none_or(|prior| prior < position), "trace edges follow business order");
        previous = Some(position);
    }
    assert!(expected_edges.is_empty(), "trace includes every expected edge");
    Ok(())
}

async fn exercise_trace(
    routes: &Routes,
    database: &mut Observed,
    [source, target, descendant]: [&str; 3],
    unrelated: &str,
    lineage: &[(&Value, &str, &str)],
    labels: &StockLabels,
) -> anyhow::Result<()> {
    let direct = lineage.iter().find(|(_, from, to)| *from == source && *to == target)
        .context("the traced split connects the requested identities")?;
    let merge_step = lineage.iter().find(|(_, from, _)| *from == target)
        .context("the second split child contributes to the merge")?;
    let split_step = lineage.iter().find(|(_, from, to)| *from == merge_step.2 && *to == descendant)
        .context("the merge destination is split again")?;
    let return_step = lineage.iter().find(|(_, from, to)| *from == descendant && *to == merge_step.2)
        .context("the final split child merges back into its source")?;
    let downstream = [*merge_step, *split_step, *return_step];
    let upstream = std::slice::from_ref(direct);
    for (input, links) in [
        (json!({"direction": "forward", "inventory_id": target}), downstream.as_slice()),
        (json!({"direction": "backward", "inventory_id": target}), upstream),
        (json!({"direction": "between", "inventory_id": source, "target_inventory_id": target}), upstream),
    ] {
        let result = read_value(routes, TRACE, &input).await?;
        assert_eq!(result["truncated"], false);
        assert_trace_rows(database, &result, links, labels).await?;
    }

    let connected = read_value(routes, TRACE, &json!({
        "direction": "between", "inventory_id": target, "target_inventory_id": descendant,
    })).await?;
    assert_eq!(connected["truncated"], false);
    assert_trace_rows(database, &connected, &downstream, labels).await?;

    let shallow = read_value(routes, TRACE, &json!({
        "direction": "between", "inventory_id": source, "target_inventory_id": target, "depth": 0,
    })).await?;
    let disconnected = read_value(routes, TRACE, &json!({
        "direction": "between", "inventory_id": source, "target_inventory_id": unrelated,
    })).await?;
    for (result, truncated) in [(shallow, true), (disconnected, false)] {
        assert_eq!(result["truncated"], truncated);
        for name in ["identities", "effects", "edges"] {
            assert!(rows(&result, name)?.is_empty());
        }
    }
    let (status, answer) = read(routes, TRACE, &json!({
        "direction": "forward", "inventory_id": source, "depth": i32::MAX,
    })).await?;
    assert_eq!(status, 200);
    refusal(&answer[0], "invalid_input", "depth");
    Ok(())
}
