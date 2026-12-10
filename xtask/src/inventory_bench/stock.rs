//! Inventory routes and the state that each worker owns.

use std::collections::{BTreeMap, HashSet};

use anyhow::ensure;
use chrono::Utc;
use hyper::Method;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::time::Instant;
use wamn_cli::AppClient;
use wamn_routes::{read_query::encode_read_query, route_path};

use super::config::decimal_parts;
use super::connection::Client;
use super::metrics::{InFlight, Measurement, OPERATIONS, Operation, Outcome, Reply};
use crate::example_data::example_request_id;

const CURRENT: &str = "/inventory/current";
const MOVE: &str = "/inventory/move";
const ADJUST: &str = "/inventory/adjust";
const STATUS: &str = "/inventory/status-change";

#[derive(Deserialize)]
struct Status {
    id: i32,
    code: String,
    active: bool,
    usable: bool,
    #[serde(rename = "move")]
    move_stock: bool,
    adjust: bool,
    status_change: bool,
}

#[derive(Deserialize)]
struct LocationStatus {
    id: i32,
    code: String,
}

#[derive(Deserialize)]
struct Location {
    id: String,
    facility_id: String,
    status_id: i32,
}

#[derive(Deserialize)]
struct Reason {
    id: i32,
    code: String,
    active: bool,
}

#[derive(Deserialize)]
struct State {
    row_version: i32,
    location_id: String,
    status_id: i32,
    quantity: String,
}

#[derive(Deserialize)]
struct Row {
    id: String,
    facility_id: String,
    cursor: String,
    #[serde(flatten)]
    state: State,
}

#[derive(Deserialize)]
struct CurrentPage {
    rows: Vec<Row>,
}

#[derive(Deserialize)]
struct QueryPage<T> {
    item: Vec<T>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Posted {
    inventory: Vec<PostedRow>,
}

#[derive(Deserialize)]
struct PostedRow {
    id: String,
    #[serde(flatten)]
    state: State,
}

struct FacilityMoves {
    location_ids: Vec<String>,
    next_by_location: Vec<(usize, usize)>,
}

impl FacilityMoves {
    fn new(location_ids: Vec<String>) -> Self {
        let count = location_ids.len();
        let mut next_by_location: Vec<_> = (0..count).map(|index| (index, (index + 1) % count)).collect();
        next_by_location.sort_unstable_by(|&(left, _), &(right, _)| location_ids[left].cmp(&location_ids[right]));
        Self { location_ids, next_by_location }
    }

    fn next(&self, current: &str) -> Option<&str> {
        let destination = self.next_by_location
            .binary_search_by(|&(source, _)| self.location_ids[source].as_str().cmp(current))
            .map_or(0, |index| self.next_by_location[index].1);
        self.location_ids.get(destination).map(String::as_str).filter(|id| *id != current)
    }
}

pub(super) struct Catalog {
    statuses: BTreeMap<i32, Status>,
    destination_statuses: Vec<i32>,
    locations: BTreeMap<String, FacilityMoves>,
    reason: Option<i32>,
}

pub(super) struct OwnedRow {
    row: Row,
    read_before_post: bool,
}

pub(super) struct Worker {
    pub index: usize,
    rows: Vec<OwnedRow>,
    row_index: usize,
    mix_index: usize,
    sequence: u64,
    #[cfg(test)]
    rows_examined: usize,
}

pub(super) struct Work<'a> {
    pub clients: &'a [Client],
    pub catalog: &'a Catalog,
    pub mix: &'a MixOrder,
    pub adjust_targets: &'a [String; 2],
    pub run_start: &'a str,
    pub url: &'a str,
}

