//! Product command-line client for the local development loop.

use std::path::PathBuf;

use anyhow::Context as _;
use clap::{Parser, Subcommand};
use wamn_oci::package_artifact::REGISTRY_AUTH_FILE_ENV;

#[derive(Debug, Parser)]
#[command(name = "wamn", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(subcommand)]
    Env(wamn_cli::env_requests::Command),
    RevokePat(wamn_cli::env_requests::RevokePat),
    RecoverCaptureGap(wamn_cli::provisioning_verbs::RecoverCaptureGapArgs),
    CloseCaptureGap(wamn_cli::provisioning_verbs::CloseCaptureGapArgs),
    GrantProjectEnvMembership(wamn_cli::identity_verbs::ProjectEnvMembershipArgs),
    RevokeProjectEnvMembership(wamn_cli::identity_verbs::ProjectEnvMembershipArgs),
    #[command(flatten)]
    Role(wamn_cli::role_verbs::RoleCommand),
    /// Create an API service and save its private PAT.
    CreateApiService(wamn_cli::identity_verbs::ApiServiceArgs),
    /// Manage connections through control routes.
    Connection(wamn_cli::component_verbs::ConnectionArgs),
    /// Manage project external systems.
    ExternalSystem(wamn_cli::component_verbs::ExternalSystemArgs),
    /// Read published integration types.
    IntegrationType(wamn_cli::component_verbs::IntegrationTypeArgs),
    /// Manage workflows through authenticated routes.
    #[command(subcommand)]
    Workflow(wamn_cli::workflow_verbs::WorkflowCommand),
    /// Build source or select published bytes, then deploy one application release.
    Deploy(wamn_cli::app_verbs::DeployArgs),
    /// Restore an earlier application's content revision without reversing SQL.
    Rollback(wamn_cli::app_verbs::RollbackArgs),
    /// Show authored selections and observed application state.
    Status(wamn_cli::app_verbs::StatusArgs),
    /// Inspect or apply application SQL independently of serving code.
    #[command(subcommand)]
    Schema(wamn_cli::schema_verbs::SchemaCommand),
    /// Install or upgrade the shared Kubernetes platform.
    #[command(subcommand)]
    Platform(wamn_cli::platform_verbs::ProductPlatformCommand),
    /// Manage organizations.
    #[command(subcommand)]
    Org(OrgCommand),
    /// Build packages: generate every output from wamn.k into target/wamn.
    Build(wamn_cli::build_verbs::BuildArgs),
    /// Publish existing source build output without rebuilding.
    Publish(wamn_cli::package_verbs::PublishArgs),
    /// Copy a generated default into application source.
    Eject(wamn_cli::build_verbs::EjectArgs),
    /// Build and publish WebAssembly integration artifacts.
    Integration(wamn_cli::integration_verbs::IntegrationArgs),
    /// Watch source and deploy through the development platform.
    #[cfg(target_os = "linux")]
    Dev(wamn_cli::dev::command::DevCommandArgs),
    /// Build, push, or upload a web client.
    #[cfg(target_os = "linux")]
    Web(wamn_cli::web::WebArgs),
    /// Print layer 0, the canonical wamn.json, of a pushed package artifact.
    Inspect(wamn_cli::artifact_verbs::InspectArgs),
    /// Print where layer 0 of two pushed package artifacts differs.
    Diff(wamn_cli::artifact_verbs::DiffArgs),
}

