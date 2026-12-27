//! The outbound platform connection. Only the edge initiates traffic.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use async_nats::{ConnectOptions, Event, ServerError};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use wamn_event::DeviceCoordinate;

use crate::config::{RetrySettings, StoreAndForward, TargetConfig, max_reconnect_wait};
use crate::connection;
use crate::pending::{Pending, timestamp};
use crate::topic::{Publisher, StoredTopics};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    role: Option<String>,
    url: String,
    creds_file: PathBuf,
    ca_file: Option<PathBuf>,
    #[serde(default)]
    store_and_forward: bool,
    max_attempts: Option<u32>,
    retry_wait_seconds: Option<u32>,
    max_retry_wait_seconds: Option<u32>,
    max_reconnect_wait_seconds: Option<u32>,
    timeout_seconds: Option<u32>,
}

pub(crate) struct Connection {
    url: async_nats::ServerAddr,
    options: ConnectOptions,
    /// The device that the login belongs to.
    device: DeviceCoordinate,
    role: Option<String>,
    store_and_forward: Option<StoreAndForward>,
}

/// The client, which dials in the background and never stops retrying.
pub(crate) struct Connected {
    client: async_nats::Client,
    events: mpsc::Receiver<Event>,
    device: DeviceCoordinate,
    role: Option<String>,
    store_and_forward: Option<StoreAndForward>,
}

impl Settings {
    /// The longest wait between two dials, and how to save topic messages.
    pub(crate) fn retry(&self) -> anyhow::Result<(u32, Option<StoreAndForward>)> {
        max_reconnect_wait(self.max_reconnect_wait_seconds, true)
            .and_then(|reconnect| {
                let topics = RetrySettings {
                    store_and_forward: self.store_and_forward,
                    max_attempts: self.max_attempts,
                    retry_wait_seconds: self.retry_wait_seconds,
                    max_retry_wait_seconds: self.max_retry_wait_seconds,
                    timeout_seconds: self.timeout_seconds,
                }
                .check(5, reconnect)?;
                Ok((reconnect, topics))
            })
            .map_err(|error| anyhow::anyhow!("platform.{error}"))
    }

    pub(crate) fn prepare(self, target: &TargetConfig) -> anyhow::Result<Connection> {
        let url = url::Url::parse(&self.url).context("invalid platform.url")?;
        ensure!(
            url.scheme() == "wss"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none(),
            "platform.url requires a wss host and optional port"
        );
        let url = async_nats::ServerAddr::from_url(url).context("invalid platform.url")?;
        let (maximum, store_and_forward) = self.retry()?;

        let creds = connection::read_private_file(&self.creds_file, u64::MAX)
            .context("platform.creds_file")?;
        let roots = connection::roots(self.ca_file.as_deref()).context("platform.ca_file")?;
        ensure!(
            !roots.is_empty(),
            "platform.ca_file or system roots required"
        );
        if let Some(role) = &self.role {
            ensure!(
                role.parse::<wamn_role::RoleName>()
                    .is_ok_and(|parsed| parsed.as_str() == role),
                "invalid platform.role"
            );
        }
        let device = login_device(&creds).with_context(|| {
            format!(
                "platform.creds_file {} is not a current device login, run \"wamn edge-device create\" again",
                self.creds_file.display()
            )
        })?;
        ensure!(
            device.org == target.org
                && device.env == target.env
                && device.project == target.project,
            "platform login (org {}, environment {}, project {}) differs from [target] (org {}, environment {}, project {})",
            device.org,
            device.env,
            device.project,
            target.org,
            target.env,
            target.project
        );
        let options = ConnectOptions::new().subscription_capacity(64);
        let options = wamn_broker::nats::user_options(options, &creds)
            .map_err(|_| {
                anyhow::anyhow!("invalid platform.creds_file {}", self.creds_file.display())
            })?
            .tls_client_config(connection::client_tls(roots)?)
            .ignore_discovered_servers()
            .ping_interval(Duration::from_secs(20))
            .retry_on_initial_connect()
            .max_reconnects(None)
            .reconnect_delay_callback(move |attempt| delay(attempt, maximum.into()));
        Ok(Connection {
            url,
            options,
            device,
            role: self.role,
            store_and_forward,
        })
    }
}

