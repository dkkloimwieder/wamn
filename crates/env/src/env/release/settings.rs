//! Compare the project chart with the migration login's view of PostgreSQL.

use serde_json::{Map, Value};
use std::collections::BTreeSet;

#[derive(sqlx::FromRow)]
pub(super) struct RunningParameter {
    name: String,
    setting: Option<String>,
    unit: Option<String>,
    vartype: String,
    source: String,
    pending_restart: bool,
}

pub(super) async fn running(
    connection: &mut sqlx::PgConnection,
    names: &[&str],
) -> Result<Vec<RunningParameter>, sqlx::Error> {
    sqlx::query_as(
        "SELECT lower(name) AS name, setting, unit, vartype, source, pending_restart
         FROM pg_catalog.pg_settings WHERE lower(name) = ANY($1)",
    )
    .bind(names)
    .fetch_all(connection)
    .await
}

pub(super) fn differences<'a>(
    parameters: &'a Map<String, Value>,
    running: &[RunningParameter],
    skipped: &mut BTreeSet<&'a str>,
) -> Vec<String> {
    let mut differences = Vec::new();
    for (name, value) in parameters {
        let wanted = value.as_str().expect("resolved parameters are strings");
        let Some(row) = running.iter().find(|row| row.name == *name) else {
            differences.push(format!(
                "{name}: wanted {wanted}, running unavailable, pending_restart unknown"
            ));
            continue;
        };
        if matches!(
            row.source.as_str(),
            "client" | "user" | "database" | "database user" | "session" | "interactive" | "test"
        ) {
            if skipped.insert(name) {
                tracing::warn!(%name, source = %row.source, "session overrides the PostgreSQL setting, skipping comparison");
            }
            continue;
        }
        let unit = row.unit.as_deref().unwrap_or_default();
        let matches = row.setting.as_deref().is_some_and(|actual| {
            if row.pending_restart {
                return false;
            }
            if server_selected(name, wanted, actual, unit) {
                // Startup uses PGC_S_OVERRIDE when it replaces an explicit automatic size.
                if !matches!(row.source.as_str(), "configuration file" | "override") {
                    return false;
                }
                if skipped.insert(name) {
                    tracing::warn!(%name, source = %row.source, "PostgreSQL selected the running value, skipping comparison");
                }
                return true;
            }
            equivalent(name, wanted, actual, &row.vartype, unit)
        });
        if !matches {
            differences.push(format!(
                "{name}: wanted {wanted}, running {} (unit {unit:?}), pending_restart {}",
                row.setting.as_deref().unwrap_or("NULL"),
                row.pending_restart
            ));
        }
    }
    differences
}

// PostgreSQL 19 replaces these inputs at startup or reports the operating system's value.
fn server_selected(name: &str, wanted: &str, actual: &str, unit: &str) -> bool {
    match name {
        "wal_buffers" | "io_max_concurrency" => equivalent(name, wanted, "-1", "integer", unit),
        "transaction_buffers"
        | "subtransaction_buffers"
        | "commit_timestamp_buffers"
        | "tcp_keepalives_idle"
        | "tcp_keepalives_interval"
        | "tcp_keepalives_count"
        | "tcp_user_timeout" => equivalent(name, wanted, "0", "integer", unit),
        "wal_compression" => {
            matches!(actual, "pglz" | "lz4" | "zstd")
                && equivalent(name, wanted, "on", "enum", unit)
        }
        "default_text_search_config" => !wanted.contains('.') && actual.contains('.'),
        "application_name" => wanted.len() > 63 || wanted.bytes().any(|b| !(32..=126).contains(&b)),
        "log_min_messages" => wanted.contains(',') && wanted != actual,
        _ => false,
    }
}

