//! Post-install example data for the inventory app.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, bail, ensure};
use clap::Args as ClapArgs;
use hyper::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use wamn_routes::{read_query::encode_read_query, route_path};

use crate::example_data::{App, app_url, example_request_id};

const REQUEST_NAMESPACE: &str = "wamn-inventory-example-data";
const FACILITY_NUMBER: &str = "WH01";
const SECOND_FACILITY_NUMBER: &str = "WH02";
const FIRST_ITEM_NUMBER: &str = "ITEM001";
const SECOND_ITEM_NUMBER: &str = "ITEM002";
const REVISION_A: &str = "A";
const ACTIVE: &str = "active";
const DEFECTIVE: &str = "defective";
const OPENING_BALANCE: &str = "opening_balance";
const OPEN: &str = "/inventory/open";
const ITEM_COUNT: usize = 50;
const LOCATIONS_PER_FACILITY: usize = 20;
const LOCATION_COUNT: usize = 2 * LOCATIONS_PER_FACILITY;
const MAX_ROWS: usize = ITEM_COUNT * LOCATION_COUNT;
const POSTING_LINE_MAXIMUM: usize = 100;
const OPENING_PAIRS: [(usize, usize); 2] = [(1, 0), (2, 10)];

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// Application API base URL, including /<project>/<app>/api.
    #[arg(long)]
    app_url: String,
    /// Target number of inventory rows, including the two default rows.
    #[arg(long)]
    rows: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
struct Posting {
    record: Vec<String>,
    occurred_at: String,
    lines: Vec<Line>,
}

#[derive(Debug, PartialEq, Eq)]
struct Line {
    place: Place,
    revision: Option<&'static str>,
    status: &'static str,
    quantity: String,
}

#[derive(Debug, PartialEq, Eq, Hash, Deserialize)]
struct Place {
    item_number: String,
    facility_number: String,
    location_number: String,
}

fn location_number(index: usize) -> String {
    let section = if index % LOCATIONS_PER_FACILITY < 10 { 'A' } else { 'B' };
    format!("{section}{:02}", index % 10 + 1)
}

fn item_number(number: usize) -> String {
    format!("ITEM{number:03}")
}

fn item_revision(number: usize) -> Option<&'static str> {
    (number % 10 == 1).then_some(REVISION_A)
}

fn place((number, location_index): (usize, usize)) -> Place {
    Place {
        item_number: item_number(number),
        facility_number: if location_index < LOCATIONS_PER_FACILITY {
            FACILITY_NUMBER.into()
        } else {
            SECOND_FACILITY_NUMBER.into()
        },
        location_number: location_number(location_index),
    }
}

fn generated_pairs() -> impl Iterator<Item = (usize, usize)> {
    (0..MAX_ROWS).filter_map(|index| {
        let item_index = index % ITEM_COUNT;
        let location_index = (11 * (index / ITEM_COUNT) + item_index) % LOCATION_COUNT;
        let pair = (item_index + 1, location_index);
        (!OPENING_PAIRS.contains(&pair)).then_some(pair)
    })
}

fn plan(rows: usize, held: &HashSet<Place>) -> Vec<Posting> {
    // Even at MAX_ROWS, the last posting falls in December.
    let occurred_at = |days: usize| format!("2026-12-{:02}T00:00:00Z", 3 + days);
    let line = |pair: (usize, usize), status, quantity: usize| Line {
        place: place(pair),
        revision: item_revision(pair.0),
        status,
        quantity: quantity.to_string(),
    };
    let mut postings = vec![Posting {
        record: vec![FACILITY_NUMBER.into(), OPENING_BALANCE.into()],
        occurred_at: occurred_at(0),
        lines: vec![
            line(OPENING_PAIRS[0], ACTIVE, 10),
            line(OPENING_PAIRS[1], ACTIVE, 5),
        ],
    }];
    let mut missing = generated_pairs()
        .take(rows - OPENING_PAIRS.len())
        .enumerate()
        .filter_map(|(index, pair)| {
            let status = if index % 10 == 9 { DEFECTIVE } else { ACTIVE };
            let line = line(pair, status, (index * 37) % 500 + 1);
            (!held.contains(&line.place)).then_some((index, line))
        });
    while let Some((first_index, first_line)) = missing.next() {
        let mut record = vec![
            FACILITY_NUMBER.into(),
            OPENING_BALANCE.into(),
            "rows".into(),
            first_index.to_string(),
        ];
        let mut lines = vec![first_line];
        for (index, line) in missing.by_ref().take(POSTING_LINE_MAXIMUM - 1) {
            record.push(index.to_string());
            lines.push(line);
        }
        postings.push(Posting {
            record,
            occurred_at: occurred_at(1 + first_index / POSTING_LINE_MAXIMUM),
            lines,
        });
    }
    postings
}

