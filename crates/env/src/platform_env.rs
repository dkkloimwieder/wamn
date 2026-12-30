//! Database provisioning inputs rendered into the project chart.

use std::fmt;

use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use wamn_kubernetes::deployment_components::PostgresSettings;
use wamn_postgres::database::ConnectionConfig;
use wamn_registry::ProjectId;

use crate::env::document::Database;

/// Default number of host pods that serve an environment.
pub const fn default_host_pods() -> i32 {
    1
}

/// The host pods of an environment and the guest pool of each pod.
/// Every connection limit of a project database derives from this pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HostCapacity {
    pub host_pods: i32,
    pub guest_pool_size: i32,
}

impl Default for HostCapacity {
    fn default() -> Self {
        Self {
            host_pods: default_host_pods(),
            guest_pool_size: wamn_postgres::default_guest_pool_size(),
        }
    }
}

const MIN_CONNECTIONS: u64 = 100;
const POSTGRES_MAX_BACKENDS: u64 = 262_143;
// PostgreSQL counts the autovacuum launcher and the replication synchronization worker.
const POSTGRES_SPECIAL_WORKERS: u64 = 2;
enum Required {
    Backend(u64),
    Connections,
    ReplicationWal,
    Logical,
    Standby,
    Operator,
}

const REQUIRED: &[(&str, &str, Required)] = &[
    (
        "max_connections",
        "the project role limits determine the connection budget",
        Required::Connections,
    ),
    (
        "max_worker_processes",
        "workers count toward the PostgreSQL backend limit",
        Required::Backend(32),
    ),
    (
        "max_wal_senders",
        "WAL senders count toward the PostgreSQL backend limit",
        Required::Backend(10),
    ),
    (
        "autovacuum_worker_slots",
        "autovacuum workers count toward the PostgreSQL backend limit",
        Required::Backend(16),
    ),
    (
        "superuser_reserved_connections",
        "the connection budget reserves room for administration",
        Required::Operator,
    ),
    (
        "reserved_connections",
        "the connection budget reserves room for administration",
        Required::Operator,
    ),
    (
        "max_slot_wal_keep_size",
        "capture monitors the storage allowance for replication WAL",
        Required::ReplicationWal,
    ),
    (
        "wal_level",
        "capture requires logical decoding",
        Required::Logical,
    ),
    (
        "sync_replication_slots",
        "capture needs synchronized failover slots",
        Required::Standby,
    ),
    (
        "hot_standby_feedback",
        "standbys need feedback to synchronize failover slots",
        Required::Standby,
    ),
    (
        "max_replication_slots",
        "capture and standbys need replication slots",
        Required::Operator,
    ),
    (
        "wal_sender_timeout",
        "a short timeout can disconnect capture between feedback messages",
        Required::Operator,
    ),
    (
        "idle_replication_slot_timeout",
        "a paused reader must retain its replication slot",
        Required::Operator,
    ),
];

pub(crate) fn require_parameter(name: &str, project: &ProjectId) -> anyhow::Result<()> {
    ensure!(
        name.split('.').all(|part| {
            let mut bytes = part.bytes();
            matches!(bytes.next(), Some(b'a'..=b'z' | b'_'))
                && bytes
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'$')
        }),
        "project {project}: use a lowercase PostgreSQL parameter name instead of {name:?}"
    );
    if let Some((_, reason, _)) = REQUIRED.iter().find(|(key, ..)| *key == name) {
        anyhow::bail!("project {project}: cannot set {name} because {reason}");
    }
    Ok(())
}

// Budget 2 MiB per configured connection when sizing above the existing minimum.
const BYTES_PER_CONNECTION: f64 = 2.0 * 1024.0 * 1024.0;

#[derive(Debug)]
pub(crate) struct ConnectionBudgetError {
    pub(crate) project: ProjectId,
    capacity: HostCapacity,
    required: u64,
    limit: u64,
    reason: String,
}

impl fmt::Display for ConnectionBudgetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "project {}: host_pods {} with guest_pool_size {} requires max_connections {}, above limit {} ({})",
            self.project,
            self.capacity.host_pods,
            self.capacity.guest_pool_size,
            self.required,
            self.limit,
            self.reason,
        )
    }
}

impl std::error::Error for ConnectionBudgetError {}

pub(crate) fn max_connections(capacity: HostCapacity) -> u64 {
    // Reserve headroom for PostgreSQL and the operator.
    let role_connections = crate::roles::limits(capacity)
        .map(|role| role.connections)
        .sum::<u64>();
    (role_connections + 10).max(MIN_CONNECTIONS)
}

