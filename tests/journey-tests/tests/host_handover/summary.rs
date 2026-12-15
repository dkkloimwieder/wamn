use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    Markers, Read,
    observe::{Event, addresses},
};

pub fn templates(events: &[Event], m: &mut Markers) {
    let mut previous = None;
    for e in events
        .iter()
        .filter(|e| e.object == "Deployment" && !e.change.is_null())
    {
        let template = &e.change["template"];
        if previous.is_some_and(|p| p != template) && (m.load_start..=m.load_end).contains(&e.time)
        {
            m.template_changed.get_or_insert(e.time);
            m.template_changes
                .push(json!({"time":e.time,"image":e.change["image"]}));
        }
        previous = Some(template);
    }
}

fn latency(mut times: Vec<u128>) -> Value {
    times.sort_unstable();
    let n = times.len();
    let percentile = |p: usize| times.get((n * p).div_ceil(100).saturating_sub(1));
    json!({"count":n,"p50":percentile(50),"p95":percentile(95),"p99":percentile(99),"max":times.last()})
}

fn requests(rows: &[Read], m: &Markers) -> Value {
    let mut statuses = BTreeMap::new();
    let mut first = None;
    let mut last = None;
    let mut run = 0;
    let mut longest = 0;
    let mut failed = 0;
    for row in rows {
        *statuses.entry(row.status.as_str()).or_insert(0usize) += 1;
        if row.success {
            run = 0;
        } else {
            run += 1;
            failed += 1;
            longest = longest.max(run);
            first.get_or_insert(row);
            last = Some(row);
        }
    }
    let mut phases = json!({});
    let changed = m.template_changed.unwrap_or(m.load_end);
    let settled = m.settled.unwrap_or(m.load_end);
    for (phase, start, end) in [
        ("before", m.load_start, changed),
        ("during", changed, settled),
        ("after", settled, m.load_end + 1),
    ] {
        let reads = rows.iter().filter(|r| (start..end).contains(&r.start_ms));
        phases[phase] = json!({"all":latency(reads.clone().map(|r|r.latency_ms).collect()),
            "successful":latency(reads.filter(|r|r.success).map(|r|r.latency_ms).collect())});
    }
    json!({"total":rows.len(),"succeeded":rows.len()-failed,"failed":failed,"statuses":statuses,"timeouts":rows.iter().filter(|r|r.timeout).count(),
        "longest_failure_run":longest,"first_failure":first,"last_failure":last,
        "first_to_last_ms":first.zip(last).map(|(a,b)|b.start_ms-a.start_ms),"latency_ms":phases})
}

// Replay the last recorded fields of each object at each change of state.
struct State<'a> {
    time: i64,
    objects: BTreeMap<(&'static str, &'a str), &'a Value>,
}

impl State<'_> {
    fn values(&self, object: &str) -> impl Iterator<Item = &Value> {
        self.objects
            .iter()
            .filter_map(move |((ty, _), v)| (*ty == object).then_some(*v))
    }

    fn endpoints(&self) -> impl Iterator<Item = (&str, bool)> {
        self.values("EndpointSlice").flat_map(addresses)
    }

    fn pod(&self, uid: &Value) -> Option<&Value> {
        self.values("Pod").find(|v| v["uid"] == *uid)
    }

    fn workload(&self, id: &Value) -> bool {
        id.is_string()
            && self
                .values("Workload")
                .any(|w| w["id"] == *id && w["ready"] == "True")
    }
}

fn states<'a>(events: &'a [Event], m: &Markers) -> Vec<State<'a>> {
    let mut times = BTreeSet::from([m.load_start, m.load_end]);
    for e in events {
        times.insert(e.time);
        if e.object == "Pod" {
            times.extend(
                ["start", "end"]
                    .into_iter()
                    .filter_map(|k| e.change[k].as_i64()),
            );
        }
    }
    let mut current = BTreeMap::new();
    let mut events = events.iter().peekable();
    let mut snapshots = Vec::new();
    for &time in times.range(m.load_start..=m.load_end) {
        while let Some(e) = events.next_if(|e| e.time <= time) {
            let key = (e.object, e.name.as_str());
            if e.change.is_null() {
                current.remove(&key);
            } else {
                current.insert(key, &e.change);
            }
            // A final container status and pod removal can share a millisecond.
            if time > m.load_start && events.peek().is_some_and(|next| next.time == time) {
                snapshots.push(State {
                    time,
                    objects: current.clone(),
                });
            }
        }
        snapshots.push(State {
            time,
            objects: current.clone(),
        });
    }
    snapshots
}

