//! The edge reads its configuration from one TOML file.
//! `services/edge/edge.example.toml` shows every key.

use crate::serving_context::ReleaseTarget;
use std::net::SocketAddr;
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
    pub(crate) platform: Option<crate::platform::Settings>,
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
    /// The serial connection reserved for this loop.
    pub connection: String,
    /// The most frames that wait for the loop. The reader drops a new frame
    /// while the queue is full. Each `u16` is a valid capacity of a Tokio channel.
    #[serde(default = "default_waiting_frames")]
    pub(crate) max_waiting_frames: std::num::NonZeroU16,
}

fn default_waiting_frames() -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(1000).unwrap()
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
    #[serde(deserialize_with = "frame_limit")]
    pub max_frame: usize,
}

fn frame_limit<'de, D: Deserializer<'de>>(input: D) -> Result<usize, D::Error> {
    std::num::NonZeroUsize::deserialize(input)
        .map(std::num::NonZeroUsize::get)
        .map_err(|_| de::Error::custom("max_frame must be positive"))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TcpConfig {
    #[serde(deserialize_with = "tcp_address")]
    pub address: String,
    #[serde(default = "default_frame_limit", deserialize_with = "frame_limit")]
    pub max_frame: usize,
}

fn default_frame_limit() -> usize {
    4096
}

fn tcp_address<'de, D: Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let address =
        String::deserialize(input).map_err(|_| de::Error::custom("address must be a string"))?;
    if valid_address(&address) {
        Ok(address)
    } else {
        Err(de::Error::custom(
            "address requires a host and a nonzero port",
        ))
    }
}

fn valid_address(address: &str) -> bool {
    if let Ok(socket) = address.parse::<SocketAddr>() {
        return socket.port() != 0;
    }
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<std::num::NonZeroU16>().is_ok()
        && host.len() <= 253
        && !host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "toml::Table")]
pub(crate) enum ConnectionConfig {
    Http(HttpConnectionConfig),
    Tcp(TcpConfig),
    Serial(SerialConfig),
}

impl TryFrom<toml::Table> for ConnectionConfig {
    type Error = toml::de::Error;

    fn try_from(mut settings: toml::Table) -> Result<Self, Self::Error> {
        // Deserialize the selected table directly so TOML retains the field path.
        match settings
            .remove("type")
            .as_ref()
            .and_then(toml::Value::as_str)
        {
            Some("http") => settings.try_into().map(Self::Http),
            Some("tcp") => settings.try_into().map(Self::Tcp),
            Some("serial") => settings.try_into().map(Self::Serial),
            _ => Err(de::Error::custom("type must be http, tcp or serial")),
        }
    }
}