pub(super) async fn load(client: &AppClient) -> anyhow::Result<(Catalog, Vec<OwnedRow>)> {
    let mut rows = Vec::new();
    let mut cursors = HashSet::new();
    let mut path = CURRENT.to_owned();
    loop {
        let CurrentPage { rows: page } = setup_read(client, &path).await?;
        let Some(last) = page.last() else { break };
        path = read_path(CURRENT, "after_cursor", &last.cursor);
        ensure!(cursors.insert(last.cursor.clone()), "inventory paging returned a repeated cursor");
        rows.extend(page.into_iter().map(|row| OwnedRow {
            row,
            read_before_post: false,
        }));
    }
    let unique = rows.iter().map(|row| row.row.id.as_str()).collect::<HashSet<_>>();
    ensure!(unique.len() == rows.len(), "inventory paging returned a duplicate row");
    ensure!(!rows.is_empty(), "the inventory app has no rows to benchmark");

    let statuses: BTreeMap<_, _> = query::<Status>(client, "inventory_status").await?
        .into_iter().map(|status| (status.id, status)).collect();
    ensure!(rows.iter().all(|row| statuses.contains_key(&row.row.state.status_id)),
        "an inventory row has an unlisted status");
    let destination_statuses = statuses.values()
        .filter(|status| status.active && status.usable && status.code != "closed")
        .map(|status| status.id).collect();
    let active = query::<LocationStatus>(client, "location_status").await?
        .into_iter().find(|status| status.code == "active").map(|status| status.id);
    let mut locations = BTreeMap::<_, Vec<_>>::new();
    for location in query::<Location>(client, "location").await? {
        if Some(location.status_id) == active {
            locations.entry(location.facility_id).or_default().push(location.id);
        }
    }
    let locations = locations.into_iter()
        .map(|(facility, location_ids)| (facility, FacilityMoves::new(location_ids)))
        .collect();
    let reason = query::<Reason>(client, "inv_trx_reason").await?.into_iter()
        .filter(|reason| reason.active)
        .min_by_key(|reason| (reason.code != "correction", reason.id))
        .map(|reason| reason.id);
    Ok((Catalog { statuses, destination_statuses, locations, reason }, rows))
}

async fn query<T: DeserializeOwned>(client: &AppClient, model: &str) -> anyhow::Result<Vec<T>> {
    let route = route_path("", model, "query");
    let mut path = route.clone();
    let mut cursors = HashSet::new();
    let mut rows = Vec::new();
    loop {
        let page: QueryPage<T> = setup_read(client, &path).await?;
        rows.extend(page.item);
        let Some(cursor) = page.next_cursor else { return Ok(rows) };
        path = read_path(&route, "cursor", &cursor);
        ensure!(cursors.insert(cursor), "{route} returned a repeated cursor");
    }
}

async fn setup_read<T: DeserializeOwned>(client: &AppClient, path: &str) -> anyhow::Result<T> {
    let route = path.split('?').next().unwrap_or(path);
    let value = client.call(Method::GET, path, None).await
        .map_err(|_| anyhow::anyhow!("read {route} failed"))?;
    serde_json::from_value(value).map_err(|_| anyhow::anyhow!("read {route} returned an invalid value"))
}

fn read_path(route: &str, field: &str, value: &str) -> String {
    let query = encode_read_query(&serde_json::Map::from_iter([(field.into(), json!(value))]));
    format!("{route}?{query}")
}

pub(super) fn assign<T>(rows: Vec<T>, workers: usize) -> Vec<Vec<T>> {
    let mut assigned: Vec<Vec<T>> = (0..workers).map(|_| Vec::new()).collect();
    for (index, row) in rows.into_iter().enumerate() {
        assigned[index % workers].push(row);
    }
    assigned
}

pub(super) fn workers(rows: Vec<OwnedRow>, count: usize) -> Vec<Option<Worker>> {
    assign(rows, count).into_iter().enumerate().map(|(index, rows)| {
        Some(Worker {
            index,
            rows,
            row_index: 0,
            mix_index: 0,
            sequence: 0,
            #[cfg(test)]
            rows_examined: 0,
        })
    }).collect()
}

