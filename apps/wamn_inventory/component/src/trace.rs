use std::collections::{BTreeMap, BTreeSet, VecDeque};

use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::data_access::scalar;
use wamn_guest::postgres_statements::{Connection, StatementError};

use crate::exports::wamn_inventory::inventory::trace as contract;
use crate::transaction;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/wamn/wamn_inventory/wamn/inventory_trace.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/wamn/wamn_inventory/wit/inventory_trace_operation.rs"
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

async fn read(
    connection: &mut Connection,
    request: contract::TraceRequest,
) -> Result<contract::TraceResult, Error> {
    let backward = matches!(request.direction, contract::Direction::Backward);
    if matches!(request.direction, contract::Direction::Between) != request.target_inventory_id.is_some() {
        return Err(Error::invalid("target_inventory_id"));
    }
    let depth_limit = request.depth.unwrap_or(DEFAULT_DEPTH);
    if !(0..=MAX_DEPTH).contains(&depth_limit) {
        return Err(Error::invalid("depth"));
    }

    let source = request.inventory_id.as_str();
    let mut pending = VecDeque::from([(source.to_owned(), 0)]);
    let mut reached = BTreeSet::from([source.to_owned()]);
    let mut discovered = vec![source.to_owned()];
    let mut links = Vec::new();
    let mut truncated = false;

    let step_limit = MAX_STEP_ROWS as usize;
    'visit: while let Some((id, depth)) = pending.pop_front() {
        let mut neighbors = statement::neighbors(connection, id.clone(), backward, MAX_STEP_ROWS, MAX_STEP_ROWS)
            .await
            .map_err(statement_error)?;
        if neighbors.len() > step_limit || neighbors.first().is_some_and(|row| row.more_candidates) {
            truncated = true;
            neighbors.truncate(step_limit);
        }
        for neighbor in neighbors {
            let (Some(own_effect), Some(other_effect), Some(other)) = (
                neighbor.own_effect_id,
                neighbor.other_effect_id,
                neighbor.other_inventory_id,
            ) else {
                continue;
            };
            let new_identity = !reached.contains(&other);
            if depth == depth_limit || (new_identity && reached.len() == MAX_IDENTITIES) {
                truncated = true;
                continue;
            }
            if links.len() == MAX_EDGES {
                truncated = true;
                break 'visit;
            }
            if new_identity {
                reached.insert(other.clone());
                discovered.push(other.clone());
                pending.push_back((other.clone(), depth + 1));
            }
            let link = if backward {
                Link {
                    source_inventory_id: other,
                    destination_inventory_id: id.clone(),
                    source_effect_id: other_effect.0,
                    destination_effect_id: own_effect.0,
                }
            } else {
                Link {
                    source_inventory_id: id.clone(),
                    destination_inventory_id: other,
                    source_effect_id: own_effect.0,
                    destination_effect_id: other_effect.0,
                }
            };
            links.push(link);
        }
    }

    let target = request.target_inventory_id.as_deref();
    if target.is_some() {
        truncated |= keep_connected(source, target, backward, depth_limit, &mut reached, &mut links);
    }
    let mut ids = effect_identity_order(discovered, &reached);
    let mut effects = statement::effects(connection, scalar::json_list(&ids), MAX_EFFECTS)
        .await
        .map_err(statement_error)?;
    if effects.len() > MAX_EFFECTS as usize {
        truncated = true;
        effects.retain(|effect| !effect.over_limit);
        let effect_ids: BTreeSet<_> = effects.iter().map(|effect| effect.id.0.as_str()).collect();
        links.retain(|link| {
            effect_ids.contains(link.source_effect_id.as_str())
                && effect_ids.contains(link.destination_effect_id.as_str())
        });
        reached = ids.into_iter().collect();
        keep_connected(source, target, backward, depth_limit, &mut reached, &mut links);
        effects.retain(|effect| reached.contains(&effect.inventory_id));
        ids = reached.into_iter().collect();
    }
    let effects: Vec<_> = effects
        .into_iter()
        .map(|effect| transaction::operation::row!(effect, contract::LedgerEffect))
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
    use super::{BTreeSet, Link, effect_identity_order, keep_connected};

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