/// The claims of a user JWT that name its device.
#[derive(Deserialize)]
struct Claims {
    sub: String,
    nats: Permissions,
}

#[derive(Deserialize)]
struct Permissions {
    #[serde(rename = "pub")]
    publish: Allowed,
    #[serde(rename = "sub")]
    subscribe: Allowed,
}

#[derive(Deserialize)]
struct Allowed {
    allow: Vec<String>,
}

/// Read the device of a login that identity signs today. Each other login gives None.
// The server verifies the signature and enforces these permissions at login.
fn login_device(creds: &str) -> Option<DeviceCoordinate> {
    let jwt = creds
        .split_once("-----BEGIN NATS USER JWT-----")?
        .1
        .trim_start()
        .lines()
        .next()?;
    let bytes = URL_SAFE_NO_PAD.decode(jwt.split('.').nth(1)?).ok()?;
    let Claims { sub, nats } = serde_json::from_slice(&bytes).ok()?;
    let [topics] = nats.publish.allow.as_slice() else {
        return None;
    };
    let device = wamn_event::parse_device_topic_filter(topics)?;
    let inbox = format!("{}.>", wamn_registry::name::nats_user_inbox(&sub));
    (nats.subscribe.allow == [call_subject(&device), inbox]).then_some(device)
}

fn call_subject(device: &DeviceCoordinate) -> String {
    wamn_registry::name::edge_device_subject(
        &device.org,
        &device.project,
        &device.env,
        device.device.as_str(),
    )
}