pub(super) fn client_index(worker: usize, clients: usize) -> usize {
    worker % clients
}

pub(super) struct MixOrder {
    pub sequence: Vec<Operation>,
    enabled: [bool; OPERATIONS.len()],
}

impl MixOrder {
    fn enables(&self, operation: Operation) -> bool {
        self.enabled[operation as usize]
    }
}

pub(super) fn mix(weights: [u16; 4]) -> MixOrder {
    let enabled = weights.map(|weight| weight != 0);
    let weights = weights.map(i32::from);
    let total = weights.iter().sum::<i32>();
    let mut scores = [0; 4];
    let sequence = (0..total).map(|_| {
        for (score, weight) in scores.iter_mut().zip(weights) {
            *score += weight;
        }
        let best = (0..scores.len()).rev().max_by_key(|&index| scores[index])
            .expect("the mix has four operations");
        scores[best] -= total;
        OPERATIONS[best]
    }).collect();
    MixOrder { sequence, enabled }
}

enum Action<'a> {
    Move(&'a str),
    Adjust(&'a str),
    Status(i32),
    Read,
}

impl Action<'_> {
    fn operation(&self) -> Operation {
        match self {
            Self::Move(_) => Operation::Move,
            Self::Adjust(_) => Operation::Adjust,
            Self::Status(_) => Operation::Status,
            Self::Read => Operation::CurrentRead,
        }
    }

    fn posting(&self) -> (&'static str, &'static str, Value) {
        match self {
            Self::Move(id) => (MOVE, "dst_location_id", json!(id)),
            Self::Adjust(quantity) => (ADJUST, "target_quantity", json!(quantity)),
            Self::Status(id) => (STATUS, "dst_status_id", json!(id)),
            Self::Read => unreachable!("a current read has no posting"),
        }
    }
}

fn next_action<'a>(
    owned: &'a OwnedRow,
    work: &'a Work<'_>,
    mix_index: &mut usize,
) -> Option<Action<'a>> {
    // A row with an unknown state is read first in every mix, so a mix without reads keeps the row.
    if owned.read_before_post {
        return Some(Action::Read);
    }
    let row = &owned.row;
    let state = &row.state;
    let can_post = work.catalog.statuses.get(&state.status_id)
        .filter(|status| status.code != "closed" && decimal_parts(&state.quantity) != ("", ""));
    let mut actions = [None, None, None, work.mix.enables(Operation::CurrentRead).then_some(Action::Read)];
    if let Some(status) = can_post {
        if work.mix.enables(Operation::Move) && status.move_stock
            && let Some(locations) = work.catalog.locations.get(&row.facility_id)
            && let Some(destination) = locations.next(&state.location_id)
        {
            actions[Operation::Move as usize] = Some(Action::Move(destination));
        }
        if work.mix.enables(Operation::Adjust) && status.adjust && work.catalog.reason.is_some() {
            let [first, second] = work.adjust_targets;
            let target = if decimal_parts(&state.quantity) == decimal_parts(first) {
                second
            } else {
                first
            };
            actions[Operation::Adjust as usize] = Some(Action::Adjust(target));
        }
        if work.mix.enables(Operation::Status) && status.status_change && work.catalog.reason.is_some() {
            let targets = &work.catalog.destination_statuses;
            let next = targets.partition_point(|id| *id <= state.status_id);
            if let Some(&target) = targets.get(next).or_else(|| targets.first())
                && target != state.status_id
            {
                actions[Operation::Status as usize] = Some(Action::Status(target));
            }
        }
    }

    if actions.iter().all(Option::is_none) {
        return None;
    }
    let sequence = &work.mix.sequence;
    for offset in 0..sequence.len() {
        let index = (*mix_index + offset) % sequence.len();
        if let Some(action) = actions[sequence[index] as usize].take() {
            *mix_index = (index + 1) % sequence.len();
            return Some(action);
        }
    }
    None
}

