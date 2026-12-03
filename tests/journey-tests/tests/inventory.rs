//! Inventory operations through the deployed application.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, ensure};
use common::request::{self, read};
use common::{App, Observed, Routes};
use serde_json::{Value, json};
use sqlx::Row as _;
use wamn_number_pattern::{Counter, Part, Pattern, parse, render_counter};
use wamn_package::sealed_operation_reference;
use wamn_routes::{HostOperation, HostRouteSet};

const PACKAGE: &str = "wamn_inventory";
const APP: &str = "wamn-inventory";
const OPEN: &str = "/inventory/open";
const CURRENT: &str = "/inventory/current";
const PAST: &str = "2020-01-02T03:04:05Z";
const FUTURE: &str = "2999-01-02T03:04:05Z";

common::journey! {
    async fn inventory_open_posts_atomically_and_reads_text_ids() -> anyhow::Result<()> {
        let source = request::fixture(PACKAGE);
        let mut app = App::prepare(&source, APP).await?;
        let manifest: Value = serde_json::from_slice(&common::compiled_manifest(&source)?)?;
        let (_, set_counter) = HostRouteSet::App.attachments()
            .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberCounterSet)
            .context("number_counter.set attachment")?;
        request::wamn(&app.env.org, &[
            "grant-permission", "--app-url", &app.env.app_api_url(APP)?,
            "--role", common::CALLER_ROLE, "--operation", &set_counter.reference,
        ]).await?;
        let routes = &app.routes;
        let master = create_stock_inputs(routes).await?;
        let original = open_request("opening", PAST, &master.reason, &master.lines);
        let first = routes.post(OPEN, original.clone()).await?;
        assert_eq!(routes.post(OPEN, original.clone()).await?, first);
        let mut changed = original;
        changed["value"]["memo"] = json!("Different request");
        refusal(&routes.post(OPEN, changed).await?, "idempotency_conflict", "value.idempotency_key");
        let first = success(first)?;
        assert_opened(&first, &master.lines, &master.unit)?;

        let mut invalid = open_request("invalid-line", PAST, &master.reason, &master.lines);
        invalid["value"]["line"][1]["quantity"] = json!("0");
        refusal(&routes.post(OPEN, invalid).await?, "invalid_input", "value.line[].quantity");

        for missing_field in ["reason_id", "occurred_at"] {
            let mut input = open_request(missing_field, PAST, &master.reason, &master.lines);
            input["value"].as_object_mut().context("open value")?.remove(missing_field);
            refusal(&routes.post(OPEN, input).await?, "invalid_input", "input");
        }
        let unknown_reason = open_request("unknown-reason", PAST, &master.unknown_reason, &master.lines);
        refusal(&routes.post(OPEN, unknown_reason).await?, "invalid_input", "value.reason_id");

        let mut closed = open_request("closed", PAST, &master.reason, &master.lines);
        closed["value"]["line"][0]["status_id"] = master.closed_status;
        refusal(&routes.post(OPEN, closed).await?, "invalid_input", "value.line[].status_id");

        let future_lines = &master.lines[..1];
        let future = success(routes.post(OPEN, open_request("future", FUTURE, &master.reason, future_lines)).await?)?;
        assert_opened(&future, future_lines, &master.unit)?;
        let future_id = field(&future["inventory"][0], "id")?;
        let current = read_value(routes, CURRENT, &json!({"id": future_id})).await?;
        let [stock] = rows(&current, "rows")? else {
            anyhow::bail!("inventory.current did not answer one row for {future_id}: {current}");
        };
        assert_eq!(stock["id"], future_id);
        assert_eq!(stock["quantity"], future_lines[0]["quantity"]);

        let sequence = "inventory";
        let pattern = parse(field(&manifest["sequences"][sequence], "pattern")?)?;
        let (counter, issued_value) = counter_value(&pattern, future_id)?;
        let path = set_counter.path().context("number_counter.set path")?;
        let set = success(routes.post(path, json!({
            "request_id": "reuse-inventory-counter",
            "value": {
                "app": APP, "sequence": sequence, "counter": counter.name(),
                "key": "", "value": issued_value,
            },
        })).await?)?;
        assert_eq!(set["value"], issued_value);
        let collision = open_request("inventory-number-collision", FUTURE, &master.reason, future_lines);
        let answer = routes.post(OPEN, collision).await?;
        assert_eq!(answer["error"]["code"], "unique_violation", "{answer}");

        let postings = [(&first, PAST), (&future, FUTURE)];
        let actor = app.caller().to_string();
        let mut database = app.env.observe().await?;
        let inventory = &manifest["models"]["inventory"];
        let constraint: String = sqlx::query_scalar(
            "SELECT conname::text FROM pg_catalog.pg_constraint
             WHERE contype = 'p' AND conrelid = to_regclass(format('%I.%I', $1::text, $2::text))",
        )
        .bind(field(inventory, "schema")?)
        .bind(field(inventory, "table")?)
        .fetch_one(&mut database.connection)
        .await?;
        assert_eq!(answer["error"]["detail"]["constraint"], constraint);
        assert_headers(&mut database, &actor, &master.reason, &postings).await?;
        let ids = assert_ledger(&mut database, &actor, &postings).await?;
        assert_sequence_numbers(&mut database, &manifest, &postings, &ids).await?;

        let sort_field = manifest["compiled_operations"]["inventory.query"]["input"]["pagination"]["default_sort"]["field"]
            .as_str().context("inventory query default sort field")?;
        let forward = walk_inventory(routes, sort_field, "ascending", &ids).await?;
        let backward = walk_inventory(routes, sort_field, "descending", &ids).await?;
        assert!(backward.iter().eq(forward.iter().rev()), "descending query must reverse ascending order");

        let missing_id = "missing/INV-7";
        let (status, answer) = read(routes, "/inventory/get", &json!({"id": missing_id})).await?;
        assert_eq!(status, 200);
        refusal(&answer[0], "not_found", "id");
        assert_eq!(answer[0]["error"]["detail"]["id"], missing_id);
        let (status, answer) = read(routes, CURRENT, &json!({"after_cursor": missing_id})).await?;
        assert_eq!(status, 200);
        refusal(&answer[0], "invalid_input", "cursor");

        let operation = common::fixture_operation_tokens(&source)?("inventory.current")?;
        let reference = sealed_operation_reference(operation.as_str());
        let env = &app.env;
        request::wamn(&env.org, &[
            "revoke-permission", "--app-url", &env.app_api_url(APP)?,
            "--role", common::CALLER_ROLE, "--operation", reference,
        ]).await?;
        let (_, bearer) = request::caller(&env.org, &env.triple, &env.file, "stock-reader", "Stock reader").await?;
        app.routes.bearer = bearer;
        let stock = read_value(&app.routes, "/inventory/get", &json!({"id": future_id})).await?;
        assert_eq!(stock["id"], future_id);
        let (status, answer) = read(&app.routes, CURRENT, &json!({"id": future_id})).await?;
        assert_eq!(status, 403);
        assert_eq!(answer["error"]["code"], "permission-denied");
        assert_eq!(answer["error"]["operation"], operation.as_str());
        Ok(())
    }
}

