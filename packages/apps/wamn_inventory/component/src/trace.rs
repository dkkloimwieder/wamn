use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{Value, json};
use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::data_access::scalar;
use wamn_guest::postgres_statements::{Connection, Json, StatementError};

use crate::exports::wamn_inventory::inventory::trace as contract;
use crate::transaction;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_inventory/wamn/inventory_trace.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_inventory/wit/inventory_trace_operation.rs"
    ));
}

const DEFAULT_DEPTH: i32 = 12;
const MAX_DEPTH: i32 = 32;
const MAX_IDENTITIES: usize = 128;
const MAX_EFFECTS: i32 = 512;
const MAX_EDGES: usize = 256;
const MAX_STEP_ROWS: i32 = 128;

struct Link {
    source_inventory_id: String,
    destination_inventory_id: String,
    source_effect_id: String,
    destination_effect_id: String,
}

fn statement_error(error: StatementError) -> Error {
    Error::from_statement(&error, &Constraints::NONE, "inventory.trace")
}

fn link_distances<'a>(start: &'a str, links: &'a [Link], backward: bool) -> BTreeMap<&'a str, i32> {
    let mut adjacent = BTreeMap::<&str, Vec<&str>>::new();
    for link in links {
        let source = link.source_inventory_id.as_str();
        let destination = link.destination_inventory_id.as_str();
        let (from, to) = if backward { (destination, source) } else { (source, destination) };
        adjacent.entry(from).or_default().push(to);
    }

    let mut distances = BTreeMap::from([(start, 0)]);
    let mut pending = VecDeque::from([(start, 0)]);
    while let Some((id, distance)) = pending.pop_front() {
        for &neighbor in adjacent.get(id).into_iter().flatten() {
            if let std::collections::btree_map::Entry::Vacant(entry) = distances.entry(neighbor) {
                entry.insert(distance + 1);
                pending.push_back((neighbor, distance + 1));
            }
        }
    }
    distances
}

fn keep_connected(
    source: &str,
    target: Option<&str>,
    backward: bool,
    depth_limit: i32,
    reached: &mut BTreeSet<String>,
    links: &mut Vec<Link>,
) -> bool {
    let from_source = link_distances(source, links, backward);
    let to_target = target.map(|id| link_distances(id, links, true));
    let remaining = |id: &str| match &to_target {
        Some(distances) => distances.get(id).copied(),
        None => Some(0),
    };
    reached.retain(|id| {
        from_source.get(id.as_str()).zip(remaining(id))
            .is_some_and(|(steps, rest)| steps + rest <= depth_limit)
    });
    let mut depth_limited = false;
    let retained_edges = links.iter().map(|link| {
        let (from, to) = if backward {
            (&link.destination_inventory_id, &link.source_inventory_id)
        } else {
            (&link.source_inventory_id, &link.destination_inventory_id)
        };
        let Some((steps, rest)) = from_source.get(from.as_str()).zip(remaining(to)) else {
            return false;
        };
        let fits = steps + 1 + rest <= depth_limit;
        depth_limited |= !fits;
        fits
    }).collect::<Vec<_>>();
    let mut retained_edges = retained_edges.into_iter();
    links.retain(|_| retained_edges.next() == Some(true));
    depth_limited
}

fn effect_identity_order(mut discovered: Vec<String>, reached: &BTreeSet<String>) -> Vec<String> {
    discovered.retain(|id| reached.contains(id));
    discovered
}

fn limit_effects<T>(effects: &mut Vec<(T, bool)>) -> bool {
    if effects.len() <= MAX_EFFECTS as usize {
        return false;
    }
    effects.retain(|(_, over_limit)| !over_limit);
    true
}

fn trace_depth(requested: Option<i32>) -> Result<i32, Error> {
    let depth = requested.unwrap_or(DEFAULT_DEPTH);
    if !(0..=MAX_DEPTH).contains(&depth) {
        return Err(Error::invalid("depth"));
    }
    Ok(depth)
}

fn known_step_edges(links: &[Link], id: &str) -> Json {
    let edges = links.iter().filter_map(|edge| {
        let (own, other) = if edge.source_inventory_id == id {
            (&edge.source_effect_id, &edge.destination_effect_id)
        } else if edge.destination_inventory_id == id {
            (&edge.destination_effect_id, &edge.source_effect_id)
        } else {
            return None;
        };
        Some(json!({"own_effect_id": own, "other_effect_id": other}))
    }).collect();
    Json(Value::Array(edges).to_string())
}

