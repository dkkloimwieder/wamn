//! `wamn-edge [--config <path>]` serves one release bundle until SIGINT or SIGTERM.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, bail};
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::{LevelFilter, filter_fn};
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use wamn_edge::{CONFIG_VARIABLE, EdgeConfig, format_status, read_status, serve};

#[tokio::main]
async fn main() -> ExitCode {
    // The edge logs at info level when RUST_LOG is unset.
    tracing_subscriber::registry()
        .with(
            EnvFilter::builder()
                .with_default_directive(LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        // async_nats traces the login. A directive for one of its modules in
        // RUST_LOG is stronger than a directive for the crate.
        .with(filter_fn(|event| !event.target().starts_with("async_nats")))
        .with(wamn_log_event::stderr(
            "wamn-edge",
            wamn_log_event::SERVICE_QUEUE_BYTES,
        ))
        .init();
    let result = match run().await {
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

async fn run() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let usage = || {
        format!(
            "usage: wamn-edge [--config <path>] [status]\n{}",
            wamn_edge::REQUESTS_USAGE
        )
    };
    let path = if args.first().map(String::as_str) == Some("--config") {
        let path = args
            .get(1)
            .filter(|path| !path.is_empty())
            .with_context(usage)?;
        let path = PathBuf::from(path);
        args.drain(..2);
        path
    } else {
        std::env::var_os(CONFIG_VARIABLE)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .with_context(usage)?
    };
    let config = || EdgeConfig::load(&path);
    match args.split_first() {
        None => {
            let mut terminate = signal(SignalKind::terminate()).context("listen for SIGTERM")?;
            let host = serve(config()?).await?;
            let interrupted = tokio::select! {
                result = tokio::signal::ctrl_c() => result.context("listen for SIGINT"),
                _ = terminate.recv() => Ok(()),
            };
            let stopped = host.stop().await;
            interrupted.and(stopped)
        }
        Some((command, [])) if command == "status" => {
            print!(
                "{}",
                format_status(&read_status(&config()?.store.db).await?)?
            );
            Ok(())
        }
        Some((command, args)) if command == "requests" => {
            let command = wamn_edge::Requests::parse(args)?;
            print!("{}", command.run(&config()?.store.db).await?);
            Ok(())
        }
        Some(_) => bail!(usage()),
    }
}
