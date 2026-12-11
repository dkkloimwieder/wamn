//! Run change capture from one mounted JSON configuration.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use clap::Parser;
use tokio_util::sync::CancellationToken;
use wamn_broker::nats::{CA_FILE, PlatformNats};
use wamn_broker::publisher::JetStreamPublisher;
use wamn_cdc_reader::readiness::Probes;
use wamn_cdc_reader::replication::ReplicationSource;
use wamn_event::reader::ReaderConfig;
use wamn_registry::Triple;

#[derive(Parser)]
#[command(name = "wamn-cdc-reader", version, about)]
struct Cli {
    /// Mounted reader settings as JSON.
    #[arg(long)]
    settings: PathBuf,
    /// HTTP probe port.
    #[arg(long)]
    probe_port: u16,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    org: wamn_registry::OrgId,
    project: wamn_registry::ProjectId,
    env: wamn_registry::EnvName,
    database: wamn_postgres::database::ConnectionConfig,
    cdc_name: String,
    nats_url: String,
    nats_creds: PathBuf,
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| default_log_filter());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .log_internal_errors(false)
        .init();
}

fn default_log_filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::new(
        "info,pg_walstream::connection::native::connection=warn,pg_walstream::connection::libpq=warn",
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    init_tracing();
    // As wash_runtime::init_crypto does for the host. An earlier install
    // leaves its provider in place.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let bytes = std::fs::read(&cli.settings)
        .with_context(|| format!("read reader settings {}", cli.settings.display()))?;
    let settings: Settings = serde_json::from_slice(&bytes).context("decode reader settings")?;
    let token = CancellationToken::new();
    let signalled = token.clone();
    // The process can run as PID 1, which needs a signal handler.
    tokio::spawn(async move {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        signalled.cancel();
    });

    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], cli.probe_port)))
        .await
        .context("bind the CDC probe port")?;
    let probes = Arc::new(Probes::default());
    tokio::select! {
        result = wamn_cdc_reader::readiness::serve(listener, Arc::clone(&probes)) => match result {},
        result = capture(settings, &token, &probes) => result,
    }
}

async fn capture(
    settings: Settings,
    token: &CancellationToken,
    probes: &Probes,
) -> anyhow::Result<()> {
    let stream = wamn_registry::name::stream_name(&settings.org, &settings.project, &settings.env);
    let source = tokio::select! {
        biased;
        () = token.cancelled() => return Ok(()),
        result = ReplicationSource::prepare(&settings.database, settings.cdc_name) => Arc::new(result?),
    };
    probes.track(&source);
    let broker = PlatformNats {
        nats_url: settings.nats_url,
        nats_tls_ca: CA_FILE.into(),
        creds: settings.nats_creds,
    };
    let client = tokio::time::timeout(Duration::from_secs(30), broker.connect())
        .await
        .context("connect to the CDC broker before the deadline")??;
    let publisher = JetStreamPublisher::new(client, stream);
    let config = ReaderConfig {
        target: Triple::new(settings.org, settings.env, settings.project),
        stall_threshold: Duration::from_secs(30),
    };
    wamn_cdc_reader::run(&source, &config, &publisher, token, &probes.session_open).await
}

#[cfg(test)]
mod tests {
    use tracing::Level;
    use tracing_subscriber::layer::{Layer as _, SubscriberExt as _};

    #[test]
    fn default_log_filter_suppresses_standby_status_at_info() {
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_filter(super::default_log_filter()));
        tracing::subscriber::with_default(subscriber, || {
            assert!(
                !tracing::event_enabled!(target: "pg_walstream::connection::native::connection", Level::INFO)
            );
            assert!(
                !tracing::event_enabled!(target: "pg_walstream::connection::libpq", Level::INFO)
            );
            assert!(
                tracing::event_enabled!(target: "pg_walstream::connection::native::connection", Level::WARN)
            );
            assert!(tracing::event_enabled!(target: "wamn::event_reader", Level::INFO));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn logging_survives_output_failure() {
        use std::fs::OpenOptions;
        use std::process::Command;

        const CHILD: &str = "WAMN_CDC_READER_LOG_FAILURE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            super::init_tracing();
            tracing::info!("the failed log write must not panic");
            return;
        }

        // /dev/full fails both the event write and any internal diagnostic.
        // A subprocess keeps the failing stderr away from the test runner.
        let stderr = OpenOptions::new().write(true).open("/dev/full").unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::logging_survives_output_failure",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("RUST_LOG", "info")
            .stderr(stderr)
            .output()
            .expect("run the logging test with failing stderr");
        assert!(
            output.status.success(),
            "logging subprocess failed: {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