#[expect(clippy::float_cmp, reason = "PostgreSQL integers are exact in f64")]
fn equivalent(name: &str, wanted: &str, actual: &str, vartype: &str, unit: &str) -> bool {
    match vartype {
        "bool" => match wanted.trim().to_ascii_lowercase().as_str() {
            "t" | "tr" | "tru" | "true" | "y" | "ye" | "yes" | "on" | "1" => actual == "on",
            "f" | "fa" | "fal" | "fals" | "false" | "n" | "no" | "of" | "off" | "0" => {
                actual == "off"
            }
            _ => false,
        },
        "enum" => {
            wanted.eq_ignore_ascii_case(actual)
                || match actual {
                    "on" | "off" => equivalent(name, wanted, actual, "bool", unit),
                    "debug2" => wanted.eq_ignore_ascii_case("debug"),
                    "auto (system)" | "auto (tsc)" => wanted.eq_ignore_ascii_case("auto"),
                    _ => false,
                }
        }
        "integer" | "real" => {
            let integer = vartype == "integer";
            let Some(number) = in_base_units(wanted.trim(), unit, integer) else {
                return false;
            };
            let Some(running) = in_base_units(actual, unit, integer) else {
                return false;
            };
            if integer {
                let requested = number.round_ties_even();
                let expected = match name {
                    "wal_buffers" if requested >= 0.0 => requested.max(4.0),
                    "autovacuum_work_mem" if requested >= 0.0 => requested.max(64.0),
                    _ => requested,
                };
                expected == running
            } else {
                // PostgreSQL displays real settings with %g (six significant digits).
                format!("{number:.5e}") == format!("{running:.5e}")
            }
        }
        _ if name == "log_timezone" => wanted.eq_ignore_ascii_case(actual),
        _ => wanted == actual,
    }
}

const MEMORY: &[(&str, f64)] = &[
    ("B", 1.),
    ("kB", 1024.),
    ("MB", 1_048_576.0),
    ("GB", 1_073_741_824.0),
    ("TB", 1_099_511_627_776.0),
];
const TIME: &[(&str, f64)] = &[
    ("us", 1.),
    ("ms", 1000.),
    ("s", 1_000_000.0),
    ("min", 60_000_000.0),
    ("h", 3_600_000_000.0),
    ("d", 86_400_000_000.0),
];

