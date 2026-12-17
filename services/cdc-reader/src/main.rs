//! Run change capture from one mounted JSON configuration.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use clap::Parser;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use wamn_broker::nats::{CA_FILE, PlatformNats};
use wamn_broker::publisher::JetStreamPublisher;
use wamn_cdc_reader::readiness::Probes;
use wamn_cdc_reader::replication::ReplicationSource;
use wamn_cdc_reader::{Reader, StartFailure};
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
    tracing_subscriber::registry()
        .with(filter)
        .with(wamn_log_event::stderr(
            "wamn-cdc-reader",
            wamn_log_event::SERVICE_QUEUE_BYTES,
        ))
        .init();
}

fn default_log_filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::new(
        "info,pg_walstream::connection::native::connection=warn,pg_walstream::connection::libpq=warn",
    )
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing();
    let result = match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error:#}");
            ExitCode::FAILURE
        }
    };
    let _ =
        tokio::task::spawn_blocking(|| wamn_log_event::flush(wamn_log_event::FLUSH_BUDGET)).await;
    result
}

async fn run(cli: Cli) -> anyhow::Result<()> {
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
    let broker = PlatformNats {
        nats_url: settings.nats_url,
        nats_tls_ca: CA_FILE.into(),
        creds: settings.nats_creds,
    };
    let mut reader = Reader::default();
    let Some((source, client)) = reader
        .retry_start(token, &settings.project, async || {
            let source = ReplicationSource::prepare(&settings.database, settings.cdc_name.clone())
                .await
                .map_err(|error| (StartFailure::database(&error), error))?;
            let client = tokio::time::timeout(Duration::from_secs(30), broker.connect())
                .await
                .map_err(|error| (StartFailure::Broker, error.into()))?
                .map_err(|error| (StartFailure::Broker, error))?;
            Ok((Arc::new(source), client))
        })
        .await
    else {
        return Ok(());
    };
    let publisher = JetStreamPublisher::new(client);
    let config = ReaderConfig {
        target: Triple::new(settings.org, settings.env, settings.project),
        stall_threshold: Duration::from_secs(30),
    };
    reader
        .run(&source, &config, &publisher, token, &probes.ready)
        .await
}

#[cfg(test)]
mod tests {
    use tracing::Level;
    use tracing_subscriber::layer::{Layer as _, SubscriberExt as _};

    #[tokio::test(start_paused = true)]
    async fn failed_start_stays_unready_until_shutdown() -> anyhow::Result<()> {
        use super::*;
        use std::sync::atomic::Ordering;

        let target = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
        let mut database =
            wamn_postgres::database::connection_for(&target, &"abcd1234".parse()?, "acme--dev");
        database.credential_root = "/dev/null".into();
        let settings = Settings {
            org: target.org,
            env: target.env,
            project: target.project,
            database,
            cdc_name: "capture".into(),
            nats_url: String::new(),
            nats_creds: PathBuf::new(),
        };
        let probes = Probes::default();
        let token = CancellationToken::new();
        let mut reader = std::pin::pin!(capture(settings, &token, &probes));
        assert!(
            tokio::time::timeout(Duration::from_secs(180), &mut reader)
                .await
                .is_err()
        );
        assert!(!probes.ready.load(Ordering::Relaxed));
        token.cancel();
        reader.await
    }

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
            wamn_log_event::flush(wamn_log_event::FLUSH_BUDGET);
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