#[derive(Debug, PartialEq, Eq)]
enum StepProgress {
    Complete,
    More,
    EdgeLimit,
}

struct TraceWalk {
    pending: VecDeque<(String, i32)>,
    reached: BTreeSet<String>,
    discovered: Vec<String>,
    links: Vec<Link>,
    truncated: bool,
}

impl TraceWalk {
    fn new(source: &str) -> Self {
        Self {
            pending: VecDeque::from([(source.to_owned(), 0)]),
            reached: BTreeSet::from([source.to_owned()]),
            discovered: vec![source.to_owned()],
            links: Vec::new(),
            truncated: false,
        }
    }

    async fn read_step(
        &mut self,
        id: &str,
        depth: i32,
        depth_limit: i32,
        mut read_page: impl AsyncFnMut(Json) -> Result<Vec<statement::NeighborsRow>, Error>,
    ) -> Result<StepProgress, Error> {
        loop {
            let rows = read_page(known_step_edges(&self.links, id)).await?;
            match self.collect_page(id, depth, depth_limit, rows) {
                StepProgress::More => continue,
                progress => return Ok(progress),
            }
        }
    }

    fn collect_page(
        &mut self,
        id: &str,
        depth: i32,
        depth_limit: i32,
        rows: Vec<statement::NeighborsRow>,
    ) -> StepProgress {
        let step_limit = MAX_STEP_ROWS as usize;
        let has_more = rows.len() > step_limit;
        let previous_count = self.links.len();
        let mut limited = false;
        for row in rows.into_iter().take(step_limit) {
            let other = row.other_inventory_id;
            let new_identity = !self.reached.contains(&other);
            let (source_effect_id, destination_effect_id) = if row.own_is_source {
                (row.own_effect_id.0, row.other_effect_id.0)
            } else {
                (row.other_effect_id.0, row.own_effect_id.0)
            };
            if !new_identity && self.links.iter().any(|link| {
                link.source_effect_id == source_effect_id
                    && link.destination_effect_id == destination_effect_id
            }) {
                continue;
            }
            if depth == depth_limit || (new_identity && self.reached.len() == MAX_IDENTITIES) {
                limited = true;
                continue;
            }
            if self.links.len() == MAX_EDGES {
                self.truncated = true;
                return StepProgress::EdgeLimit;
            }
            if new_identity {
                self.reached.insert(other.clone());
                self.discovered.push(other.clone());
                self.pending.push_back((other.clone(), depth + 1));
            }
            let (source_inventory_id, destination_inventory_id) = if row.own_is_source {
                (id.to_owned(), other)
            } else {
                (other, id.to_owned())
            };
            self.links.push(Link {
                source_inventory_id,
                destination_inventory_id,
                source_effect_id,
                destination_effect_id,
            });
        }
        self.truncated |= limited;
        if has_more && !limited && self.links.len() > previous_count {
            StepProgress::More
        } else {
            StepProgress::Complete
        }
    }
}

