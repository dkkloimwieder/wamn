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
    let cli = Cli::parse();
    let result = async {
        wamn_observability::initialize("wamn-web", tracing::Level::INFO, false)?;
        wamn_web::serve(&cli.settings).await
    }
    .await;
    wamn_observability::flush().await;
    result
}