#[derive(Debug, Subcommand)]
enum OrgCommand {
    /// Refuse new commands and logins for an org.
    Deactivate { org: wamn_registry::OrgId },
    /// Restore admission for an org.
    Activate { org: wamn_registry::OrgId },
    /// Install an org and invite its first owner using the active kubeconfig.
    Create {
        org: wamn_registry::OrgId,
        #[arg(long)]
        owner: String,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // As wash_runtime::init_crypto does for the host. An earlier install
    // leaves its provider in place.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    if std::env::var_os("RUST_LOG").is_some() {
        let filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .context("read the development diagnostics filter")?;
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .log_internal_errors(false)
            .init();
    }
    let command = Cli::parse().command;
    let registry_auth_file = std::env::var_os(REGISTRY_AUTH_FILE_ENV)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    match command {
        Command::Env(command) => {
            wamn_cli::env_requests::run(command, registry_auth_file.as_deref()).await
        }
        Command::RevokePat(args) => wamn_cli::env_requests::revoke_pat(args).await,
        Command::RecoverCaptureGap(args) => {
            wamn_cli::provisioning_verbs::recover_capture_gap(args).await
        }
        Command::CloseCaptureGap(args) => {
            wamn_cli::provisioning_verbs::close_capture_gap(args).await
        }

        Command::GrantProjectEnvMembership(args) => wamn_cli::identity_verbs::grant(args).await,
        Command::RevokeProjectEnvMembership(args) => wamn_cli::identity_verbs::revoke(args).await,
        Command::Role(command) => wamn_cli::role_verbs::run(command).await,

        Command::CreateApiService(args) => wamn_cli::identity_verbs::create_api_service(args).await,
        Command::Connection(args) => wamn_cli::component_verbs::connection(args).await,
        Command::ExternalSystem(args) => wamn_cli::component_verbs::external_system(args).await,
        Command::IntegrationType(args) => wamn_cli::component_verbs::integration_type(args).await,
        Command::Workflow(command) => wamn_cli::workflow_verbs::run(command).await,
        Command::Deploy(args) => wamn_cli::app_verbs::deploy(args, registry_auth_file).await,
        Command::Rollback(args) => wamn_cli::app_verbs::rollback(args).await,
        Command::Status(args) => wamn_cli::app_verbs::status(args).await,
        Command::Schema(command) => wamn_cli::schema_verbs::run(command).await,
        Command::Platform(command) => {
            wamn_cli::platform_verbs::run_product(command, registry_auth_file.as_deref()).await
        }
        Command::Org(OrgCommand::Deactivate { org }) => {
            use wamn_platform_install::{org_install::OrgInstaller, provision_org::OrgActivity};
            OrgInstaller::set_activity(&org, OrgActivity::Inactive).await
        }
        Command::Org(OrgCommand::Activate { org }) => {
            use wamn_platform_install::{org_install::OrgInstaller, provision_org::OrgActivity};
            OrgInstaller::set_activity(&org, OrgActivity::Active).await
        }
        Command::Org(OrgCommand::Create { org, owner }) => {
            let installer = wamn_platform_install::org_install::OrgInstaller::developer().await?;
            wamn_platform_install::org::create(
                &org,
                &owner,
                &installer,
                registry_auth_file.as_deref(),
            )
            .await
        }
        Command::Eject(args) => wamn_cli::build_verbs::eject(args),
        Command::Build(args) => wamn_cli::build_verbs::run(args).await,
        Command::Publish(args) => wamn_cli::package_verbs::publish(args, registry_auth_file).await,
        Command::Integration(args) => {
            wamn_cli::integration_verbs::run(args, registry_auth_file).await
        }
        #[cfg(target_os = "linux")]
        Command::Web(args) => wamn_cli::web::run(args, registry_auth_file).await,
        Command::Inspect(args) => wamn_cli::artifact_verbs::inspect(args, registry_auth_file).await,
        Command::Diff(args) => wamn_cli::artifact_verbs::diff(args, registry_auth_file).await,
        #[cfg(target_os = "linux")]
        Command::Dev(args) => wamn_cli::dev::command::run(args, registry_auth_file).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_create_accepts_an_org_and_env_with_an_optional_prod_flag() {
        use wamn_cli::env_requests::Command as EnvCommand;

        for (prod, flag) in [(false, None), (true, Some("--prod"))] {
            let args = ["wamn", "env", "create", "acme/dev"]
                .into_iter()
                .chain(flag);
            let command = Cli::try_parse_from(args).unwrap();
            assert!(matches!(
                command.command,
                Command::Env(EnvCommand::Create { prod: choice, .. }) if choice == prod
            ));
        }
        for coordinate in ["acme", "acme/dev/billing", "acme/", "/dev", "acme/DEV"] {
            assert!(Cli::try_parse_from(["wamn", "env", "create", coordinate]).is_err());
        }
    }

    #[test]
    fn source_publication_refuses_a_caller_supplied_publisher() {
        let arguments = [
            "wamn",
            "deploy",
            "apps/orders",
            "--app",
            "orders",
            "--env",
            "env.yaml",
        ];
        assert!(Cli::try_parse_from(arguments).is_ok());
        let impersonated = arguments
            .into_iter()
            .chain(["--verified-publisher-principal", "another-user"]);
        assert_eq!(
            Cli::try_parse_from(impersonated).unwrap_err().kind(),
            clap::error::ErrorKind::UnknownArgument
        );
    }

    #[test]
    fn schema_selection_is_independent_of_code_selection() {
        let digest = format!("sha256:{}", "a".repeat(64));
        for verb in ["diff", "apply"] {
            let command = Cli::try_parse_from([
                "wamn",
                "schema",
                verb,
                "orders",
                "--env",
                "env.yaml",
                "--release",
                &digest,
            ])
            .unwrap()
            .command;
            let Command::Schema(command) = command else {
                panic!("schema")
            };
            let (wamn_cli::schema_verbs::SchemaCommand::Diff(args)
            | wamn_cli::schema_verbs::SchemaCommand::Apply(args)) = command
            else {
                panic!("schema input")
            };
            assert_eq!(args.app, "orders".parse().unwrap());
            assert_eq!(args.env, std::path::Path::new("env.yaml"));
            assert_eq!(
                args.release.as_ref(),
                Some(&digest.parse::<wamn_digest::Digest>().unwrap())
            );
            assert!(Cli::try_parse_from(["wamn", "schema", verb, "orders"]).is_err());
            assert!(
                Cli::try_parse_from(["wamn", "schema", verb, "orders", "--env", "env.yaml"])
                    .is_ok()
            );
        }
    }

    use std::collections::BTreeSet;
    use std::ffi::OsString;

    use clap::CommandFactory as _;

    fn environment_names(command: &clap::Command, names: &mut BTreeSet<OsString>) {
        for argument in command.get_arguments() {
            if let Some(name) = argument.get_env() {
                names.insert(name.to_owned());
            }
        }
        for subcommand in command.get_subcommands() {
            environment_names(subcommand, names);
        }
    }

    fn is_secret_environment(name: &std::ffi::OsStr) -> bool {
        let name = name.to_string_lossy();
        // These keys select files or an environment target, not credential contents.
        if name.ends_with("_FILE")
            || name.ends_with("_PATH")
            || name.ends_with("_PATHS")
            || matches!(
                name.as_ref(),
                "WAMN_NATS_TLS_KEY"
                    | "WAMN_DEV_ENV_NATS_TLS_KEY"
                    | "WAMN_MANAGEMENT_PROJECT_ENV_KEY"
            )
        {
            return false;
        }
        [
            "URL",
            "PASSWORD",
            "TOKEN",
            "SECRET",
            "KEY",
            "PAT",
            "CREDENTIAL",
        ]
        .iter()
        .any(|part| name.contains(part))
    }

    fn environment_marker(name: &std::ffi::OsStr) -> String {
        format!("__WAMN_HELP_SECRET_{}__", name.to_string_lossy())
    }

    fn find_leaks(
        command: &mut clap::Command,
        markers: &[(String, bool)],
        leaks: &mut Vec<String>,
    ) -> bool {
        let help = command.render_long_help().to_string();
        let mut visible_non_secret = false;
        for (marker, secret) in markers {
            if help.contains(marker) {
                if *secret {
                    leaks.push(format!("{}: {marker}", command.get_name()));
                } else {
                    visible_non_secret = true;
                }
            }
        }
        for subcommand in command.get_subcommands_mut() {
            visible_non_secret |= find_leaks(subcommand, markers, leaks);
        }
        visible_non_secret
    }

    #[test]
    fn help_hides_environment_values() {
        const CHILD: &str = "_WAMN_HELP_ENV_TEST_CHILD";
        let mut command = crate::Cli::command();
        let mut names = BTreeSet::new();
        environment_names(&command, &mut names);
        assert!(
            !names.is_empty(),
            "the command must read environment inputs"
        );

        if std::env::var_os(CHILD).is_some() {
            let markers: Vec<_> = names
                .iter()
                .map(|name| (environment_marker(name), is_secret_environment(name)))
                .collect();
            let mut leaks = Vec::new();
            let visible_non_secret = find_leaks(&mut command, &markers, &mut leaks);
            assert!(
                leaks.is_empty(),
                "help exposed environment values: {leaks:?}"
            );
            assert!(
                visible_non_secret,
                "help must show at least one non-secret environment marker"
            );
            return;
        }

        // Only the child receives markers. Parallel tests keep their own environment,
        // and clap reads the real environment when the child constructs its command.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "tests::help_hides_environment_values",
            "--nocapture",
            "--test-threads=1",
        ]);
        child.env(CHILD, "1");
        for name in names {
            child.env(&name, environment_marker(&name));
        }
        let output = child
            .output()
            .expect("run help test with environment markers");
        assert!(
            output.status.success(),
            "help subprocess failed: {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