pub(super) async fn request(
    mut worker: Worker,
    work: &Work<'_>,
    in_flight: &InFlight,
) -> (Worker, Option<(Instant, Measurement)>) {
    let mut measurement = None;
    if in_flight.can_send(worker.index) {
        let row_count = worker.rows.len();
        for scanned in 0..row_count {
            if scanned > 0 && scanned % 32 == 0 {
                tokio::task::yield_now().await;
                if !in_flight.can_send(worker.index) {
                    break;
                }
            }
            let row_index = worker.row_index;
            let row = &mut worker.rows[row_index];
            worker.row_index = (worker.row_index + 1) % row_count;
            let mut mix_index = worker.mix_index;
            #[cfg(test)]
            {
                worker.rows_examined += 1;
            }
            let Some(action) = next_action(row, work, &mut mix_index) else { continue };
            let operation = action.operation();
            let client = &work.clients[client_index(worker.index, work.clients.len())];
            let (route, path, input) = if matches!(action, Action::Read) {
                (CURRENT, read_path(CURRENT, "id", &row.row.id), None)
            } else {
                let (route, field, target) = action.posting();
                let request_id = example_request_id("inventory-bench", work.url, route, &[
                    work.run_start, &worker.index.to_string(), &(worker.sequence + 1).to_string(),
                ]);
                let occurred_at = Utc::now().to_rfc3339();
                let reason = if operation == Operation::Move { None } else { work.catalog.reason };
                let input = json!({
                    "request_id": request_id,
                    "value": {
                        "idempotency_key": request_id, "reason_id": reason, "occurred_at": occurred_at,
                        "line": [{
                            "inventory_id": row.row.id, "expected_row_version": row.row.state.row_version,
                            (field): target,
                        }],
                    },
                });
                (route, route.to_owned(), Some(input))
            };
            if !in_flight.can_send(worker.index) {
                worker.row_index = row_index;
                break;
            }
            worker.mix_index = mix_index;
            worker.sequence += u64::from(input.is_some());
            let method = if input.is_none() { Method::GET } else { Method::POST };
            in_flight.start_call();
            let start = Instant::now();
            let answer = {
                let _in_use = client.connection.start();
                client.app.call(method, &path, input).await
            };
            let finished = Instant::now();
            let latency = finished - start;
            in_flight.finish_call();

            let (outcome, reply) = match answer {
                Ok(value) => (apply_value(row, operation, value), Reply::Full),
                Err(error) => classify_error(route, &error.to_string()),
            };
            if matches!(outcome, Outcome::Unknown)
                || matches!(&outcome, Outcome::Refused(code) if code == "stale_revision")
            {
                row.read_before_post = true;
            }
            measurement = Some((finished, Measurement { operation, latency, outcome, reply }));
            break;
        }
    }
    (worker, measurement)
}

fn apply_value(row: &mut OwnedRow, operation: Operation, value: Value) -> Outcome {
    let state = if operation == Operation::CurrentRead {
        let answer = serde_json::from_value::<CurrentPage>(value).ok();
        answer.and_then(|page| {
            let [fresh]: [Row; 1] = page.rows.try_into().ok()?;
            if fresh.id != row.row.id {
                return None;
            }
            row.row.facility_id = fresh.facility_id;
            Some(fresh.state)
        })
    } else {
        serde_json::from_value::<Posted>(value).ok().and_then(|posted| {
            let [fresh]: [PostedRow; 1] = posted.inventory.try_into().ok()?;
            (fresh.id == row.row.id).then_some(fresh.state)
        })
    };
    let Some(state) = state else { return Outcome::Unknown };
    row.row.state = state;
    row.read_before_post = false;
    Outcome::Completed
}