async fn read(
    connection: &mut Connection,
    request: contract::TraceRequest,
) -> Result<contract::TraceResult, Error> {
    let backward = matches!(request.direction, contract::Direction::Backward);
    let between = matches!(request.direction, contract::Direction::Between);
    if between != request.target_inventory_id.is_some() {
        return Err(Error::invalid("target_inventory_id"));
    }
    let direction = match request.direction {
        contract::Direction::Forward => "forward",
        contract::Direction::Backward => "backward",
        contract::Direction::Between => "between",
    };
    let depth_limit = trace_depth(request.depth)?;

    let source = request.inventory_id.as_str();
    let mut walk = TraceWalk::new(source);
    while let Some((id, depth)) = walk.pending.pop_front() {
        let progress = walk.read_step(&id, depth, depth_limit, async |known| {
            statement::neighbors(connection, id.clone(), direction.to_owned(), MAX_STEP_ROWS, known)
                .await
                .map_err(statement_error)
        }).await?;
        if progress == StepProgress::EdgeLimit {
            break;
        }
    }
    let TraceWalk { mut reached, discovered, mut links, mut truncated, .. } = walk;

    let target = request.target_inventory_id.as_deref();
    if target.is_some() {
        truncated |= keep_connected(source, target, backward, depth_limit, &mut reached, &mut links);
    }
    let mut ids = effect_identity_order(discovered, &reached);
    let mut effects: Vec<_> = statement::effects(connection, scalar::json_list(&ids), MAX_EFFECTS)
        .await
        .map_err(statement_error)?
        .into_iter()
        .map(|row| {
            let over_limit = row.over_limit;
            (transaction::operation::row!(row, contract::LedgerEffect), over_limit)
        })
        .collect();
    if limit_effects(&mut effects) {
        truncated = true;
        let effect_ids: BTreeSet<_> = effects.iter().map(|(effect, _)| effect.id.as_str()).collect();
        links.retain(|link| {
            effect_ids.contains(link.source_effect_id.as_str())
                && effect_ids.contains(link.destination_effect_id.as_str())
        });
        reached = ids.into_iter().collect();
        keep_connected(source, target, backward, depth_limit, &mut reached, &mut links);
        effects.retain(|(effect, _)| reached.contains(&effect.inventory_id));
        ids = reached.into_iter().collect();
    }
    let effects: Vec<_> = effects
        .into_iter()
        .map(|(effect, _)| effect)
        .collect();
    let mut first_effect = BTreeMap::new();
    let effect_positions: BTreeMap<_, _> = effects
        .iter()
        .enumerate()
        .map(|(position, effect)| {
            first_effect.entry(effect.inventory_id.as_str()).or_insert(position);
            (effect.id.as_str(), position)
        })
        .collect();
    let mut edges: Vec<_> = links
        .into_iter()
        .filter_map(|link| {
            let source = *effect_positions.get(link.source_effect_id.as_str())?;
            let destination = *effect_positions.get(link.destination_effect_id.as_str())?;
            let effect = &effects[source];
            let edge = contract::TraceEdge {
                transaction_id: effect.transaction_id.clone(),
                ref_: effect.ref_.clone()?,
                source_inventory_id: link.source_inventory_id,
                destination_inventory_id: link.destination_inventory_id,
                source_effect_id: link.source_effect_id,
                destination_effect_id: link.destination_effect_id,
                occurred_at: effect.occurred_at.clone(),
                created_at: effect.created_at.clone(),
            };
            Some(((source, destination), edge))
        })
        .collect();
    edges.sort_unstable_by_key(|(position, _)| *position);

    let mut identities = statement::identities(connection, scalar::json_list(&ids))
        .await
        .map_err(statement_error)?;
    identities.sort_unstable_by(|left, right| {
        let position = |id: &str| first_effect.get(id).copied().unwrap_or(usize::MAX);
        (position(&left.id), &left.id).cmp(&(position(&right.id), &right.id))
    });
    Ok(contract::TraceResult {
        identities: identities
            .into_iter()
            .map(|stock| contract::TraceIdentity {
                id: stock.id,
                item_id: stock.item_id.0,
                item_number: stock.item_number,
                status_id: stock.status_id,
                status_code: stock.status_code,
                quantity: stock.quantity.0,
            })
            .collect(),
        effects,
        edges: edges.into_iter().map(|(_, edge)| edge).collect(),
        truncated,
    })
}