pub(crate) fn require_guest_capacity(
    project: &ProjectId,
    memory: &str,
    capacity: HostCapacity,
) -> anyhow::Result<()> {
    let required = max_connections(capacity);
    let memory_bytes = quantity_bytes(memory).with_context(|| {
        format!("project {project}: database memory must be a positive Kubernetes quantity")
    })?;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "positive memory budget rounds down to a whole connection"
    )]
    let memory_limit = (memory_bytes / BYTES_PER_CONNECTION) as u64;
    let backend_limit = POSTGRES_MAX_BACKENDS
        - POSTGRES_SPECIAL_WORKERS
        - REQUIRED
            .iter()
            .filter_map(|(_, _, value)| match value {
                Required::Backend(count) => Some(count),
                _ => None,
            })
            .sum::<u64>();
    let limit = memory_limit.clamp(MIN_CONNECTIONS, backend_limit);
    if required > limit {
        return Err(ConnectionBudgetError {
            project: project.clone(),
            capacity,
            required,
            limit,
            reason: if memory_limit >= backend_limit {
                "PostgreSQL backend limit after reserving worker and WAL sender processes".into()
            } else {
                format!("database memory {memory}")
            },
        }
        .into());
    }
    Ok(())
}

fn quantity_bytes(quantity: &str) -> Option<f64> {
    let (number, multiplier) = [
        ("Ki", 1024.0),
        ("Mi", 1_048_576.0),
        ("Gi", 1_073_741_824.0),
        ("Ti", 1_099_511_627_776.0),
        ("Pi", 1_125_899_906_842_624.0),
        ("Ei", 1_152_921_504_606_846_976.0),
        ("n", 1e-9),
        ("u", 1e-6),
        ("m", 1e-3),
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ]
    .into_iter()
    .find_map(|(suffix, multiplier)| {
        quantity
            .strip_suffix(suffix)
            .map(|number| (number, multiplier))
    })
    .unwrap_or((quantity, 1.0));
    if multiplier != 1.0 && number.contains(['e', 'E']) {
        return None;
    }
    let bytes = number.parse::<f64>().ok()? * multiplier;
    (bytes.is_finite() && bytes > 0.0).then_some(bytes)
}

fn wal_sizes(storage: &str) -> anyhow::Result<(i32, u64)> {
    let bytes = quantity_bytes(storage)
        .context("database storage must be a positive Kubernetes quantity")?;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "round positive storage down to whole MiB"
    )]
    let mib = (bytes / 1_048_576.0) as u64;
    ensure!(mib >= 1024, "database storage must be at least 1Gi for WAL");
    // Preserve the previous 1 GiB allowance when the volume share is smaller.
    let allowance = i32::try_from((mib / 16).max(1024))
        .context("database storage exceeds the PostgreSQL replication WAL range")?;
    Ok((allowance, (mib / 8).min(1024)))
}

fn parameters(database: &Database, capacity: HostCapacity) -> anyhow::Result<Value> {
    let (allowance, checkpoint) = wal_sizes(&database.storage)?;
    let memory = quantity_bytes(&database.memory)
        .context("database memory must be a positive Kubernetes quantity")?
        / 1_048_576.0;
    let mb = |size: f64| format!("{}MB", size.floor());
    let mut map = json!({
        "shared_buffers": mb((memory / 4.0).max(128.0)),
        "effective_cache_size": mb(memory * 0.75),
        "maintenance_work_mem": mb((memory / 16.0).max(64.0)),
        "io_method": "worker",
        "max_wal_size": format!("{checkpoint}MB"),
        "wal_keep_size": "512MB",
        "pg_stat_statements.max": "10000",
        "pg_stat_statements.track": "all",
        "pg_stat_statements.track_planning": "on",
        "track_io_timing": "on",
    });
    if database.instances >= 2 {
        map["logical_decoding_work_mem"] = "16MB".into();
    }
    for (key, value) in &database.parameters {
        map[key] = value.as_str().into();
    }
    for &(name, _, ref value) in REQUIRED {
        map[name] = match value {
            Required::Backend(count) => count.to_string(),
            Required::Connections => max_connections(capacity).to_string(),
            Required::ReplicationWal => format!("{allowance}MB"),
            Required::Logical => "logical".into(),
            Required::Standby if database.instances >= 2 => "on".into(),
            Required::Standby | Required::Operator => continue,
        }
        .into();
    }
    Ok(map)
}