pub(super) fn classify_error(route: &str, error: &str) -> (Outcome, Reply) {
    let message = error.strip_prefix(route).unwrap_or("");
    let code = message.strip_prefix(" refused the request (")
        .or_else(|| message.strip_prefix(" refused a duplicate value ("))
        .and_then(|code| code.strip_suffix(')'));
    if let Some(code) = code {
        let outcome = if code == "outcome-unknown" {
            Outcome::Unknown
        } else if !code.is_empty() && code.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        }) {
            Outcome::Refused(code.into())
        } else {
            Outcome::Transport { unauthorized: false }
        };
        return (outcome, Reply::Full);
    }
    let status = message.strip_prefix(" returned HTTP ")
        .and_then(|status| status.split_whitespace().next())
        .and_then(|code| code.parse::<u16>().ok());
    if let Some(status) = status {
        let outcome = if (500..=599).contains(&status) {
            Outcome::Unknown
        } else {
            Outcome::Transport { unauthorized: status == 401 }
        };
        return (outcome, Reply::StatusHeaders);
    }
    if matches!(message, " refused the request or returned no value" | " did not return one response element") {
        return (Outcome::Unknown, Reply::Full);
    }
    let reply = if message == " response exceeds 1 MiB"
        || error.strip_prefix("read ").and_then(|error| error.strip_prefix(route)) == Some(" response")
    {
        Reply::Incomplete
    } else {
        Reply::None
    };
    (Outcome::Transport { unauthorized: false }, reply)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn indexed_destinations_follow_query_order_and_skip_moves_to_the_same_location() {
        let locations = FacilityMoves::new(["z", "a", "m"].map(str::to_owned).into());
        assert_eq!(locations.next("z"), Some("a"));
        assert_eq!(locations.next("a"), Some("m"));
        assert_eq!(locations.next("m"), Some("z"));
        assert_eq!(locations.next("inactive"), Some("z"));

        let single = FacilityMoves::new(vec!["a".into()]);
        assert_eq!(single.next("a"), None);
        assert_eq!(single.next("inactive"), Some("a"));
    }

    #[test]
    fn a_row_that_needs_a_read_reads_first_in_every_mix() {
        let catalog = Catalog {
            statuses: BTreeMap::from([(1, Status {
                id: 1, code: "active".into(), active: true, usable: true,
                move_stock: false, adjust: true, status_change: false,
            })]),
            destination_statuses: Vec::new(),
            locations: BTreeMap::new(),
            reason: Some(1),
        };
        let adjust = mix([0, 1, 0, 0]);
        let adjust_and_read = mix([0, 1, 0, 1]);
        let mut work = Work {
            clients: &[],
            catalog: &catalog,
            mix: &adjust,
            adjust_targets: &["2".into(), "3".into()],
            run_start: "",
            url: "",
        };
        let mut owned = OwnedRow {
            row: Row {
                id: "sample".into(),
                facility_id: "a".into(),
                cursor: "sample".into(),
                state: State {
                    row_version: 1, location_id: "a".into(), status_id: 1, quantity: "1".into(),
                },
            },
            read_before_post: true,
        };
        for order in [&adjust, &adjust_and_read] {
            work.mix = order;
            owned.read_before_post = true;
            let last = order.sequence.len() - 1;
            let mut mix_index = last;
            assert!(matches!(next_action(&owned, &work, &mut mix_index), Some(Action::Read)));
            assert!(matches!(apply_value(&mut owned, Operation::CurrentRead, Value::Null), Outcome::Unknown));
            assert!(matches!(next_action(&owned, &work, &mut mix_index), Some(Action::Read)));
            assert_eq!(mix_index, last, "a read of an unknown row keeps the place in the mix");

            let value = json!({"rows": [{
                "id": "sample", "facility_id": "a", "cursor": "sample", "row_version": 2,
                "location_id": "a", "status_id": 1, "quantity": "1",
            }]});
            assert!(matches!(apply_value(&mut owned, Operation::CurrentRead, value), Outcome::Completed));
            assert!(matches!(next_action(&owned, &work, &mut 0), Some(Action::Adjust(_))));
            assert_eq!(owned.row.state.row_version, 2);
        }
    }

    #[test]
    fn starting_quantities_do_not_change_the_operation_sequence() {
        let catalog = Catalog {
            statuses: BTreeMap::from([(
                1,
                Status {
                    id: 1,
                    code: "active".into(),
                    active: true,
                    usable: true,
                    move_stock: false,
                    adjust: true,
                    status_change: false,
                },
            )]),
            destination_statuses: Vec::new(),
            locations: BTreeMap::new(),
            reason: Some(1),
        };
        let order = mix([0, 1, 0, 1]);
        let targets = ["2", "3"].map(str::to_owned);
        let work = Work {
            clients: &[],
            catalog: &catalog,
            mix: &order,
            adjust_targets: &targets,
            run_start: "",
            url: "",
        };
        let run = |quantities: [&str; 3]| {
            let mut rows = quantities.map(|quantity| OwnedRow {
                row: Row {
                    id: String::new(),
                    facility_id: String::new(),
                    cursor: String::new(),
                    state: State {
                        row_version: 1,
                        location_id: String::new(),
                        status_id: 1,
                        quantity: quantity.into(),
                    },
                },
                read_before_post: false,
            });
            let mut mix_index = 0;
            let row_count = rows.len();
            (0..2 * row_count * order.sequence.len())
                .map(|index| {
                    let row = &mut rows[index % row_count];
                    let action = next_action(row, &work, &mut mix_index)
                        .expect("each row can adjust or read");
                    let operation = action.operation();
                    if let Action::Adjust(target) = action {
                        assert!(targets.iter().any(|configured| configured.as_str() == target));
                        let changes_quantity =
                            decimal_parts(target) != decimal_parts(&row.row.state.quantity);
                        assert!(changes_quantity, "an adjustment must change the quantity");
                        row.row.state.quantity = target.into();
                    }
                    operation
                })
                .collect::<Vec<_>>()
        };
        let first_run = run(["4"; 3]);
        assert!(first_run.contains(&Operation::Adjust));
        assert_eq!(run(["2.0", "3.00", "4"]), first_run);
    }

    #[tokio::test]
    async fn worker_without_an_eligible_row_stops_after_one_pass() {
        let catalog = Catalog {
            statuses: BTreeMap::from([(1, Status {
                id: 1, code: "closed".into(), active: false, usable: false,
                move_stock: false, adjust: false, status_change: false,
            })]),
            destination_statuses: Vec::new(),
            locations: BTreeMap::new(),
            reason: None,
        };
        let order = mix([0, 1_000, 0, 0]);
        let work = Work {
            clients: &[],
            catalog: &catalog,
            mix: &order,
            adjust_targets: &["2".into(), "3".into()],
            run_start: "",
            url: "",
        };
        let rows = (0..64).map(|index| OwnedRow {
            row: Row {
                id: index.to_string(),
                facility_id: "a".into(),
                cursor: index.to_string(),
                state: State {
                    row_version: 1, location_id: "a".into(), status_id: 1, quantity: "1".into(),
                },
            },
            read_before_post: false,
        }).collect();
        let mut worker = workers(rows, 1).pop().flatten().unwrap();
        worker.row_index = 17;
        worker.mix_index = 513;
        let row_count = worker.rows.len();
        let in_flight = InFlight::default();
        in_flight.set_window(1, Instant::now() + Duration::from_secs(5));

        let request = request(worker, &work, &in_flight);
        tokio::pin!(request);
        assert!(futures_util::poll!(&mut request).is_pending());
        let (worker, measurement) = request.await;
        assert!(measurement.is_none());
        assert_eq!(worker.rows_examined, row_count);
        assert_eq!((worker.row_index, worker.mix_index, worker.sequence), (17, 513, 0));
    }
}
