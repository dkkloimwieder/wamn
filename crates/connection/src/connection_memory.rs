//! The host's memory of the connection facts of a call
//! (docs/architecture/execution.md#connection-memory).
//!

use std::collections::BTreeMap;

use moka::policy::EvictionPolicy;
use moka::sync::Cache;
use wamn_log_event::Severity;

/// The number of entries of each bounded map.
const MAP_ENTRIES: u64 = 1024;

/// A bounded map that evicts its least recently used entry.
pub fn bounded<K, V>() -> Cache<K, V>
where
    K: std::hash::Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    Cache::builder()
        .max_capacity(MAP_ENTRIES)
        .eviction_policy(EvictionPolicy::lru())
        .build()
}

/// The state represented by the project database's `platform.connection.active` flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionStatus {
    Active,
    Disabled,
}

/// The mutable fact of one connection.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionFact {
    pub active_generation: i64,
    #[serde(with = "log_level")]
    pub log_level: Severity,
    pub log_payload: bool,
    pub status: ConnectionStatus,
    /// The credential of the active generation, when it has one.
    pub credential_id: Option<uuid::Uuid>,
    pub service_principal_id: wamn_identity_protocol::PrincipalId,
    pub authority: Option<String>,
}

mod log_level {
    use serde::{Deserialize, Deserializer, Serializer};
    use wamn_log_event::Severity;

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde passes fields by reference"
    )]
    pub fn serialize<S: Serializer>(level: &Severity, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(level.as_str())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Severity, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// The map from integration name to connection id of one environment.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvConnections {
    pub connections: BTreeMap<String, uuid::Uuid>,
}