async fn handle(
    connection: &mut Connection,
    request: contract::TraceRequest,
) -> Result<contract::TraceResult, contract::TraceError> {
    read(connection, request)
        .await
        .map_err(|error| operation::map_error(error.literal(), |key| error.detail(key)))
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    Connection::new(),
    handle,
    operation
);

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::task::{Context, Poll, Waker};

    use serde_json::json;
    use wamn_guest::postgres_statements::Uuid;

    use super::{
        BTreeSet, Link, StepProgress, TraceWalk,
        effect_identity_order, keep_connected, known_step_edges, limit_effects,
        statement::NeighborsRow, trace_depth,
    };

    #[test]
    fn trace_depth_defaults_to_twelve_and_accepts_up_to_thirty_two() {
        assert_eq!(trace_depth(None).expect("default trace depth"), 12);
        assert_eq!(trace_depth(Some(32)).expect("maximum trace depth"), 32);
        let error = trace_depth(Some(33)).expect_err("depth above the maximum must be refused");
        assert_eq!(error.literal(), "invalid_input");
        assert_eq!(error.detail("field").as_deref(), Some("depth"));
    }

    #[test]
    fn effect_limit_marks_only_the_extra_effect_as_truncated() {
        let mut complete: Vec<_> = (0..512).map(|id| (id, false)).collect();
        let mut excess = complete.clone();
        excess.insert(0, (512, true));
        assert_eq!(excess.len(), 513);
        assert!(!limit_effects(&mut complete));
        assert_eq!(complete.len(), 512);
        assert!(limit_effects(&mut excess));
        assert_eq!(excess, complete);
    }

    #[test]
    fn known_edges_use_effect_ids_in_step_order() {
        let links = [("start", "middle"), ("middle", "target"), ("start", "target")]
            .map(|(from, to)| Link {
                source_inventory_id: from.into(),
                destination_inventory_id: to.into(),
                source_effect_id: format!("{from}-effect"),
                destination_effect_id: format!("{to}-effect"),
            });
        let edges: serde_json::Value = serde_json::from_str(&known_step_edges(&links, "middle").0)
            .expect("known edges are JSON");
        assert_eq!(edges, json!([
            {"own_effect_id": "middle-effect", "other_effect_id": "start-effect"},
            {"own_effect_id": "middle-effect", "other_effect_id": "target-effect"},
        ]));
    }

    #[test]
    fn forward_step_keeps_the_outgoing_edge_without_truncation() {
        let row = NeighborsRow {
            own_effect_id: Uuid("source-effect".into()),
            other_effect_id: Uuid("target-effect".into()),
            other_inventory_id: "target".into(),
            own_is_source: true,
        };
        let mut walk = TraceWalk::new("source");
        assert_eq!(walk.collect_page("source", 0, 1, vec![row]), StepProgress::Complete);
        assert_eq!(walk.collect_page("target", 1, 1, Vec::new()), StepProgress::Complete);
        assert!(!walk.truncated);
        let [link] = walk.links.as_slice() else { panic!("expected one outgoing edge") };
        assert_eq!(link.source_inventory_id, "source");
        assert_eq!(link.destination_inventory_id, "target");
        assert_eq!(link.source_effect_id, "source-effect");
        assert_eq!(link.destination_effect_id, "target-effect");
    }

    #[test]
    fn a_full_page_requests_more_and_a_short_page_completes_the_step() {
        let source = "stock";
        let limit = 128;
        let edge_count = 130;
        let mut walk = TraceWalk::new(source);
        let previously_read: Vec<_> = (0..limit).map(|index| {
            let neighbor = cycle_neighbor(index);
            json!({"own_effect_id": neighbor.own_effect_id.0, "other_effect_id": neighbor.other_effect_id.0})
        }).collect();
        let mut pages = VecDeque::from([
            (Vec::new(), (0..=limit).map(cycle_neighbor).collect()),
            (previously_read, (limit..edge_count).map(cycle_neighbor).collect()),
        ]);
        {
            let step = walk.read_step(source, 0, 3, async |known| {
                let (expected_known, rows) = pages.pop_front().expect("unexpected page read");
                let known: Vec<serde_json::Value> = serde_json::from_str(&known.0).expect("known edge IDs");
                assert_eq!(known.len(), expected_known.len());
                assert!(expected_known.iter().all(|edge| known.contains(edge)));
                Ok(rows)
            });
            assert!(matches!(
                std::pin::pin!(step).poll(&mut Context::from_waker(Waker::noop())),
                Poll::Ready(Ok(StepProgress::Complete)),
            ));
        }
        assert!(pages.is_empty(), "the step reads the second page");
        assert!(!walk.truncated);
        assert_eq!(walk.links.len(), edge_count);
        assert!(!keep_connected(source, Some("child-0"), false, 3, &mut walk.reached, &mut walk.links));
        assert_eq!(walk.links.len(), edge_count);
    }

    #[test]
    fn a_page_with_only_known_edges_ends_the_step() {
        let source = "stock";
        let limit = 128;
        let mut walk = TraceWalk::new(source);
        assert_eq!(walk.collect_page(source, 0, 3, (0..=limit).map(cycle_neighbor).collect()), StepProgress::More);
        assert_eq!(walk.collect_page(source, 0, 3, (0..=limit).map(cycle_neighbor).collect()), StepProgress::Complete);
        assert_eq!(walk.links.len(), limit);
        assert!(!walk.truncated);
    }

    #[test]
    fn exactly_128_identities_complete_without_truncation() {
        let source = "stock";
        let mut walk = TraceWalk::new(source);
        let (id, depth) = walk.pending.pop_front().expect("trace starts at its source");
        let rows = (0..127).map(|index| NeighborsRow {
            other_inventory_id: format!("child-{index}"),
            own_is_source: true,
            ..cycle_neighbor(index)
        }).collect();
        assert_eq!(walk.collect_page(&id, depth, 3, rows), StepProgress::Complete);
        while let Some((id, depth)) = walk.pending.pop_front() {
            assert_eq!(walk.collect_page(&id, depth, 3, Vec::new()), StepProgress::Complete);
        }
        assert_eq!(walk.reached.len(), 128);
        assert!(!walk.truncated);
    }

    #[test]
    fn the_global_edge_limit_truncates_when_another_edge_exists() {
        let mut walk = TraceWalk::new("stock");
        for page in [0..129, 128..257] {
            let rows = page.map(|index| NeighborsRow {
                other_inventory_id: "child".into(),
                ..cycle_neighbor(index)
            }).collect();
            assert_eq!(walk.collect_page("stock", 0, 3, rows), StepProgress::More);
        }
        assert!(!walk.truncated);
        let last = NeighborsRow { other_inventory_id: "child".into(), ..cycle_neighbor(256) };
        assert_eq!(walk.collect_page("stock", 0, 3, vec![last]), StepProgress::EdgeLimit);
        assert_eq!(walk.links.len(), 256);
        assert!(walk.truncated);
    }

    fn cycle_neighbor(index: usize) -> NeighborsRow {
        NeighborsRow {
            own_effect_id: Uuid(format!("stock-effect-{index}")),
            other_effect_id: Uuid(format!("child-effect-{index}")),
            other_inventory_id: format!("child-{}", index / 2),
            own_is_source: index % 2 == 0,
        }
    }

    #[test]
    fn effect_budget_starts_with_the_source_before_lower_ids() {
        let discovered = ["z-source", "m-neighbor", "a-descendant", "removed"]
            .map(str::to_owned).into();
        let reached = BTreeSet::from(["a-descendant".into(), "m-neighbor".into(), "z-source".into()]);

        assert_eq!(
            effect_identity_order(discovered, &reached),
            ["z-source", "m-neighbor", "a-descendant"],
        );
    }

    #[test]
    fn between_omits_a_path_with_a_missing_first_edge() {
        let mut reached = BTreeSet::from(["source".into(), "middle".into(), "target".into()]);
        let mut links = vec![Link {
            source_inventory_id: "middle".into(),
            destination_inventory_id: "target".into(),
            source_effect_id: "middle-effect".into(),
            destination_effect_id: "target-effect".into(),
        }];

        keep_connected("source", Some("target"), false, 2, &mut reached, &mut links);

        assert!(reached.is_empty());
        assert!(links.is_empty());
    }

    #[test]
    fn directional_traces_omit_detached_identities() {
        for (start, backward) in [("source", false), ("target", true)] {
            let mut reached = BTreeSet::from(["source".into(), "target".into(), "other".into()]);
            let (from, to) = if backward { ("other", "source") } else { ("target", "other") };
            let mut links = vec![Link {
                source_inventory_id: from.into(),
                destination_inventory_id: to.into(),
                source_effect_id: "first-effect".into(),
                destination_effect_id: "second-effect".into(),
            }];

            keep_connected(start, None, backward, 2, &mut reached, &mut links);

            assert_eq!(reached, BTreeSet::from([start.to_owned()]));
            assert!(links.is_empty());
        }
    }

    #[test]
    fn between_keeps_a_direct_edge_and_refuses_a_longer_path() {
        let mut reached = BTreeSet::from(["source".into(), "middle".into(), "target".into()]);
        let mut links = [("source", "target"), ("source", "middle"), ("middle", "target")]
            .into_iter()
            .map(|(from, to)| Link {
                source_inventory_id: from.into(),
                destination_inventory_id: to.into(),
                source_effect_id: from.into(),
                destination_effect_id: to.into(),
            })
            .collect();

        assert!(keep_connected("source", Some("target"), false, 1, &mut reached, &mut links));
        assert_eq!(reached, BTreeSet::from(["source".into(), "target".into()]));
        let [direct] = links.as_slice() else { panic!("expected one direct edge") };
        assert_eq!(direct.source_inventory_id, "source");
        assert_eq!(direct.destination_inventory_id, "target");
    }
}