fn spans(states: &[State], active: impl Fn(&State) -> bool) -> Vec<Value> {
    let mut result = Vec::new();
    let mut start = None;
    for state in states {
        if active(state) {
            start.get_or_insert(state.time);
        } else if let Some(from) = start.take() {
            result.push(json!({"start":from,"end":state.time,"ms":state.time-from}));
        }
    }
    if let (Some(from), Some(last)) = (start, states.last()) {
        result.push(json!({"start":from,"end":last.time,"ms":last.time-from,"open":true}));
    }
    result
}

struct Pod<'a> {
    name: &'a str,
    fields: &'a Value,
    id: &'a Value,
    first: usize,
    removed: Option<i64>,
    end: Option<i64>,
    restarts: BTreeSet<u64>,
}

impl Pod<'_> {
    fn running(&self, time: i64) -> bool {
        self.fields["start"].as_i64().is_some_and(|t| t <= time)
            && self.end.is_none_or(|t| time < t)
    }

    fn details(&self, states: &[State]) -> Value {
        let p = self.fields;
        let ip = &p["ip"];
        let states = &states[self.first..];
        let first = |test: &dyn Fn(&State) -> bool| states.iter().find(|s| test(s)).map(|s| s.time);
        let registered =
            |s: &State| self.id.is_string() && s.values("Host").any(|h| h["id"] == *self.id);
        let ready = |s: &State| s.workload(self.id);
        let lost = |test: &dyn Fn(&State) -> bool| {
            states
                .iter()
                .skip_while(|s| !test(s))
                .find(|s| !test(s))
                .map(|s| s.time)
        };
        let listed = |s: &State| s.endpoints().any(|(a, _)| ip == a);
        let mut row = json!({"name":self.name,"node":p["node"],"uid":p["uid"],"ip":ip,"image":p["image"],"host_id":self.id,
            "restart_counts":self.restarts,"restart_count_changed":self.restarts.len()>1});
        if self.first != 0 {
            row["created"] = p["creation"].clone();
            row["container_start"] = p["start"].clone();
            row["pod_ready"] = json!(first(&|s| s
                .pod(&p["uid"])
                .is_some_and(|v| v["ready"] == "True")));
            row["registered"] = json!(first(&registered));
            row["workload_ready"] = json!(first(&ready));
            row["address_listed"] = json!(first(&listed));
            row["address_ready"] = json!(first(&|s| s.endpoints().any(|(a, r)| ip == a && r)));
        }
        if self.first == 0 || self.removed.is_some() || !p["deletion"].is_null() {
            // Stop attributing an address to this pod when another pod takes it.
            let owns = |s: &State| {
                !s.values("Pod")
                    .any(|v| v["uid"] != p["uid"] && v["ip"] == *ip && ip.is_string())
            };
            let until = states
                .iter()
                .position(|s| !owns(s))
                .map_or(states.len(), |i| i + 1);
            let address_states = &states[..until];
            let intervals = spans(address_states, |s| owns(s) && listed(s));
            let removed = intervals
                .last()
                .filter(|span| span["open"] != true)
                .and_then(|span| span["end"].as_i64());
            let listed_after = |start: i64| {
                intervals
                    .iter()
                    .filter_map(|span| {
                        let from = span["start"].as_i64()?.max(start);
                        Some((span["end"].as_i64()? - from).max(0))
                    })
                    .sum::<i64>()
            };
            // deletionTimestamp is the grace deadline. Measure from the first deletion notice.
            let deletion = first(&|s| s.pod(&p["uid"]).is_some_and(|v| !v["deletion"].is_null()));
            row["deletion_seen"] = json!(deletion);
            row["deletion_timestamp"] = p["deletion"].clone();
            row["ready_false"] = json!(first(&|s| s
                .pod(&p["uid"])
                .is_some_and(|v| v["ready"] == "False")));
            row["container_end"] = json!(self.end);
            row["container_end_from_removal"] = json!(self.removed.is_some() && p["end"].is_null());
            row["pod_removed"] = json!(self.removed);
            row["host_removed"] = json!(lost(&registered));
            row["workload_unready_or_removed"] = json!(lost(&ready));
            row["address_removed"] = json!(removed);
            row["listed_unready"] = json!(spans(address_states, |s| owns(s)
                && s.endpoints().any(|(a, r)| ip == a && !r)));
            row["listed_after_deletion_ms"] = json!(deletion.map(listed_after));
            row["listed_after_container_end_ms"] = json!(self.end.map(listed_after));
            row["address_spans"] = Value::Array(intervals);
        }
        row
    }
}