struct StockInputs {
    lines: Vec<Value>,
    unit: Value,
    reason: Value,
    unknown_reason: Value,
    closed_status: Value,
}

async fn create_stock_inputs(routes: &Routes) -> anyhow::Result<StockInputs> {
    let status = lookup_id(routes, "facility_status", "active").await?;
    let site = create(routes, "facility", json!({"number": "WH01", "name": "Main Warehouse", "status_id": status})).await?;
    let status = lookup_id(routes, "location_status", "active").await?;
    let storage = lookup_id(routes, "location_type", "storage").await?;
    let place = create(routes, "location", json!({
        "facility_id": site["id"], "status_id": status, "type_id": storage, "number": "A01",
    })).await?;

    let unit = lookup(routes, "unit_of_measure", "EA").await?;
    let item_status = lookup_id(routes, "item_status", "active").await?;
    let revision_status = lookup_id(routes, "item_revision_status", "active").await?;
    let stock_type = lookup_id(routes, "inventory_type", "stock").await?;
    let stock_status = lookup_id(routes, "inventory_status", "active").await?;
    let page = read_value(routes, "/item_type/query", &json!({})).await?;
    let mut lines = Vec::new();
    for item_type in rows(&page, "item")?.iter().filter(|row| row["inventory"] == true) {
        let item = create(routes, "item", json!({
            "number": item_type["code"],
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
        }
        lines.push(json!({
            "item_id": item["id"],
            "item_revision_id": revision_id,
            "location_id": place["id"],
            "type_id": stock_type,
            "status_id": stock_status,
            "quantity": format!("{}.125", lines.len() + 1),
        }));
    }
    ensure!(lines.len() >= 2, "multiline open needs the tracked item types");
    let reasons = read_value(routes, "/inv_trx_reason/query", &json!({})).await?;
    let reasons = rows(&reasons, "item")?;
    let unknown_reason = reasons.iter().filter_map(|row| row["id"].as_i64()).max()
        .context("seeded reasons")? + 1;
    Ok(StockInputs {
        lines,
        unit: unit["id"].clone(),
        reason: row_by_code(reasons, "opening_balance")?["id"].clone(),
        unknown_reason: json!(unknown_reason),
        closed_status: lookup_id(routes, "inventory_status", "closed").await?,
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
    reason: &Value,
    postings: &[(&Value, &str)],
) -> anyhow::Result<()> {
    let stored = sqlx::query(
        "SELECT id::text, number, reason_id, created_by = $1::text::uuid AND updated_by = created_by
             AND updated_at = created_at AS stamped,
             occurred_at = $2::text::timestamptz AND created_at < occurred_at AS future,
             occurred_at = $3::text::timestamptz AS past
         FROM inv.inv_trx",
    ).bind(actor).bind(FUTURE).bind(PAST).fetch_all(&mut database.connection).await?;
    assert_eq!(stored.len(), postings.len(), "only successful original requests record headers");
    for (posting, date) in postings {
        let id = field(posting, "transaction_id")?;
        let row = stored.iter().find(|row| row.get::<&str, _>("id") == id)
            .with_context(|| format!("no stored header for {id}"))?;
        assert_eq!(row.get::<&str, _>("number"), field(posting, "transaction_number")?);
        assert_eq!(json!(row.get::<i32, _>("reason_id")), *reason);
        assert!(row.get::<bool, _>("stamped"), "header must be stamped for {id}");
        assert!(row.get::<bool, _>(if *date == FUTURE { "future" } else { "past" }), "wrong business time for {id}");
    }
    Ok(())
}

async fn assert_ledger<'a>(
    database: &mut Observed,
    actor: &str,
    postings: &[(&'a Value, &str)],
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
    assert_eq!(current.len(), ids.len(), "refused posts cannot add stock");
    assert_eq!(ledger.len(), ids.len(), "refused posts cannot add effects");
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
         WHERE sequence.app = $1 AND counter.key_value = ''",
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
    assert_eq!(render_counter(counter, value), digits);
    Ok((counter, value))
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
