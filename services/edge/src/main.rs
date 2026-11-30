//! `wamn-edge [--config <path>]`: serve one release bundle until the process
//! is interrupted.
//!
//! `wamn-edge [--config <path>] samples ...` lists and resolves refused samples,
//! while the edge is stopped. `wamn-edge [--config <path>] status` prints the
//! status of the running edge. Without `--config`, `WAMN_EDGE_CONFIG` names the file.

use std::path::PathBuf;

use anyhow::{Context as _, bail};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use wamn_edge::{
    CONFIG_VARIABLE, EdgeConfig, REFUSALS_USAGE, format_status, read_status, run_refusals, serve,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // The edge logs at info level when RUST_LOG is unset.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::builder()
                .with_default_directive(LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .log_internal_errors(false)
        .init();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let usage = || {
        format!(
            "usage: wamn-edge [--config <path>] [status]\n{}",
            REFUSALS_USAGE.as_str()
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
    let config = EdgeConfig::load(&path)?;
    match args.split_first() {
        None => {
            let host = serve(config).await?;
            tokio::signal::ctrl_c().await?;
            host.stop().await
        }
        Some((command, [])) if command == "status" => {
            print!("{}", format_status(&read_status(&config.store.db).await?)?);
            Ok(())
        }
        Some((command, rest)) if command == "samples" => {
            print!("{}", run_refusals(rest, &config.store.db).await?);
            Ok(())
        }
        Some(_) => bail!(usage()),
    }
}
