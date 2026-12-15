//! Serve web traffic selected by ingress.
use clap::Parser;
use std::path::PathBuf;

#[derive(Debug, Parser)]
struct Cli {
    #[arg(long)]
    settings: PathBuf,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    wamn_observability::initialize("wamn-edge", tracing::Level::INFO, false)?;
    let cli = Cli::parse();
    let result = wamn_web::serve(&cli.settings).await;
    wamn_observability::flush().await;
    result
}