struct StockIds {
    items: HashMap<String, Value>,
    revisions: HashMap<&'static str, HashMap<String, Value>>,
    locations: HashMap<&'static str, HashMap<String, Value>>,
    statuses: HashMap<&'static str, Value>,
    inventory_type: Value,
    reason: Value,
}

pub(crate) async fn run(args: &Args) -> anyhow::Result<()> {
    let rows = args.rows.unwrap_or(2);
    ensure!((2..=MAX_ROWS).contains(&rows), "--rows must be between 2 and {MAX_ROWS}");
    let url = app_url(&args.app_url)?;
    let app = App::new(&url)?;

    let facility_status = app.lookup_id("facility_status", ACTIVE).await?;
    let location_status = app.lookup_id("location_status", ACTIVE).await?;
    let location_type = app.lookup_id("location_type", "storage").await?;
    let item_status = app.lookup_id("item_status", ACTIVE).await?;
    let inventory_item = app.lookup_id("item_type", "inventory").await?;
    let assembly_item = app.lookup_id("item_type", "assembly").await?;
    let revision_status = app.lookup_id("item_revision_status", ACTIVE).await?;
    let unit = app.lookup("unit_of_measure", "EA").await?;
    let inventory_type = app.lookup_id("inventory_type", "stock").await?;
    let inventory_status = app.lookup_id("inventory_status", ACTIVE).await?;
    let reason = app.lookup_id("inv_trx_reason", OPENING_BALANCE).await?;

    let create_location = async |facility_number: &str, facility_id: &Value, number: &str| {
        app.create("location", &[facility_number, number], json!({
            "facility_id": facility_id, "number": number,
            "status_id": location_status, "type_id": location_type,
        }))
        .await
    };
    let create_item = async |number: &str, name: &str, item_type: &Value| {
        app.create("item", &[number], json!({
            "number": number, "name": name, "type_id": item_type, "status_id": item_status,
            "stock_uom_id": unit["id"], "uom_type_id": unit["uom_type_id"],
        }))
        .await
    };
    let create_revision = async |number: &str, item_id: &Value, revision: &str| {
        app.create("item_revision", &[number, revision], json!({
            "item_id": item_id, "revision": revision, "status_id": revision_status,
        }))
        .await
    };

    let facility = app
        .create("facility", &[FACILITY_NUMBER], json!({
            "number": FACILITY_NUMBER, "name": "Main Warehouse", "status_id": facility_status,
        }))
        .await
        .context("load example facility WH01")?;
    let mut locations = HashMap::new();
    for number in ["A01", "A02", "B01"] {
        let id = create_location(FACILITY_NUMBER, &facility, number).await?;
        locations.insert(number.into(), id);
    }
    let first = create_item(FIRST_ITEM_NUMBER, "Inventory item", &inventory_item).await?;
    let second = create_item(SECOND_ITEM_NUMBER, "Assembly item", &assembly_item).await?;
    let revision = create_revision(FIRST_ITEM_NUMBER, &first, REVISION_A).await?;
    let mut stock = StockIds {
        items: HashMap::from([
            (FIRST_ITEM_NUMBER.into(), first),
            (SECOND_ITEM_NUMBER.into(), second),
        ]),
        revisions: HashMap::from([(
            REVISION_A,
            HashMap::from([(FIRST_ITEM_NUMBER.into(), revision)]),
        )]),
        locations: HashMap::from([(FACILITY_NUMBER, locations)]),
        statuses: HashMap::from([(ACTIVE, inventory_status)]),
        inventory_type,
        reason,
    };

    let first_posting = &plan(2, &HashSet::new())[0];
    let bulk = args.rows.is_some();
    let opened = post(&app, first_posting, &stock, bulk).await;
    if !bulk {
        return opened.map(|_| ());
    }
    let opened = opened.with_context(|| format!("post {:?}", first_posting.record))?;

    let second_facility = app
        .create("facility", &[SECOND_FACILITY_NUMBER], json!({
            "number": SECOND_FACILITY_NUMBER, "name": "Second Warehouse", "status_id": facility_status,
        }))
        .await
        .context("load example facility WH02")?;
    for (facility_number, facility_id) in [
        (FACILITY_NUMBER, facility),
        (SECOND_FACILITY_NUMBER, second_facility),
    ] {
        let locations = stock.locations.entry(facility_number).or_default();
        for index in 0..LOCATIONS_PER_FACILITY {
            let number = location_number(index);
            if !locations.contains_key(&number) {
                let id = create_location(facility_number, &facility_id, &number).await?;
                locations.insert(number, id);
            }
        }
    }
    for number in 3..=ITEM_COUNT {
        let item = item_number(number);
        let (name, item_type) = if number % 2 == 1 {
            ("Inventory item", &inventory_item)
        } else {
            ("Assembly item", &assembly_item)
        };
        let id = create_item(&item, &format!("{name} {number:03}"), item_type).await?;
        if let Some(revision) = item_revision(number) {
            let revision_id = create_revision(&item, &id, revision).await?;
            stock
                .revisions
                .entry(revision)
                .or_default()
                .insert(item_number(number), revision_id);
        }
        stock.items.insert(item, id);
    }

    let (held, mut inventory_ids) = app.held_places().await?;
    inventory_ids.extend(opened);
    let postings = plan(rows, &held);
    let generated = &postings[1..];
    if !generated.is_empty() {
        stock
            .statuses
            .insert(DEFECTIVE, app.lookup_id("inventory_status", DEFECTIVE).await?);
    }
    for posting in generated {
        let opened = post(&app, posting, &stock, bulk)
            .await
            .with_context(|| format!("post {:?}", posting.record))?;
        inventory_ids.extend(opened);
    }
    let total = inventory_ids.len();
    println!("Opened {total} inventory rows");
    Ok(())
}