impl ConnectionConfig {
    pub(crate) fn store_and_forward(&self) -> Option<&StoreAndForward> {
        match self {
            Self::Http(http) => http.store_and_forward.as_ref(),
            Self::Tcp(_) | Self::Serial(_) => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "HttpConnectionSettings")]
pub(crate) struct HttpConnectionConfig {
    pub url: wamn_authority::connection_authority::HttpConnectionAuthority,
    pub token_file: Option<std::sync::Arc<Path>>,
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

/// The settings of store and forward as a section gives them, before the check.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RetrySettings {
    pub store_and_forward: bool,
    pub max_attempts: Option<u32>,
    pub retry_wait_seconds: Option<u32>,
    pub max_retry_wait_seconds: Option<u32>,
    pub timeout_seconds: Option<u32>,
}

impl RetrySettings {
    /// Check the settings and add the defaults. None means that store and forward is off.
    pub(crate) fn check(
        self,
        default_timeout_seconds: u32,
        max_reconnect_wait_seconds: u32,
    ) -> Result<Option<StoreAndForward>, String> {
        let on = self.store_and_forward;
        let retry = StoreAndForward {
            max_attempts: setting("max_attempts", self.max_attempts, 20, on)?,
            retry_wait_seconds: setting("retry_wait_seconds", self.retry_wait_seconds, 5, on)?,
            max_retry_wait_seconds: setting(
                "max_retry_wait_seconds",
                self.max_retry_wait_seconds,
                900,
                on,
            )?,
            max_reconnect_wait_seconds,
            timeout_seconds: setting(
                "timeout_seconds",
                self.timeout_seconds,
                default_timeout_seconds,
                on,
            )?,
        };
        if !on {
            return Ok(None);
        }
        if retry.max_retry_wait_seconds < retry.retry_wait_seconds {
            return Err("max_retry_wait_seconds is below retry_wait_seconds".into());
        }
        if retry.max_reconnect_wait_seconds < retry.retry_wait_seconds {
            return Err("max_reconnect_wait_seconds is below retry_wait_seconds".into());
        }
        Ok(Some(retry))
    }
}

/// Check `max_reconnect_wait_seconds` and add its default.
pub(crate) fn max_reconnect_wait(value: Option<u32>, allowed: bool) -> Result<u32, String> {
    setting("max_reconnect_wait_seconds", value, 60, allowed)
}

fn setting(name: &str, value: Option<u32>, default: u32, allowed: bool) -> Result<u32, String> {
    if value.is_some() && !allowed {
        return Err(format!("{name} requires store_and_forward"));
    }
    if value == Some(0) {
        return Err(format!("{name} must be positive"));
    }
    Ok(value.unwrap_or(default))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpConnectionSettings {
    url: String,
    token_file: Option<PathBuf>,
    ca_file: Option<PathBuf>,
    #[serde(default)]
    store_and_forward: bool,
    max_attempts: Option<u32>,
    retry_wait_seconds: Option<u32>,
    max_retry_wait_seconds: Option<u32>,
    max_reconnect_wait_seconds: Option<u32>,
    timeout_seconds: Option<u32>,
}

impl TryFrom<HttpConnectionSettings> for HttpConnectionConfig {
    type Error = String;

    fn try_from(settings: HttpConnectionSettings) -> Result<Self, String> {
        use wamn_authority::connection_authority::{TlsPolicy, parse_http_connection_authority};
        let tls = if settings
            .url
            .split_once("://")
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("http"))
        {
            TlsPolicy::Disabled
        } else {
            TlsPolicy::VerifyAuthority
        };
        let url = parse_http_connection_authority(&settings.url, tls)
            .map_err(|_| "url must be a valid HTTP or HTTPS base URL")?;
        if tls == TlsPolicy::Disabled {
            if settings.token_file.is_some() {
                return Err("token_file requires an HTTPS url".into());
            }
            if settings.store_and_forward {
                return Err("store_and_forward requires an HTTPS url".into());
            }
        }
        if settings.store_and_forward && settings.token_file.is_none() {
            return Err("store_and_forward requires token_file".into());
        }
        let reconnect = max_reconnect_wait(
            settings.max_reconnect_wait_seconds,
            settings.store_and_forward,
        )?;
        let store_and_forward = RetrySettings {
            store_and_forward: settings.store_and_forward,
            max_attempts: settings.max_attempts,
            retry_wait_seconds: settings.retry_wait_seconds,
            max_retry_wait_seconds: settings.max_retry_wait_seconds,
            timeout_seconds: settings.timeout_seconds,
        }
        .check(70, reconnect)?;
        Ok(Self {
            url,
            token_file: settings.token_file.map(Into::into),
            ca_file: settings.ca_file,
            store_and_forward,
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
        let config: Self = toml::from_str(text)
            .map_err(|mut error| {
                // Report the setting without echoing the configuration line.
                error.set_input(None);
                error
            })
            .context("parse the configuration")?;
        let mut ports = std::collections::HashMap::new();
        for (name, connection) in &config.connection {
            if let ConnectionConfig::Serial(serial) = connection
                && let Some(other) = ports.insert(serial.path.as_os_str(), name)
            {
                anyhow::bail!("connection.{name}.path duplicates connection.{other}.path");
            }
        }
        if let Some(device) = &config.device {
            anyhow::ensure!(
                matches!(
                    config.connection.get(&device.connection),
                    Some(ConnectionConfig::Serial(_))
                ),
                "device.connection must name a serial connection: {}",
                device.connection
            );
        }
        Ok(config)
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
        let super::ConnectionConfig::Serial(serial) = &config.connection[&device.connection] else {
            panic!("expected a serial connection")
        };
        assert_eq!(serial.baud, 9600);
        let store: super::StoreConfig = toml::from_str(r#"db="edge.db""#).unwrap();
        assert_eq!(store.max_bytes.get(), 1 << 30);
        assert_eq!(store.when_full, super::WhenFull::RefuseNew);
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
        let super::ConnectionConfig::Http(direct) = &config.connection["test"] else {
            panic!("expected HTTP")
        };
        assert!(direct.store_and_forward.is_none());
        assert!(direct.ca_file.is_none());
        let config =
            EdgeConfig::parse(&format!("{EXAMPLE}{CONNECTION}store_and_forward = true")).unwrap();
        assert_eq!(
            config.connection["test"].store_and_forward(),
            Some(&super::StoreAndForward {
                max_attempts: 20,
                retry_wait_seconds: 5,
                max_retry_wait_seconds: 900,
                max_reconnect_wait_seconds: 60,
                timeout_seconds: 70,
            })
        );
    }

    #[test]
    fn platform_retry_settings_need_store_and_forward_and_supply_defaults() {
        let read = |settings: &str| {
            let platform = "[platform]\nurl='wss://example.test'\ncreds_file='/missing'\n";
            EdgeConfig::parse(&format!("{EXAMPLE}\n{platform}{settings}"))
                .unwrap()
                .platform
                .unwrap()
                .retry()
        };
        assert_eq!(read("").unwrap(), (60, None));
        // The shorter limit of the direct mode has no conflict with a retry default.
        let short = "max_reconnect_wait_seconds = 2\n";
        assert_eq!(read(short).unwrap(), (2, None));
        assert_eq!(
            read("store_and_forward = true").unwrap(),
            (
                60,
                Some(super::StoreAndForward {
                    max_attempts: 20,
                    retry_wait_seconds: 5,
                    max_retry_wait_seconds: 900,
                    max_reconnect_wait_seconds: 60,
                    timeout_seconds: 5,
                })
            )
        );
        let refused = |settings: &str, setting: &str| {
            let message = read(settings).unwrap_err().to_string();
            assert!(
                message.contains(&format!("platform.{setting}")),
                "{message}"
            );
        };
        for name in [
            "max_attempts",
            "retry_wait_seconds",
            "max_retry_wait_seconds",
            "timeout_seconds",
        ] {
            refused(&format!("{name} = 10"), name);
        }
        refused(
            &format!("store_and_forward = true\n{short}"),
            "max_reconnect_wait_seconds",
        );
    }

    #[test]
    fn invalid_connections_name_the_setting() {
        for name in ["missing", "readings"] {
            let text = EXAMPLE.replace(
                "connection = \"scale\"",
                &format!("connection = \"{name}\""),
            );
            let error = EdgeConfig::parse(&text).unwrap_err();
            let message = format!("{error:#}");
            assert!(
                message.contains("device.connection") && message.contains(name),
                "{message}"
            );
        }
        let refused = |text: &str, setting: &str| {
            let error = EdgeConfig::parse(text).unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains(setting), "{message}");
            if !["max_bytes", "max_waiting_frames"].contains(&setting) {
                assert!(message.contains("connection.test"), "{message}");
            }
        };
        refused(
            &EXAMPLE.replace("max_bytes = 1073741824", "max_bytes = 0"),
            "max_bytes",
        );
        refused(
            &EXAMPLE.replace("max_waiting_frames = 1000", "max_waiting_frames = 0"),
            "max_waiting_frames",
        );
        refused(
            &format!("{EXAMPLE}{CONNECTION}store_and_forward='x'"),
            "store_and_forward",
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
        let tcp = format!("{EXAMPLE}\n[connection.test]\ntype='tcp'\n");
        refused(&tcp, "address");
        for address in [
            "printer",
            "256.0.0.1:80",
            ":80",
            "host:0",
            "host:65536",
            "a b:12",
            "::1:90",
            "[bad]:90",
            "http://host:80",
        ] {
            refused(&format!("{tcp}address='{address}'"), "address");
        }
        let tcp = format!("{tcp}address='[::1]:9100'\n");
        refused(&format!("{tcp}max_frame=0"), "max_frame");
        refused(&format!("{tcp}baud=9600"), "baud");
        let serial = "type='serial'\npath='/dev/ttyS1'\nbaud=9600\n";
        let port = format!("{EXAMPLE}\n[connection.test]\n{serial}");
        refused(&port, "max_frame");
        for field in ["path", "baud"] {
            let missing = serial
                .lines()
                .filter(|line| !line.starts_with(field))
                .collect::<Vec<_>>()
                .join("\n");
            refused(
                &format!("{EXAMPLE}\n[connection.test]\n{missing}\nmax_frame=12"),
                field,
            );
        }
        refused(&format!("{port}max_frame=0"), "max_frame");
        refused(&format!("{port}max_frame=12\naddress='host:12'"), "address");
        refused(
            &format!("{port}max_frame=12\n[connection.other]\n{serial}max_frame=16"),
            "path",
        );
        refused(&format!("{EXAMPLE}{CONNECTION}max_frame=1"), "max_frame");
        let direct = CONNECTION.split_once("token_file").unwrap().0;
        let local = direct.replace("https://", "http://");
        refused(
            &format!("{EXAMPLE}{local}token_file = \"/missing\""),
            "token_file",
        );
        refused(
            &format!("{EXAMPLE}{local}store_and_forward = true"),
            "store_and_forward",
        );
        refused(
            &format!("{EXAMPLE}{direct}store_and_forward = true"),
            "token_file",
        );
        refused(
            &format!("{EXAMPLE}{}", CONNECTION.replacen("http", "other", 1)),
            "type",
        );
    }
}
