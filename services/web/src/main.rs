//! Serve web traffic selected by ingress.
use clap::Parser;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Parser)]
struct Cli {
    #[arg(long)]
    settings: PathBuf,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = if let Err(error) =
        wamn_observability::initialize("wamn-web", tracing::Level::INFO, false)
    {
        eprintln!("{error:#}");
        ExitCode::FAILURE
    } else {
        match wamn_web::serve(&cli.settings).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                tracing::error!("{error:#}");
                ExitCode::FAILURE
            }
        }
    };
    wamn_observability::flush().await;
    result
}
