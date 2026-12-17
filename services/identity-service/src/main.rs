//! Separate identity authority process.

use std::process::ExitCode;

use clap::Parser as _;
use wamn_identity_service::cli::{Cli, run};

fn main() -> ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("identity runtime initialization failed");
    runtime.block_on(async {
        let result = if let Err(error) =
            wamn_observability::initialize("wamn-identity", tracing::Level::INFO, false)
        {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        } else {
            match run(cli).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    tracing::error!("{error}");
                    ExitCode::FAILURE
                }
            }
        };
        wamn_observability::flush().await;
        result
    })
}
