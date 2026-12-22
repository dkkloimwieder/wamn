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
    #[serde(default)]
    pub(crate) connection: std::collections::HashMap<String, ConnectionConfig>,
    pub(crate) target: TargetConfig,
    pub(crate) release: ReleaseConfig,
    pub store: StoreConfig,
    pub(crate) http: HttpConfig,
    /// The device loop. Without it, the edge serves routes only.
    #[serde(default)]
    pub(crate) device: Option<DeviceConfig>,
}

/// The org, project, and environment that the edge serves.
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
    /// The SQLite file of operation claims and pending requests.
    pub db: PathBuf,
    #[serde(default = "default_bytes")]
    pub(crate) max_bytes: std::num::NonZeroU64,
    #[serde(default)]
    pub(crate) when_full: WhenFull,
}
fn default_bytes() -> std::num::NonZeroU64 {
    std::num::NonZeroU64::new(1 << 30).unwrap()
}
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WhenFull {
    #[default]
    RefuseNew,
    DeleteOldest,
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

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "ConnectionSettings")]
pub(crate) struct ConnectionConfig {
    pub url: wamn_authority::connection_authority::HttpConnectionAuthority,
    pub token_file: PathBuf,
    pub ca_file: Option<PathBuf>,
    pub store_and_forward: Option<StoreAndForward>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoreAndForward {
    pub max_attempts: u32,
    pub retry_wait_seconds: u32,
    pub max_retry_wait_seconds: u32,
    pub max_reconnect_wait_seconds: u32,
    pub timeout_seconds: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectionSettings {
    r#type: String,
    url: String,
    token_file: PathBuf,
    ca_file: Option<PathBuf>,
    #[serde(default)]
    store_and_forward: bool,
    max_attempts: Option<NonZeroU32>,
    retry_wait_seconds: Option<NonZeroU32>,
    max_retry_wait_seconds: Option<NonZeroU32>,
    max_reconnect_wait_seconds: Option<NonZeroU32>,
    timeout_seconds: Option<NonZeroU32>,
}

impl TryFrom<ConnectionSettings> for ConnectionConfig {
    type Error = String;

    fn try_from(settings: ConnectionSettings) -> Result<Self, String> {
        use wamn_authority::connection_authority::{TlsPolicy, parse_http_connection_authority};
        if settings.r#type != "http" {
            return Err("connection type must be http".into());
        }
        let url = parse_http_connection_authority(&settings.url, TlsPolicy::VerifyAuthority)
            .map_err(|_| "url must be a valid HTTPS base URL")?;
        let setting = |name: &str, value: Option<NonZeroU32>, default| {
            if value.is_some() && !settings.store_and_forward {
                return Err(format!("{name} requires store_and_forward"));
            }
            Ok(value.map_or(default, NonZeroU32::get))
        };
        let retry = StoreAndForward {
            max_attempts: setting("max_attempts", settings.max_attempts, 20)?,
            retry_wait_seconds: setting("retry_wait_seconds", settings.retry_wait_seconds, 5)?,
            max_retry_wait_seconds: setting(
                "max_retry_wait_seconds",
                settings.max_retry_wait_seconds,
                900,
            )?,
            max_reconnect_wait_seconds: setting(
                "max_reconnect_wait_seconds",
                settings.max_reconnect_wait_seconds,
                60,
            )?,
            timeout_seconds: setting("timeout_seconds", settings.timeout_seconds, 30)?,
        };
        if retry.max_retry_wait_seconds < retry.retry_wait_seconds {
            return Err("max_retry_wait_seconds is below retry_wait_seconds".into());
        }
        if retry.max_reconnect_wait_seconds < retry.retry_wait_seconds {
            return Err("max_reconnect_wait_seconds is below retry_wait_seconds".into());
        }
        Ok(Self {
            url,
            token_file: settings.token_file,
            ca_file: settings.ca_file,
            store_and_forward: settings.store_and_forward.then_some(retry),
        })
    }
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
        toml::from_str(text)
            .map_err(|mut error| {
                // Report the setting without echoing the configuration line.
                error.set_input(None);
                error
            })
            .context("parse the configuration")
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
        let store: super::StoreConfig = toml::from_str(r#"db="edge.db""#).unwrap();
        assert_eq!(store.max_bytes.get(), 1 << 30);
        assert_eq!(store.when_full, super::WhenFull::RefuseNew);
        assert_eq!(config.http.listen.port(), 8080);
        let non_loopback = EXAMPLE.replace("127.0.0.1:8080", "0.0.0.0:8080");
        assert!(EdgeConfig::parse(&non_loopback).is_err());
    }

    const CONNECTION: &str = r#"
[connection.test]
type = "http"
url = "https://example.test/project/app/api"
token_file = "/missing"
"#;

    #[test]
    fn connections_default_to_direct_and_supply_retry_defaults_when_enabled() {
        let config = EdgeConfig::parse(&format!("{EXAMPLE}{CONNECTION}")).unwrap();
        let direct = &config.connection["test"];
        assert!(direct.store_and_forward.is_none());
        assert!(direct.ca_file.is_none());
        let config =
            EdgeConfig::parse(&format!("{EXAMPLE}{CONNECTION}store_and_forward = true")).unwrap();
        assert_eq!(
            config.connection["test"].store_and_forward,
            Some(super::StoreAndForward {
                max_attempts: 20,
                retry_wait_seconds: 5,
                max_retry_wait_seconds: 900,
                max_reconnect_wait_seconds: 60,
                timeout_seconds: 30,
            })
        );
    }

    #[test]
    fn invalid_connections_name_the_setting() {
        let refused = |text: &str, setting: &str| {
            let error = EdgeConfig::parse(text).unwrap_err();
            assert!(format!("{error:#}").contains(setting), "{error:#}");
        };
        refused(
            &EXAMPLE.replace("max_bytes = 1073741824", "max_bytes = 0"),
            "max_bytes",
        );
        for name in [
            "max_attempts",
            "retry_wait_seconds",
            "max_retry_wait_seconds",
            "max_reconnect_wait_seconds",
            "timeout_seconds",
        ] {
            refused(&format!("{EXAMPLE}{CONNECTION}{name} = 10"), name);
            refused(
                &format!("{EXAMPLE}{CONNECTION}store_and_forward = true\n{name} = 0"),
                name,
            );
        }
        for name in ["max_retry_wait_seconds", "max_reconnect_wait_seconds"] {
            refused(
                &format!("{EXAMPLE}{CONNECTION}store_and_forward = true\n{name} = 4"),
                name,
            );
        }
        refused(
            &format!("{EXAMPLE}{}", CONNECTION.replace("https://", "http://")),
            "url",
        );
        refused(
            &format!("{EXAMPLE}{}", CONNECTION.replacen("http", "other", 1)),
            "type",
        );
    }
}
