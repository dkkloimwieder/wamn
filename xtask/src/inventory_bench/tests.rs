use std::time::Duration;

use super::config::{self, Config};
use super::metrics::{Operation::*, Outcome, Reply};
use super::stock::{assign, classify_error, client_index, mix};
use super::{next_count, step_lengths};

#[test]
fn schedules_each_burst_in_steps_with_a_short_final_step() {
    let step = Duration::from_secs(10);
    let durations = [1, 20, 24].map(Duration::from_secs);
    let schedules: Vec<Vec<_>> = durations
        .into_iter()
        .map(|duration| step_lengths(duration, step).map(|length| length.as_secs()).collect())
        .collect();
    assert_eq!(schedules, [vec![1], vec![10, 10], vec![10, 10, 4]]);

    let workers = config::Workers { start: 2, multiply: 3, maximum: 10 };
    let counts: Vec<_> = std::iter::successors(Some(workers.start), |&count| {
        Some(next_count(count, &workers))
    }).take(4).collect();
    assert_eq!(counts, [2, 6, 10, 10]);
}

#[test]
fn assigns_each_row_to_exactly_one_worker_and_rotates_clients() {
    let rows = 23;
    let workers = 5;
    let assigned = assign((0..rows).collect(), workers);
    let mut observed = assigned.into_iter().enumerate().flat_map(|(worker, rows)| {
        rows.into_iter().map(move |row| (row, worker))
    }).collect::<Vec<_>>();
    observed.sort_unstable();
    assert_eq!(observed, (0..rows).map(|row| (row, row % workers)).collect::<Vec<_>>());

    let indexes: Vec<_> = (0..workers).map(|worker| client_index(worker, 3)).collect();
    assert_eq!(indexes, [0, 1, 2, 0, 1]);
}

#[test]
fn orders_default_mix_by_smooth_weighted_round_robin() {
    let sequence = mix(config::weights(&Config::default().mix)).sequence;
    assert_eq!(sequence, [
        Move, Adjust, CurrentRead, Status, Move, Adjust, CurrentRead, Move, Adjust, CurrentRead,
    ]);
    assert_eq!(mix([0, 0, 2, 1]).sequence, [Status, CurrentRead, Status]);
}

#[test]
fn config_uses_the_documented_defaults() {
    let yaml = include_str!("../../../apps/wamn_inventory/bench/default.yaml");
    let (from_file, _) = config::parse(yaml).expect("default YAML must be valid");
    let (from_empty, _) = config::parse("{}").expect("omitted fields use defaults");
    assert_eq!(serde_json::to_value(from_file).unwrap(), serde_json::to_value(from_empty).unwrap());
}

#[test]
fn every_bench_configuration_file_is_valid() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../apps/wamn_inventory/bench");
    for entry in std::fs::read_dir(folder).expect("read the bench folder") {
        let path = entry.expect("read a bench folder entry").path();
        let yaml = std::fs::read_to_string(&path).expect("read a bench configuration");
        assert!(config::parse(&yaml).is_ok(), "{} must be valid", path.display());
    }
}

#[test]
fn a_key_missing_from_the_mix_has_weight_zero() {
    let (config, _) = config::parse("mix: {current_read: 7}").expect("a mix with reads only is valid");
    assert_eq!(config::weights(&config.mix), [0, 0, 0, 7]);
}

#[test]
fn config_counts_partial_steps_toward_the_limit_across_bursts() {
    config::parse("bursts: [4999000ms, 5000100ms]\nstep: 1s")
        .expect("10000 steps fit the limit");
    let error = config::parse("bursts: [4999100ms, 5000100ms]\nstep: 1s")
        .expect_err("10001 steps exceed the limit");
    assert!(error.to_string().contains("step"));
}

#[test]
fn config_refuses_unknown_fields_and_invalid_values() {
    let invalid = [
        ("oops: true", "oops"),
        ("workers: {oops: 8}", "oops"),
        ("workers: example-marker", "workers"),
        ("mix: example-marker", "mix"),
        ("break: example-marker", "break"),
        ("adjust: example-marker", "adjust"),
        ("workers: {start: 0}", "workers.start"),
        ("workers: {start: 5, maximum: 2}", "workers.maximum"),
        ("workers: {multiply: 1}", "workers.multiply"),
        ("clients: -1", "clients"),
        ("mix: {move: 0, adjust: 0, status: 0, current_read: 0}", "mix"),
        ("mix: {move: 300, adjust: 300, status: 300, current_read: 101}", "mix"),
        ("mix: {adjust: -1}", "mix.adjust"),
        ("break: {error_share: 1.1}", "break.error_share"),
        ("break: {throughput_gain: .nan}", "break.throughput_gain"),
        ("break: {p95: 0s}", "break.p95"),
        ("break: {consecutive_steps: 0}", "break.consecutive_steps"),
        ("adjust: {targets: ['1e9', '1']}", "adjust.targets"),
        ("adjust: {targets: ['1', '0.000']}", "adjust.targets"),
        ("adjust: {targets: ['1', '01.000']}", "adjust.targets"),
        ("adjust: {targets: ['1']}", "adjust.targets"),
        ("bursts: []", "bursts"),
        ("bursts: [15s, 0s]", "bursts[1]"),
        ("cooldown: now", "cooldown"),
        ("step: 0s", "step"),
    ];
    for (yaml, field) in invalid {
        let error = config::parse(yaml).expect_err("invalid benchmark configuration");
        assert!(format!("{error:#}").contains(field), "expected a diagnostic for {field}");
    }
}

#[test]
fn reads_app_client_error_forms_and_status_codes() {
    let route = "/inventory/move";
    let parse = |message| classify_error(route, &format!("{route} {message}")).0;
    assert!(matches!(parse("refused the request (stale_revision)"), Outcome::Refused(code) if code == "stale_revision"));
    assert!(matches!(parse("refused a duplicate value (unique_violation)"), Outcome::Refused(code) if code == "unique_violation"));
    assert!(matches!(parse("refused the request (outcome-unknown)"), Outcome::Unknown));
    assert!(matches!(parse("returned HTTP 503 Service Unavailable"), Outcome::Unknown));
    assert!(matches!(parse("refused the request or returned no value"), Outcome::Unknown));
    assert!(matches!(parse("did not return one response element"), Outcome::Unknown));
    assert_eq!(classify_error(route, "/inventory/move returned HTTP 503 Service Unavailable").1, Reply::StatusHeaders);
    assert_eq!(classify_error(route, "/inventory/move did not return one response element").1, Reply::Full);
    assert_eq!(classify_error(route, "call /inventory/move").1, Reply::None);
    assert_eq!(classify_error(route, "read /inventory/move response").1, Reply::Incomplete);
    assert!(matches!(parse("returned HTTP 401 Unauthorized"), Outcome::Transport { unauthorized: true }));
    assert!(matches!(parse("returned HTTP 400 Bad Request"), Outcome::Transport { unauthorized: false }));
    assert!(matches!(parse("response exceeds 1 MiB"), Outcome::Transport { unauthorized: false }));
}