/// Whether the PostgreSQL parameters differ from the ones applied before.
/// Both resolve with the new size, so a changed size alone is not a difference.
pub(crate) fn parameters_changed(
    before: Option<&Database>,
    after: &Database,
    capacity: HostCapacity,
) -> anyhow::Result<bool> {
    let Some(before) = before else {
        return Ok(false);
    };
    let resized = Database {
        parameters: before.parameters.clone(),
        ..after.clone()
    };
    Ok(parameters(&resized, capacity)? != parameters(after, capacity)?)
}

/// Project sizing and role values for the chart.
pub fn database_values(
    connection: &ConnectionConfig,
    capacity: HostCapacity,
    database_sizing: &Database,
    settings: &PostgresSettings,
    node_roles: bool,
) -> anyhow::Result<Value> {
    use wamn_registry::name;
    let database = &connection.database;
    let cluster = name::project_cluster(database);
    let roles: Vec<_> = crate::roles::limits(capacity)
        .map(|role| role.chart_role(database))
        .collect();
    let mut sizing = serde_json::to_value(database_sizing)?;
    if database_sizing
        .backup
        .as_ref()
        .is_some_and(|backup| backup.enabled)
    {
        add_destination(&mut sizing, settings)?;
    } else {
        sizing["backup"] = Value::Null;
    }
    sizing["name"] = json!(cluster);
    sizing["serviceAccountName"] = name::DATABASE_ACCOUNT.into();
    sizing["image"] = settings.image.as_str().into();
    sizing["roles"] = serde_json::to_value(roles)?;
    sizing["parameters"] = parameters(database_sizing, capacity)?;
    sizing["initializeRoles"] = crate::project_setup::initialize_roles_sql().into();
    sizing["grantSwitchWal"] = crate::project_setup::grant_switch_wal_sql().into();
    if node_roles {
        crate::node_role::place(&mut sizing, crate::node_role::NodeRole::Database);
    }
    let extensions = crate::sql::PLATFORM_EXTENSIONS.map(|name| json!({"name":name}));
    Ok(json!({
        "namespace":connection.credentials.namespace,
        "cluster":sizing,
        "database":{
            "name":database,"cluster":cluster,"owner":connection.username,"extensions":extensions
        }
    }))
}

pub(crate) fn backup_fields(
    settings: &PostgresSettings,
) -> anyhow::Result<&wamn_kubernetes::deployment_components::PostgresBackupSettings> {
    settings
        .backup
        .as_ref()
        .context("PostgreSQL backup requires a platform destination")
}