fn pods<'a>(states: &'a [State]) -> Vec<Pod<'a>> {
    let mut pods = BTreeMap::new();
    for (index, s) in states.iter().enumerate() {
        for (&(ty, name), &fields) in &s.objects {
            if ty != "Pod" {
                continue;
            }
            let pod = pods.entry(fields["uid"].as_str()).or_insert_with(|| Pod {
                name,
                fields,
                id: &Value::Null,
                first: index,
                removed: None,
                end: None,
                restarts: BTreeSet::new(),
            });
            pod.fields = fields;
            pod.restarts.extend(fields["restarts"].as_u64());
            if let Some(host) = s
                .values("Host")
                .find(|h| h["ip"] == fields["ip"] && h["ip"].is_string())
            {
                pod.id = &host["id"];
            }
        }
    }
    for pod in pods.values_mut() {
        pod.removed = states[pod.first..]
            .iter()
            .find(|s| s.pod(&pod.fields["uid"]).is_none())
            .map(|s| s.time);
        pod.end = pod.fields["end"].as_i64().or(pod.removed);
    }
    pods.into_values().collect()
}

pub fn report(events: &[Event], rows: &[Read], m: &Markers) -> Value {
    let mut report = requests(rows, m);
    let states = states(events, m);
    let initial = &states[0];
    let deployment = initial.values("Deployment").next().unwrap_or(&Value::Null);
    report["deployment"] = deployment.clone();
    report["host_count_changed"] = json!(states.iter().any(|s| {
        !s.values("Deployment")
            .any(|d| d["desired"] == deployment["desired"])
    }));
    let databases = |s: &State| {
        s.values("DatabasePod")
            .map(|p| json!([p["uid"], p["restarts"], p["start"]]))
            .collect::<Vec<_>>()
    };
    let original = databases(initial);
    report["database_restart"] = json!(states.iter().any(|s| databases(s) != original));
    report["observer_gaps"] = json!(
        events
            .iter()
            .filter(|e| e.object == "ObserverGap" && !e.change.is_null())
            .collect::<Vec<_>>()
    );
    let pods = pods(&states);
    for (key, old) in [("old", true), ("new", false)] {
        report[key] = json!(
            pods.iter()
                .filter(|p| (p.first == 0) == old)
                .map(|p| p.details(&states))
                .collect::<Vec<_>>()
        );
    }
    let last = states.last().unwrap();
    report["images_replaced"] = json!(
        last.values("Pod").count() == initial.values("Pod").count()
            && last.values("Pod").all(|p| p["image"].is_string()
                && initial.values("Pod").all(|o| o["image"].is_string()
                    && o["uid"] != p["uid"]
                    && o["image"] != p["image"]))
    );
    report["no_running_application"] = json!(spans(&states, |s| !pods
        .iter()
        .any(|p| p.running(s.time) && s.workload(p.id))));
    report["no_ready_address"] = json!(spans(&states, |s| !s.endpoints().any(|(_, r)| r)));
    report["only_ended_addresses"] = json!(spans(&states, |s| s.endpoints().next().is_some()
        && s.endpoints().all(|(a, _)| pods
            .iter()
            .filter(|p| p.fields["ip"] == a && states[p.first].time <= s.time)
            .max_by_key(|p| p.first)
            .is_some_and(|p| p.end.is_some_and(|end| end <= s.time)))));
    report
}
