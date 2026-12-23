//! The outbound platform connection. Only the edge initiates traffic.
use std::io::Read as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use async_nats::{ConnectOptions, Event, ServerError};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tracing::dispatcher;

use crate::{connection, pending::timestamp};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    url: String,
    creds_file: PathBuf,
    ca_file: Option<PathBuf>,
    max_reconnect_wait_seconds: Option<u64>,
}

pub(crate) struct Connection {
    url: async_nats::ServerAddr,
    options: ConnectOptions,
}

impl Settings {
    pub(crate) fn prepare(self) -> anyhow::Result<Connection> {
        let authority = self
            .url
            .strip_prefix("wss://")
            .context("platform.url requires wss")?;
        ensure!(
            !authority
                .strip_suffix('/')
                .unwrap_or(authority)
                .contains(['/', '@', '?', '#', '\\'])
                && !authority.chars().any(char::is_whitespace),
            "platform.url requires a wss host and optional port"
        );
        let url = self
            .url
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid platform.url"))?;
        let maximum = self.max_reconnect_wait_seconds.unwrap_or(60);
        ensure!(
            maximum > 0,
            "platform.max_reconnect_wait_seconds must be positive"
        );

        // Check the open file, including on replacement, without blocking on a FIFO.
        let mut file = std::fs::File::options()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
            .open(self.creds_file)
            .context("open platform.creds_file")?;
        let metadata = file.metadata().context("inspect platform.creds_file")?;
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o7777 == 0o600,
            "platform.creds_file must be a regular file with mode 0600"
        );
        let mut creds = String::new();
        file.read_to_string(&mut creds)
            .context("read platform.creds_file")?;
        let roots = connection::roots(self.ca_file.as_deref()).context("platform.ca_file")?;
        ensure!(
            !roots.is_empty(),
            "platform.ca_file or system roots required"
        );
        let options = ConnectOptions::new()
            .credentials(&creds)
            .map_err(|_| anyhow::anyhow!("invalid platform.creds_file"))?
            .tls_client_config(connection::client_tls(roots)?)
            .ignore_discovered_servers()
            .ping_interval(Duration::from_secs(20))
            .retry_on_initial_connect()
            .max_reconnects(None)
            .reconnect_delay_callback(move |attempt| delay(attempt, maximum));
        Ok(Connection { url, options })
    }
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

impl Connection {
    pub(crate) fn start(
        self,
        mut stopped: watch::Receiver<bool>,
    ) -> (watch::Receiver<State>, tokio::task::JoinHandle<()>) {
        let (state, status) = watch::channel(State::default());
        let logs = dispatcher::get_default(Clone::clone);
        // async-nats spawns detached retries that outlive a dropped client and
        // traces raw server replies. Isolate both until the edge stops.
        let task = tokio::task::spawn_blocking(move || {
            let _quiet = dispatcher::set_default(&dispatcher::Dispatch::none());
            let (tx, mut events) = mpsc::channel(16);
            let options = self.options.event_callback(move |event| {
                let tx = tx.clone();
                async move {
                    let _ = tx.send(event).await;
                }
            });
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                dispatcher::with_default(&logs, || {
                    down(&state, "cannot start platform runtime".into());
                });
                return;
            };
            runtime.block_on(async {
                let Ok(_client) = options.connect(self.url).await else {
                    dispatcher::with_default(&logs, || down(&state, "invalid platform.url".into()));
                    return;
                };
                tokio::select! {
                    _ = stopped.wait_for(|done| *done) => {},
                    () = monitor(&state, &mut events, &logs) => {},
                }
            });
            // A name lookup can hang. The edge stop does not wait for it.
            runtime.shutdown_background();
        });
        (status, task)
    }
}

async fn monitor(
    state: &watch::Sender<State>,
    events: &mut mpsc::Receiver<Event>,
    logs: &dispatcher::Dispatch,
) {
    let mut cause = None;
    let mut disconnected = false;
    loop {
        // Disconnected has no cause. Give the next event a short chance to
        // supply one, even when the next dial hangs.
        let event = tokio::select! {
            event = events.recv() => event,
            () = tokio::time::sleep(Duration::from_millis(250)), if disconnected => None,
        };
        let _log = dispatcher::set_default(logs);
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
mod tests {
    use super::*;
    use std::fs::Permissions;

    fn settings(path: PathBuf) -> Settings {
        Settings {
            url: "wss://example.org".into(),
            creds_file: path,
            ca_file: None,
            max_reconnect_wait_seconds: None,
        }
    }

    #[test]
    fn only_a_secure_websocket_authority_is_accepted() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let key = nkeys::KeyPair::new_user();
        let creds = wamn_identity::nats::credentials("test", &key).unwrap();
        std::fs::write(file.path(), creds.as_bytes()).unwrap();
        let mut valid = settings(file.path().into());
        assert!(valid.clone().prepare().is_ok());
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
            assert!(invalid.prepare().is_err());
        }
        valid.max_reconnect_wait_seconds = Some(0);
        assert!(valid.clone().prepare().is_err());
        valid.max_reconnect_wait_seconds = None;
        valid.ca_file = Some(file.path().join("missing"));
        assert!(valid.clone().prepare().is_err());
        valid.ca_file = None;
        file.as_file()
            .set_permissions(Permissions::from_mode(0o640))
            .unwrap();
        assert!(valid.prepare().is_err());
    }

    #[test]
    fn credentials_must_exist_and_be_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(settings(dir.path().into()).prepare().is_err());
        assert!(settings(dir.path().join("missing")).prepare().is_err());
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(settings(file.path().into()).prepare().is_err());
    }

    #[test]
    fn first_dial_is_immediate_then_waits_double_to_the_limit() {
        assert_eq!(
            [1, 2, 3, 4, 5, usize::MAX].map(|n| delay(n, 7).as_secs()),
            [0, 1, 2, 4, 7, 7]
        );
    }
}