pub(crate) fn add_destination(
    cluster: &mut Value,
    settings: &PostgresSettings,
) -> anyhow::Result<()> {
    let destination = serde_json::to_value(backup_fields(settings)?)?;
    if let Value::Object(fields) = destination {
        for (key, value) in fields {
            cluster["backup"][key] = value;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::document::EnvFile;
    use wamn_postgres::database::connection_for;

    const ENVIRONMENT: &str = "
org: acme
env: dev
target: cloud
revocation_seconds: 60
host_pods: 3
projects:
  - name: reports
    database: {instances: 1, storage: 2Gi, cpu: 200m, memory: 512Mi}
    apps: {}
";

    #[test]
    fn memory_defaults_and_project_overrides() -> anyhow::Result<()> {
        let mut file: EnvFile = serde_saphyr::from_str(ENVIRONMENT)?;
        let capacity = file.host_capacity();
        let database = &mut file.projects[0].database;
        for (memory, shared, cache, maintenance) in [
            ("512Mi", "128MB", "384MB", "64MB"),
            ("8Gi", "2048MB", "6144MB", "512MB"),
            ("64Gi", "16384MB", "49152MB", "4096MB"),
        ] {
            database.memory = memory.into();
            let map = parameters(database, capacity)?;
            assert_eq!(map["shared_buffers"], shared);
            assert_eq!(map["effective_cache_size"], cache);
            assert_eq!(map["maintenance_work_mem"], maintenance);
            assert_eq!(map["io_method"], "worker");
            assert_eq!(map["wal_level"], "logical");
            assert!(map.get("sync_replication_slots").is_none());
        }
        database.instances = 2;
        database.parameters = serde_json::from_value(json!({
            "shared_buffers":"3GB", "max_wal_size":"4GB", "logical_decoding_work_mem":"32MB",
            "pg_stat_statements.track":"top"
        }))?;
        let map = parameters(database, capacity)?;
        for (name, value) in &database.parameters {
            assert_eq!(map[name], *value);
        }
        assert_eq!(map["sync_replication_slots"], "on");
        assert_eq!(map["hot_standby_feedback"], "on");
        file.require_valid()
    }

    #[test]
    fn only_a_parameter_change_is_undone() -> anyhow::Result<()> {
        let mut file: EnvFile = serde_saphyr::from_str(ENVIRONMENT)?;
        let capacity = file.host_capacity();
        let before = file.projects.remove(0).database;
        let changed = |after: &Database| parameters_changed(Some(&before), after, capacity);

        let parameters = Database {
            parameters: [("huge_pages".into(), "on".into())].into(),
            ..before.clone()
        };
        assert!(changed(&parameters)?);
        assert!(!parameters_changed(None, &parameters, capacity)?);

        // These sizes also change the derived defaults.
        for size in [
            Database {
                instances: 2,
                ..before.clone()
            },
            Database {
                storage: "64Gi".into(),
                ..before.clone()
            },
            Database {
                cpu: "1".into(),
                memory: "8Gi".into(),
                ..before.clone()
            },
        ] {
            assert!(!changed(&size)?);
        }
        Ok(())
    }

    #[test]
    fn environment_refuses_reserved_or_invalid_parameter_names() -> anyhow::Result<()> {
        let mut file: EnvFile = serde_saphyr::from_str(ENVIRONMENT)?;
        for name in
            REQUIRED
                .iter()
                .map(|entry| entry.0)
                .chain(["Max_Connections", "bad-name", "a..b", ""])
        {
            file.projects[0].database.parameters = [(name.to_owned(), "1".into())].into();
            assert!(file.require_valid().is_err(), "{name}");
        }
        Ok(())
    }

    #[test]
    fn replication_allowance_uses_at_least_one_gib() -> anyhow::Result<()> {
        for (storage, expected_mib) in [("10Gi", 1024), ("100Gi", 6400)] {
            let wal = wal_sizes(storage)?;
            assert_eq!(wal.0, expected_mib);
        }
        Ok(())
    }

    #[test]
    fn project_storage_must_cover_the_minimum_wal_budget() {
        for storage in ["1023Mi", "1G", "invalid"] {
            assert!(wal_sizes(storage).is_err());
        }
    }

    #[test]
    fn host_pods_and_guest_pool_size_set_role_and_database_connection_limits() -> anyhow::Result<()>
    {
        for (setting, expected_role, expected_database) in [
            ("", 48, 100),
            ("guest_pool_size: 32\n", 96, 142),
            // Refresh can render a deployed pool paired with newer, smaller sizing.
            ("guest_pool_size: 300\n", 900, 946),
        ] {
            let file: EnvFile = serde_saphyr::from_str(&format!("{setting}{ENVIRONMENT}"))?;
            file.require_valid()?;
            let project = &file.projects[0];
            let connection = connection_for(
                &file.triple(&project.name),
                &"abcd1234".parse()?,
                "acme--dev",
            );
            let settings = PostgresSettings {
                image: "example.invalid/postgres:test".into(),
                backup: None,
            };
            let values = database_values(
                &connection,
                file.host_capacity(),
                &project.database,
                &settings,
                false,
            )?;
            let cluster = &values["cluster"];
            let app = cluster["roles"]
                .as_array()
                .context("project roles")?
                .iter()
                .find(|role| role["name"] == wamn_role::APP_LOGIN)
                .context("app role")?;
            assert_eq!(app["connectionLimit"], expected_role);
            assert_eq!(
                cluster["parameters"]["max_connections"],
                expected_database.to_string()
            );
        }
        Ok(())
    }

    #[test]
    fn postgres_backend_limit_reserves_the_workers_that_the_chart_sets() -> anyhow::Result<()> {
        let project = "reports".parse()?;
        let capacity = |guest_pool_size| HostCapacity {
            host_pods: 1,
            guest_pool_size,
        };
        require_guest_capacity(&project, "512Gi", capacity(262_053))?;
        let error = require_guest_capacity(&project, "512Gi", capacity(262_054))
            .expect_err("PostgreSQL backend capacity exceeded");
        let message = error.to_string();
        assert!(message.contains("above limit 262083"), "{message}");
        assert!(message.contains("PostgreSQL backend limit"), "{message}");
        Ok(())
    }
}
