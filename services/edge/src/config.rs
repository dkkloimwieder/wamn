//! The edge reads its configuration from one TOML file.
//! `services/edge/edge.example.toml` shows every key.

use crate::serving_context::ReleaseTarget;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Deserializer, de};
use wamn_registry::project_env_key;

/// The variable that names the configuration file.
pub const CONFIG_VARIABLE: &str = "WAMN_EDGE_CONFIG";

/// Everything the edge needs to serve.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeConfig {
    pub(crate) target: TargetConfig,
    pub(crate) release: ReleaseConfig,
    pub store: StoreConfig,
    pub(crate) http: HttpConfig,
    /// The device loop. Without it, the edge serves routes only.
    #[serde(default)]
    pub(crate) device: Option<DeviceConfig>,
    /// The forward of samples to the platform. Without it, samples stay in
    /// the store.
    #[serde(default)]
    pub(crate) forward: Option<ForwardConfig>,
}

/// The environment coordinate of the edge. The release names no project_env_key or
/// environment (R1), so the edge takes both from here, as the cloud host does.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetConfig {
    pub org: wamn_registry::OrgId,
    pub project: wamn_registry::ProjectId,
    pub env: wamn_registry::EnvName,
}

impl TargetConfig {
    /// The project_env_key and environment of the release, with project_env_key derived
    /// from the coordinate.
    pub fn release_target(&self) -> ReleaseTarget {
        ReleaseTarget::new(
            project_env_key(&self.org, &self.project, &self.env),
            self.env.clone(),
        )
    }
}

/// The release bundle that the edge serves.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseConfig {
    /// The release bundle directory.
    pub dir: PathBuf,
    /// The pinned digest of `edge-release.json`.
    pub digest: wamn_digest::Digest,
}

/// The run-state file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreConfig {
    /// The SQLite file of operation claims and samples.
    pub db: PathBuf,
}

/// The local ingress.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpConfig {
    /// The route host that the ingress answers.
    pub route_host: String,
    /// The address the ingress listens on.
    #[serde(deserialize_with = "HttpConfig::deserialize_listen")]
    pub listen: SocketAddr,
}

impl HttpConfig {
    fn deserialize_listen<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<SocketAddr, D::Error> {
        let listen = SocketAddr::deserialize(deserializer)?;
        if listen.ip().is_loopback() {
            Ok(listen)
        } else {
            Err(de::Error::custom(
                "edge ingress requires a loopback address",
            ))
        }
    }
}

/// The device loop: one attachment called for each frame of one device.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    /// The attachment whose operation the loop calls. Its route must change
    /// records and must name no idempotency key.
    pub attachment: wamn_package::canonical_name::CanonicalName,
    /// The fixed local principal of every device call.
    pub principal: wamn_identity_protocol::PrincipalId,
    /// The role in `grants.json` whose permissions the principal holds.
    pub role: String,
    pub serial: SerialConfig,
}

/// A serial device that sends one frame per line.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SerialConfig {
    /// The tty of the device.
    pub path: PathBuf,
    pub baud: u32,
    /// The most bytes in one frame before its newline. The loop drops a
    /// longer frame.
    pub max_frame: usize,
}

/// The platform route that receives each sample.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardConfig {
    /// The `https` URL of the platform route.
    pub url: String,
    /// The file of the device PAT. Only its owner may read it.
    pub token_file: PathBuf,
    /// PEM certificates that the forward trusts beside the system roots.
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
    /// The request element field of the platform route's idempotency key, such as
    /// `value.idempotency_key`. The forward writes the sample key into it.
    #[serde(default)]
    pub key_field: Option<String>,
    /// The 401 or 403 answers in a row after which the forward stops sending
    /// until the edge restarts.
    #[serde(default = "credential_bound")]
    pub credential_bound: NonZeroU32,
}

/// The default bound: with the backoff, the fifth failure comes about 75
/// seconds after the first.
fn credential_bound() -> NonZeroU32 {
    NonZeroU32::new(5).expect("5 is not zero")
}

impl EdgeConfig {
    /// Read the configuration file at `path`.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read the configuration {}", path.display()))?;
        Self::parse(&text)
    }

    /// Parse the configuration text.
    fn parse(text: &str) -> anyhow::Result<Self> {
        toml::from_str(text).context("parse the configuration")
    }
}

#[cfg(test)]
mod tests {
    use super::EdgeConfig;

    const EXAMPLE: &str = include_str!("../edge.example.toml");

    #[test]
    fn the_example_file_is_a_configuration_with_a_serial_device() {
        let config = EdgeConfig::parse(EXAMPLE).expect("the example parses");
        let device = config.device.expect("the example has a device");
        assert_eq!(device.serial.baud, 9600);
        let forward = config.forward.expect("the example has a forward");
        assert_eq!(forward.key_field.as_deref(), Some("value.idempotency_key"));
        assert_eq!(forward.credential_bound.get(), 5);
        assert_eq!(config.http.listen.port(), 8080);
        let non_loopback = EXAMPLE.replace("127.0.0.1:8080", "0.0.0.0:8080");
        assert!(EdgeConfig::parse(&non_loopback).is_err());
    }
}
