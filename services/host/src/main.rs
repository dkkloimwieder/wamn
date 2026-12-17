//! wamn-host: the production host binary.
//!
//! `host` runs workloads and serves HTTP.
//! The runtime-operator controls ClusterHost over NATS. Identity and CDC
//! remain separate services.
//!

use std::process::ExitCode;
use std::str::FromStr as _;

use clap::{Parser, Subcommand};

mod host;

#[derive(Parser)]
#[command(name = "wamn-host", version, about)]
struct Cli {
    /// Log level (the chart passes this before the subcommand)
    #[arg(long = "log-level", global = true, default_value = "info")]
    log_level: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the operator-managed wasmCloud host.
    Host(Box<host::HostArgs>),
}

#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    wash_runtime::init_crypto();

    let cli = Cli::parse();
    // wash-runtime builds its log filter from RUST_LOG, else from the level,
    // and then quiets `async_nats` to error. The more specific directive keeps
    // the cause of each failed NATS attempt, which async-nats logs at debug.
    // A RUST_LOG that the deployment sets takes precedence.
    let log_filter = format!("{},async_nats::connector=debug", cli.log_level);
    // wash-runtime reads residency settings from the process environment.
    // Keep the defaults used by deployed hosts when launching outside Helm, too.
    for (key, default) in [
        ("RUST_LOG", log_filter.as_str()),
        ("WASMTIME_POOLING_LINEAR_MEMORY_KEEP_RESIDENT", "65536"),
        ("WASMTIME_POOLING_TABLE_KEEP_RESIDENT", "4096"),
        ("WASMTIME_POOLING_ASYNC_STACK_KEEP_RESIDENT", "8192"),
    ] {
        if std::env::var_os(key).is_none() {
            // SAFETY: no other thread exists yet; the runtime starts below.
            #[expect(
                unsafe_code,
                reason = "No other thread exists yet because the runtime starts below."
            )]
            unsafe {
                std::env::set_var(key, default);
            }
        }
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .event_interval(1)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("{error:#}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async_main(cli)).unwrap_or_else(|error| {
        eprintln!("{error:#}");
        ExitCode::FAILURE
    });
    runtime.shutdown_timeout(wamn_engine::lifecycle::RUNTIME_SHUTDOWN_BUDGET);
    wamn_observability::flush_logs();
    result
}

async fn async_main(cli: Cli) -> anyhow::Result<ExitCode> {
    let level = tracing::Level::from_str(&cli.log_level)
        .map_err(|_| anyhow::anyhow!("invalid log level: {}", cli.log_level))?;
    // OTel exporters activate when OTEL_* env vars are present.
    wamn_observability::initialize("wamn-host", level, true)?;

    let result = match cli.command {
        Command::Host(args) => Box::pin(host::run(*args)).await,
    };

    Ok(match wamn_engine::lifecycle::finish(result).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error:#}");
            ExitCode::FAILURE
        }
    })
}