fn in_base_units(input: &str, unit: &str, integer: bool) -> Option<f64> {
    let base = unit.trim_start_matches(|c: char| c.is_ascii_digit());
    let units = if unit.is_empty() {
        &[][..]
    } else if MEMORY.iter().any(|(suffix, _)| *suffix == base) {
        MEMORY
    } else {
        TIME
    };
    let suffix = units
        .iter()
        .enumerate()
        .filter_map(|(i, (suffix, _))| {
            input
                .strip_suffix(suffix)
                .map(|number| (i, number.trim_end()))
        })
        .min_by_key(|(_, number)| number.len());
    let raw = suffix.map_or(input, |(_, number)| number);
    let unsigned = raw.strip_prefix(['-', '+']).unwrap_or(raw);
    let value = if integer && (unsigned.starts_with("0x") || unsigned.starts_with("0X")) {
        let magnitude = f64::from(u32::from_str_radix(&unsigned[2..], 16).ok()?);
        if raw.starts_with('-') {
            -magnitude
        } else {
            magnitude
        }
    } else if integer && unsigned.starts_with('0') && unsigned.bytes().all(|b| b.is_ascii_digit()) {
        f64::from(i32::from_str_radix(raw, 8).ok()?)
    } else {
        raw.parse::<f64>().ok()?
    };
    let Some((index, _)) = suffix else {
        return Some(value);
    };
    let scale = unit.strip_suffix(base)?.parse::<f64>().unwrap_or(1.0);
    let divisor = scale * units.iter().find(|(suffix, _)| *suffix == base)?.1;
    let converted = value * (units[index].1 / divisor);
    // PostgreSQL rounds a fraction to the next smaller unit before rounding to the base unit.
    if index == 0 {
        return Some(converted);
    }
    let step = units[index - 1].1 / divisor;
    Some((converted / step).round_ties_even() * step)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compares_postgres_values_in_the_servers_base_unit() {
        for (wanted, unit, actual) in [
            ("128MB", "8kB", "16384"),
            ("1.5 GB", "kB", "1572864"),
            ("1TB", "MB", "1048576"),
            ("12kB", "8kB", "2"),
            ("20480B", "8kB", "2"),
            ("1.0001GB", "kB", "1048576"),
            ("1d", "min", "1440"),
            ("1.5h", "s", "5400"),
            ("0.5min", "ms", "30000"),
            ("1500us", "ms", "2"),
            ("2ms", "us", "2000"),
            ("2.5s", "s", "2"),
            ("1e3", "ms", "1000"),
            ("010", "", "8"),
            ("0x10", "", "16"),
        ] {
            assert!(
                equivalent("", wanted, actual, "integer", unit),
                "{wanted} in {unit}"
            );
        }
        for wanted in ["on", "true", "YES", "1", "t"] {
            assert!(equivalent("", wanted, "on", "bool", ""));
        }
        for wanted in ["off", "False", "NO", "0", "f"] {
            assert!(equivalent("", wanted, "off", "bool", ""));
        }
        assert!(equivalent("", "WORKER", "worker", "enum", ""));
        assert!(equivalent("huge_pages", "false", "off", "enum", ""));
        assert!(equivalent("", "YES", "on", "enum", ""));
        assert!(equivalent("", "debug", "debug2", "enum", ""));
        assert!(equivalent("", "auto", "auto (tsc)", "enum", ""));
        assert!(!equivalent("", "false", "on", "enum", ""));
        assert!(equivalent("wal_buffers", "2", "4", "integer", "8kB"));
        assert!(equivalent(
            "autovacuum_work_mem",
            "32kB",
            "64",
            "integer",
            "kB"
        ));
        assert!(equivalent("", "384", "0600", "integer", ""));
        assert!(equivalent("", "0.0005s", "0", "real", "ms"));
        assert!(equivalent("", "500us", "0.5", "real", "ms"));
        assert!(!equivalent("", "128MB", "128", "integer", "8kB"));
        assert!(!equivalent("", "1s", "1", "integer", "MB"));
        assert!(!equivalent("", "Alpha", "alpha", "string", ""));
    }

    #[test]
    fn missing_and_pending_settings_delay_apply_but_session_values_do_not() {
        let wanted = json!({"application_name":"reports"});
        let parameters = wanted.as_object().unwrap();
        let mut skipped = BTreeSet::new();
        assert!(!differences(parameters, &[], &mut skipped).is_empty());
        let mut running = [RunningParameter {
            name: "application_name".into(),
            setting: Some("reports".into()),
            unit: None,
            vartype: "string".into(),
            source: "configuration file".into(),
            pending_restart: true,
        }];
        assert!(!differences(parameters, &running, &mut skipped).is_empty());
        running[0].pending_restart = false;
        assert!(differences(parameters, &running, &mut skipped).is_empty());
        running[0].setting = Some("worker".into());
        assert!(!differences(parameters, &running, &mut skipped).is_empty());
        running[0].source = "client".into();
        assert!(differences(parameters, &running, &mut skipped).is_empty());
        assert!(skipped.contains("application_name"));

        for (name, input, actual, source) in [
            ("wal_buffers", "-1", "512", "override"),
            ("transaction_buffers", "0", "128", "override"),
            ("subtransaction_buffers", "0", "128", "override"),
            ("commit_timestamp_buffers", "0", "128", "override"),
            ("io_max_concurrency", "-1", "16", "override"),
            ("tcp_keepalives_idle", "0", "7200", "configuration file"),
            ("wal_compression", "on", "pglz", "configuration file"),
            ("wal_compression", "true", "zstd", "configuration file"),
        ] {
            let wanted = json!({(name):input});
            let parameters = wanted.as_object().unwrap();
            let mut skipped = BTreeSet::new();
            let row = &mut running[0];
            row.name = name.into();
            row.setting = Some(actual.into());
            row.vartype = if name == "wal_compression" {
                "enum"
            } else {
                "integer"
            }
            .into();
            row.source = source.into();
            row.pending_restart = false;
            assert!(
                differences(parameters, &running, &mut skipped).is_empty(),
                "{name}"
            );
            assert!(skipped.contains(name));
            running[0].pending_restart = true;
            assert!(!differences(parameters, &running, &mut skipped).is_empty());
            running[0].pending_restart = false;
            running[0].source = "default".into();
            assert!(!differences(parameters, &running, &mut skipped).is_empty());
        }
    }
}