// async-nats calls this before even the first dial, and resets on success.
fn delay(attempt: usize, maximum: u64) -> Duration {
    if attempt <= 1 {
        return Duration::ZERO;
    }
    Duration::from_secs((1u64 << (attempt - 2).min(63)).min(maximum))
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct State {
    up: bool,
    last_success: Option<String>,
    last_error: Option<String>,
}

/// Wait until the client connects after this call.
pub(crate) fn next_connect(state: &watch::Receiver<State>) -> impl Future<Output = ()> + use<> {
    let mut state = state.clone();
    // `up` can still show a connection that is already lost, so compare the connect time.
    let before = state.borrow().last_success.clone();
    async move {
        let connected = state.wait_for(|now| now.up && now.last_success != before);
        if connected.await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

impl Connection {
    /// How to save topic messages. None means that the edge sends them directly.
    pub(crate) fn store_and_forward(&self) -> Option<&StoreAndForward> {
        self.store_and_forward.as_ref()
    }

    pub(crate) fn role(&self) -> Option<&str> {
        self.role.as_deref()
    }

    /// Create the client. This does not wait for the server.
    pub(crate) async fn connect(self) -> anyhow::Result<Connected> {
        let (tx, events) = mpsc::channel(16);
        let options = self.options.event_callback(move |event| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(event).await;
            }
        });
        Ok(Connected {
            client: options
                .connect(self.url)
                .await
                .context("invalid platform.url")?,
            events,
            device: self.device,
            role: self.role,
            store_and_forward: self.store_and_forward,
        })
    }
}

impl Connected {
    pub(crate) fn publisher(&self) -> Publisher {
        Publisher::new(self.client.clone(), self.device.clone())
    }

    /// Run until `stopped`. The client stays open until `device_ended` ends, so that the last
    /// device call can publish.
    pub(crate) fn start(
        self,
        mut stopped: watch::Receiver<bool>,
        device_ended: oneshot::Receiver<()>,
        operation: Arc<crate::operation::EdgeOperation>,
        pending: Arc<Pending>,
    ) -> (watch::Receiver<State>, tokio::task::JoinHandle<()>) {
        let (state, status) = watch::channel(State::default());
        let topics = StoredTopics::new(self.publisher(), status.clone());
        let task = tokio::spawn(async move {
            let Self {
                client,
                mut events,
                device,
                role,
                store_and_forward,
            } = self;
            let calls = if let Some(role) = role {
                let subject = call_subject(&device);
                let Ok(subscription) = client.queue_subscribe(subject, "wamn-edge".into()).await
                else {
                    down(&state, "subscription failed".into());
                    return;
                };
                Some(tokio::spawn(crate::calls::listen(
                    client.clone(),
                    subscription,
                    operation,
                    role,
                    stopped.clone(),
                )))
            } else {
                None
            };
            let send_stored = async {
                match &store_and_forward {
                    Some(retry) => pending.run(None, &topics, retry).await,
                    None => std::future::pending().await,
                }
            };
            // The stop interrupts a send of a stored message. Its row stays.
            tokio::select! {
                _ = stopped.wait_for(|done| *done) => {},
                () = monitor(&state, &mut events) => {},
                () = send_stored => {},
            }
            let flush_replies = calls.is_some();
            let remaining = match calls {
                Some(calls) => calls.await.unwrap_or_default(),
                None => crate::calls::SHUTDOWN_TIMEOUT,
            };
            // An error means that the host is gone.
            let _ = device_ended.await;
            let _ = tokio::time::timeout(remaining, async {
                if flush_replies {
                    let _ = client.flush().await;
                }
                let _ = client.drain().await;
            })
            .await;
        });
        (status, task)
    }
}

async fn monitor(state: &watch::Sender<State>, events: &mut mpsc::Receiver<Event>) {
    let mut cause = None;
    let mut disconnected = false;
    loop {
        // Disconnected has no cause. Give the next event a short chance to
        // supply one, even when the next dial hangs.
        let event = tokio::select! {
            event = events.recv() => event,
            () = tokio::time::sleep(Duration::from_millis(250)), if disconnected => None,
        };
        if disconnected && !matches!(event, Some(Event::ServerError(_) | Event::ClientError(_))) {
            down(state, "connection lost".into());
        }
        disconnected = false;
        match event {
            Some(Event::Connected) => {
                cause = None;
                state.send_modify(|s| {
                    s.up = true;
                    s.last_success = Some(timestamp(chrono::Utc::now()));
                    s.last_error = None;
                });
                tracing::info!("platform connected");
            }
            Some(Event::ServerError(error)) => {
                // Other carries arbitrary server text.
                let reason = match error {
                    ServerError::Other(_) => "server error".to_owned(),
                    _ => error.to_string(),
                };
                if state.borrow().up {
                    cause = Some(reason);
                } else {
                    down(state, reason);
                }
            }
            // In 0.49.1 ClientError::Other is the display of a
            // ConnectErrorKind, never its source or server text.
            Some(Event::ClientError(error)) => down(state, error.to_string()),
            Some(Event::Disconnected) if state.borrow().up => {
                if let Some(reason) = cause.take() {
                    down(state, reason);
                } else {
                    state.send_modify(|s| s.up = false);
                    disconnected = true;
                }
            }
            None if events.is_closed() => break,
            _ => {}
        }
    }
}

fn down(state: &watch::Sender<State>, reason: String) {
    state.send_modify(|s| {
        if s.up || s.last_error.is_none() {
            tracing::warn!(%reason, "platform disconnected");
        }
        s.up = false;
        s.last_error = Some(reason);
    });
}

#[cfg(test)]
#[path = "../tests/support/login.rs"]
mod login;

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt as _;
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt as _;

    fn target() -> TargetConfig {
        TargetConfig {
            org: "org-a".parse().unwrap(),
            env: "edge".parse().unwrap(),
            project: "plant".parse().unwrap(),
        }
    }

    #[test]
    fn an_old_login_is_refused_with_the_command_that_replaces_it() {
        let key = nkeys::KeyPair::new_user();
        let claims = serde_json::json!({
            "sub": key.public_key(),
            "nats": {"pub": {"deny": [">"]}, "sub": {"allow": [login::SUBJECT]}},
        });
        let jwt = format!(
            "header.{}.signature",
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        let creds = wamn_identity::nats::credentials(&jwt, &key).unwrap();
        std::fs::write(file.path(), creds.as_bytes()).unwrap();
        let mut settings = settings(file.path().into());
        for role in [None, Some("operator".into())] {
            settings.role = role;
            let error = settings.clone().prepare(&target()).err().unwrap();
            assert!(
                error
                    .to_string()
                    .contains("run \"wamn edge-device create\" again")
            );
        }
    }

    #[test]
    fn the_login_must_belong_to_the_target_environment() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        login::operator(file.as_file_mut()).unwrap();
        let settings = settings(file.path().into());
        let mut target = target();
        let connection = settings.clone().prepare(&target).unwrap();
        assert_eq!(connection.device.device.as_str(), "scale");
        target.env = "staging".parse().unwrap();
        let error = settings.prepare(&target).err().unwrap().to_string();
        assert!(error.contains("edge") && error.contains("staging"));
    }

    fn settings(path: PathBuf) -> Settings {
        Settings {
            role: None,
            url: "wss://example.org".into(),
            creds_file: path,
            ca_file: None,
            store_and_forward: false,
            max_attempts: None,
            retry_wait_seconds: None,
            max_retry_wait_seconds: None,
            max_reconnect_wait_seconds: None,
            timeout_seconds: None,
        }
    }

    #[test]
    fn only_a_secure_websocket_authority_is_accepted() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        login::operator(file.as_file_mut()).unwrap();
        let mut valid = settings(file.path().into());
        assert!(valid.clone().prepare(&target()).is_ok());
        for url in [
            "ws://host",
            "https://host",
            "wss://",
            "wss://user@host",
            "wss://:password@host",
            "wss://host/path",
            "wss://host?q",
            "wss://host#fragment",
        ] {
            let mut invalid = valid.clone();
            invalid.url = url.into();
            assert!(invalid.prepare(&target()).is_err());
        }
        valid.max_reconnect_wait_seconds = Some(0);
        assert!(valid.clone().prepare(&target()).is_err());
        valid.max_reconnect_wait_seconds = None;
        valid.ca_file = Some(file.path().join("missing"));
        assert!(valid.clone().prepare(&target()).is_err());
        valid.ca_file = None;
        for (mode, accepted) in [(0o400, true), (0o640, false), (0o604, false)] {
            file.as_file()
                .set_permissions(Permissions::from_mode(mode))
                .unwrap();
            assert_eq!(
                valid.clone().prepare(&target()).is_ok(),
                accepted,
                "mode {mode:o}"
            );
        }
    }

    #[test]
    fn credentials_must_exist_and_be_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(settings(dir.path().into()).prepare(&target()).is_err());
        assert!(
            settings(dir.path().join("missing"))
                .prepare(&target())
                .is_err()
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(settings(file.path().into()).prepare(&target()).is_err());
    }

    #[test]
    fn only_a_connect_after_the_call_ends_the_wait() {
        let connect = |time: &str| State {
            up: true,
            last_success: Some(time.into()),
            last_error: None,
        };
        // `up` is still true for a connection that is lost.
        let (sender, state) = watch::channel(connect("first"));
        assert!(next_connect(&state).now_or_never().is_none());
        let next = next_connect(&state);
        sender.send_modify(|state| state.up = false);
        sender.send_replace(connect("second"));
        assert!(next.now_or_never().is_some());
    }

    #[test]
    fn first_dial_is_immediate_then_waits_double_to_the_limit() {
        assert_eq!(
            [1, 2, 3, 4, 5, usize::MAX].map(|n| delay(n, 7).as_secs()),
            [0, 1, 2, 4, 7, 7]
        );
    }
}
