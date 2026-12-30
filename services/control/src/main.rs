//! Native control and its private operation worker.

use clap::{Parser, Subcommand};
use std::path::Path;
use std::process::ExitCode;
use tracing::Instrument as _;

use wamn_control::{Configuration, SETTINGS_FILE};

use wamn_platform_install::{
    env_install::{self, EnvSqlStep},
    org_install::SQL_CONFIG_PATH,
    provision_org::{self, OrgActivity},
};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Platform,
    #[command(hide = true)]
    Worker,
    /// Install or upgrade the in-cluster system database.
    ProvisionSystem {
        #[arg(long)]
        platform_domain: wamn_registry::platform_domain::PlatformDomain,
        #[arg(long)]
        recovery_archive: Option<String>,
    },
    #[command(hide = true)]
    ProvisionOrg {
        org: wamn_registry::OrgId,
    },
    #[command(hide = true)]
    ProvisionEnv(ProvisionEnv),
    #[command(hide = true)]
    ProvisionEnvWorker(ProvisionEnv),
    #[command(hide = true)]
    ListRolloutEnvs {
        #[arg(long)]
        org: Option<wamn_registry::OrgId>,
        #[arg(long, requires = "org")]
        shutdown_org_active: Option<bool>,
        #[arg(long, requires = "after_env")]
        after_org: Option<wamn_registry::OrgId>,
        #[arg(long, requires = "after_org")]
        after_env: Option<wamn_registry::EnvName>,
    },
    #[command(hide = true)]
    ActivateOrg {
        org: wamn_registry::OrgId,
    },
    #[command(hide = true)]
    DeactivateOrg {
        org: wamn_registry::OrgId,
    },
    #[command(hide = true)]
    InviteOrgOwner {
        org: wamn_registry::OrgId,
        #[arg(long)]
        owner: String,
    },
}

#[derive(clap::Args)]
struct ProvisionEnv {
    org: wamn_registry::OrgId,
    env: wamn_registry::EnvName,
    #[arg(long)]
    prod: bool,
}

impl ProvisionEnv {
    async fn run(&self, database_path: &Path, step: EnvSqlStep) -> anyhow::Result<()> {
        let default_cpu_millicores =
            env_install::read_env_default_cpu_millicores(database_path).await?;
        let database = wamn_postgres::read_connection_config(database_path)
            .await?
            .to_json()?;
        env_install::provision_in_cluster(
            &database,
            &self.org,
            &self.env,
            self.prod,
            default_cpu_millicores,
            step,
        )
        .await
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let cli = Cli::parse();
    let result = if let Err(error) =
        wamn_observability::initialize("wamn-control", tracing::Level::INFO, false)
    {
        eprintln!("{error:#}");
        ExitCode::FAILURE
    } else {
        match run(cli.command).await {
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

async fn run(command: Command) -> anyhow::Result<()> {
    let database_path = Path::new(SQL_CONFIG_PATH);
    match command {
        Command::Platform | Command::Worker => {
            let config = Configuration::read(Path::new(SETTINGS_FILE))?;
            let tracing = wamn_platform_install::worker_job::read_trace_environment()?;
            if matches!(command, Command::Platform) {
                return wamn_control::serve(config, tracing).await;
            }
            let request = std::fs::read_to_string(wamn_kubernetes::job::REQUEST_FILE)?;
            let result = wamn_control::platform::execute(&config, &request, tracing)
                .instrument(tracing::info_span!("control worker"))
                .await?;
            println!("{result}");
            Ok(())
        }
        Command::ProvisionSystem {
            platform_domain,
            recovery_archive,
        } => {
            let request = wamn_platform_install::provision_system::ProvisionSystemRequest {
                database: wamn_postgres::read_connection_config(database_path).await?,
                platform_domain,
                recovery_archive,
            };
            wamn_platform_install::provision_system::provision_system(&request).await
        }
        Command::ProvisionOrg { org } => {
            let database = wamn_postgres::read_connection_config(database_path)
                .await?
                .to_json()?;
            let setup = wamn_kubernetes_client::client::KubernetesApi::in_cluster()
                .map_err(anyhow::Error::from);
            wamn_platform_install::provision_org::provision_org(&database, &org, setup).await
        }
        Command::ProvisionEnv(args) => args.run(database_path, EnvSqlStep::Record).await,
        Command::ProvisionEnvWorker(args) => args.run(database_path, EnvSqlStep::PublishWorker).await,
        Command::ListRolloutEnvs {
            org,
            shutdown_org_active,
            after_org,
            after_env,
        } => {
            let database = wamn_postgres::read_connection_config(database_path)
                .await?
                .to_json()?;
            wamn_platform_install::rollout::list_in_cluster(
                &database,
                org.as_ref(),
                shutdown_org_active,
                after_org.as_ref().zip(after_env.as_ref()),
            )
            .await
        }
        Command::ActivateOrg { org } => {
            let database = wamn_postgres::read_connection_config(database_path)
                .await?
                .to_json()?;
            provision_org::set_activity(&database, &org, OrgActivity::Active).await
        }
        Command::DeactivateOrg { org } => {
            let database = wamn_postgres::read_connection_config(database_path)
                .await?
                .to_json()?;
            provision_org::set_activity(&database, &org, OrgActivity::Inactive).await
        }
        Command::InviteOrgOwner { org, owner } => {
            wamn_control::first_owner::invite(&org, &owner).await
        }
    }
}

#[test]
#[ignore = "requires: bin:helm"]
fn sql_job_passes_the_new_archive_only_for_recovery() -> anyhow::Result<()> {
    use serde_json::json;
    use wamn_test_infrastructure::containers::render_platform_with;

    for (recovery, expected) in [
        (json!(null), None),
        (json!({"archive":"system"}), Some("system-r2")),
    ] {
        let values = json!({"systemDatabase":{"archive":"system-r2", "recovery": recovery}});
        let mut objects = render_platform_with(values, &["templates/system-sql.yaml"])?;
        let args: Vec<String> = serde_json::from_value(
            objects[0]["spec"]["template"]["spec"]["containers"][0]["args"].take(),
        )?;
        let cli = Cli::try_parse_from(std::iter::once("wamn-control".to_owned()).chain(args))?;
        let Command::ProvisionSystem {
            recovery_archive, ..
        } = cli.command
        else {
            anyhow::bail!("unexpected system SQL command");
        };
        assert_eq!(recovery_archive.as_deref(), expected);
    }
    Ok(())
}