fn posting_request_id(url: &str, posting: &Posting) -> String {
    let record = posting.record.iter().map(String::as_str).collect::<Vec<_>>();
    example_request_id(REQUEST_NAMESPACE, url, OPEN, &record)
}

async fn post(
    app: &App<'_>,
    posting: &Posting,
    stock: &StockIds,
    bulk: bool,
) -> anyhow::Result<Vec<String>> {
    let lines = posting
        .lines
        .iter()
        .map(|line| {
            let place = &line.place;
            let revision = line.revision.map(|code| &stock.revisions[code][&place.item_number]);
            json!({
                "item_id": stock.items[&place.item_number], "item_revision_id": revision,
                "location_id": stock.locations[place.facility_number.as_str()][&place.location_number],
                "type_id": stock.inventory_type, "status_id": stock.statuses[line.status],
                "quantity": line.quantity,
            })
        })
        .collect::<Vec<_>>();
    let request_id = posting_request_id(app.url(), posting);
    let opening = json!({
        "request_id": request_id,
        "value": {
            "idempotency_key": request_id, "reason_id": stock.reason, "memo": null,
            "occurred_at": posting.occurred_at, "line": lines,
        },
    });
    let mut opened = app.call(Method::POST, OPEN, Some(opening)).await?;
    let inventory = opened.get_mut("inventory").map(Value::take);
    let transaction = opened["transaction_number"].as_str().context("opening transaction number")?;
    let Some(Value::Array(inventory)) = inventory else {
        bail!("opening stock result");
    };
    let count = inventory.len();
    if bulk {
        ensure!(
            count == posting.lines.len(),
            "expected {} lines, got {count}",
            posting.lines.len()
        );
    }
    let numbers = inventory
        .into_iter()
        .map(|mut row| match row.get_mut("id").map(Value::take) {
            Some(Value::String(id)) => Ok(id),
            _ => bail!("inventory number"),
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    if bulk {
        println!("Posted transaction {transaction} with {count} lines");
    } else {
        println!("Posted transaction {transaction} for inventory {}", numbers.join(", "));
    }
    Ok(numbers)
}

impl App<'_> {
    async fn held_places(&self) -> anyhow::Result<(HashSet<Place>, HashSet<String>)> {
        let route = "/inventory/current";
        let mut path = route.to_owned();
        let planned: HashSet<_> = OPENING_PAIRS
            .into_iter()
            .chain(generated_pairs())
            .map(place)
            .collect();
        let mut held = HashSet::new();
        let mut inventory_ids = HashSet::new();
        loop {
            let mut page = self.call(Method::GET, &path, None).await?;
            let rows = page["rows"]
                .as_array_mut()
                .context("read current inventory rows")?;
            let Some(last) = rows.last() else {
                return Ok((held, inventory_ids));
            };
            let cursor = last["cursor"]
                .as_str()
                .context("read current inventory cursor")?;
            let query = encode_read_query(&serde_json::Map::from_iter([(
                "after_cursor".into(),
                json!(cursor),
            )]));
            path = format!("{route}?{query}");
            for row in rows {
                let id = row.get_mut("id").map_or(Value::Null, Value::take);
                let place = serde_json::from_value(row.take()).context("read current inventory place")?;
                if planned.contains(&place) {
                    let id = serde_json::from_value(id).context("read current inventory ID")?;
                    inventory_ids.insert(id);
                }
                held.insert(place);
            }
        }
    }

    async fn lookup_id(&self, model: &str, code: &str) -> anyhow::Result<Value> {
        let mut row = self.lookup(model, code).await?;
        let id = row["id"].take();
        ensure!(!id.is_null(), "{model} {code} has no ID");
        Ok(id)
    }

    async fn lookup(&self, model: &str, code: &str) -> anyhow::Result<Value> {
        let route = route_path("", model, "query");
        let mut path = route.clone();
        loop {
            let mut page = self.call(Method::GET, &path, None).await?;
            let rows = page["item"]
                .as_array_mut()
                .with_context(|| format!("read {model} rows"))?;
            if let Some(row) = rows.iter_mut().find(|row| row["code"] == code) {
                return Ok(row.take());
            }
            let Some(cursor) = page["next_cursor"].as_str() else {
                bail!("{model} has no entry for {code}");
            };
            let query = encode_read_query(&serde_json::Map::from_iter([("cursor".into(), json!(cursor))]));
            path = format!("{route}?{query}");
        }
    }

    async fn create(
        &self,
        model: &str,
        record: &[&str],
        mut fields: Value,
    ) -> anyhow::Result<Value> {
        let route = route_path("", model, "create");
        let id = example_request_id(REQUEST_NAMESPACE, self.url(), &route, record);
        fields["request_id"] = json!(id);
        fields["idempotency_key"] = json!(id);
        fields["id"] = json!(id);
        let mut row = self.call(Method::POST, &route, Some(fields)).await?;
        ensure!(row["id"].is_string(), "{route} did not return an ID");
        Ok(row["id"].take())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{REQUEST_NAMESPACE, app_url, example_request_id, plan, posting_request_id};

    #[test]
    fn bulk_plan_has_distinct_requests_and_rows() {
        let url = "https://stock.example/project/stock/api";
        let empty = HashSet::new();
        for rows in [2, 101, 102, 500, 2000] {
            let postings = plan(rows, &empty);
            assert_eq!(postings, plan(rows, &empty));
            assert_eq!(
                postings.iter().map(|posting| posting.lines.len()).sum::<usize>(),
                rows
            );
            let mut requests = HashSet::new();
            for posting in &postings {
                assert!(posting.lines.len() <= 100);
                assert!(requests.insert(posting_request_id(url, posting)));
            }
        }
        let postings = plan(2000, &empty);
        let mut pairs = HashSet::new();
        for line in postings.iter().flat_map(|posting| &posting.lines) {
            let place = &line.place;
            assert!(pairs.insert((
                &place.item_number,
                &place.facility_number,
                &place.location_number,
            )));
        }

        let postings = plan(101, &empty);
        let requests: HashSet<_> = postings[1..]
            .iter()
            .map(|posting| posting_request_id(url, posting))
            .collect();
        let held = postings
            .into_iter()
            .flat_map(|posting| posting.lines)
            .map(|line| line.place)
            .collect();
        let postings = plan(102, &held);
        assert_eq!(postings.len(), 2);
        assert_eq!(postings[1].lines.len(), 1);
        assert!(!held.contains(&postings[1].lines[0].place));
        assert!(postings
            .iter()
            .all(|posting| !requests.contains(&posting_request_id(url, posting))));

        let mut lines = plan(6, &empty).remove(1).lines;
        let held_third = HashSet::from([lines.remove(2).place]);
        let held_second = HashSet::from([lines.remove(1).place]);
        assert_ne!(
            posting_request_id(url, &plan(6, &held_third)[1]),
            posting_request_id(url, &plan(6, &held_second)[1]),
        );
    }

    #[test]
    fn example_request_ids_are_stable_and_scoped_to_target_route_and_record() {
        let url = "https://stock.example/project/stock/api";
        let path = "/location/create";
        let record = ["WH01", "A01"];
        let key = |url: &str, path: &str, record: &[&str]| {
            example_request_id(REQUEST_NAMESPACE, url, path, record)
        };
        let first = key(url, path, &record);
        assert_eq!(first, key(url, path, &record));
        assert!(uuid::Uuid::parse_str(&first).is_ok());
        assert_ne!(
            first,
            key("https://other.example/project/stock/api", path, &record)
        );
        assert_ne!(first, key(url, "/other/create", &record));
        assert_ne!(first, key(url, path, &["WH01", "A02"]));
    }

    #[test]
    fn app_url_allows_http_only_for_local_hosts() {
        for (origin, allowed) in [
            ("https://stock.example", true),
            ("http://stock.example", false),
            ("http://dev.org.wamn.localhost", true),
            ("http://localhost", true),
            ("http://localhost.example", false),
            ("http://127.0.0.1:8080", true),
            ("http://192.0.2.1", false),
            ("http://[::1]", true),
            ("http://[2001:db8::1]", false),
        ] {
            assert_eq!(app_url(&format!("{origin}/project/stock/api")).is_ok(), allowed, "{origin}");
        }
    }
}
