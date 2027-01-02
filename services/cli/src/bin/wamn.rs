//! Product command-line client for the local development loop.

use anyhow::Context as _;
use clap::{Parser, Subcommand};
use wamn_cli::package_verbs::registry_auth_file;

#[derive(Debug, Parser)]
#[command(
    name = "wamn",
    version,
    about,
    after_help = "Org registry access uses WAMN_CONTROL_URL and a saved session or WAMN_TOKEN.
Operator commands use WAMN_REGISTRY_AUTH_FILE for registry credentials.
Integration builds and web upload --platform-ui use WAMN_REGISTRY for the origin.
WAMN_OCI_CA_PATHS supplies extra registry CA certificates."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Sign in to an org through web.
    Login(wamn_cli::session::LoginArgs),
    /// Revoke the saved sign-in for an org.
    Logout(wamn_cli::session::LogoutArgs),
    #[command(subcommand)]
    Env(wamn_cli::env_requests::Command),
    #[command(subcommand)]
    Project(wamn_cli::env_requests::ProjectCommand),
    RevokePat(wamn_cli::env_requests::RevokePat),
    RecoverCaptureGap(wamn_cli::provisioning_verbs::RecoverCaptureGapArgs),
    CloseCaptureGap(wamn_cli::provisioning_verbs::CloseCaptureGapArgs),
    GrantProjectAdmin(wamn_cli::identity_verbs::ProjectAccessArgs),
    RevokeProjectAdmin(wamn_cli::identity_verbs::ProjectAccessArgs),
    GrantProjectEnvMembership(wamn_cli::identity_verbs::ProjectAccessArgs),
    RevokeProjectEnvMembership(wamn_cli::identity_verbs::ProjectAccessArgs),
    #[command(flatten)]
    Role(wamn_cli::role_verbs::RoleCommand),
    /// Create an API service and save its private PAT.
    CreateApiService(wamn_cli::identity_verbs::ApiServiceArgs),
    /// Create or revoke an edge device.
    #[command(subcommand)]
    EdgeDevice(wamn_cli::identity_verbs::edge_device::Command),
    /// Read archived application logs.
    #[command(subcommand)]
    Logs(wamn_cli::component_verbs::LogsCommand),
    /// Manage connections through control routes.
    Connection(wamn_cli::component_verbs::ConnectionArgs),
    /// Manage project external systems.
    ExternalSystem(wamn_cli::component_verbs::ExternalSystemArgs),
    /// Read published integration types.
    IntegrationType(wamn_cli::component_verbs::IntegrationTypeArgs),
    /// Manage workflows through authenticated routes.
    #[command(subcommand)]
    Workflow(wamn_cli::workflow_verbs::WorkflowCommand),
    /// Build and publish source or deploy a release in the signed-in org.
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
    /// Build a local release bundle for an edge device.
    EdgeBundle(wamn_cli::build_verbs::EdgeBundleArgs),
    /// Publish existing build output to the signed-in org’s registry.
    Publish(wamn_cli::package_verbs::PublishArgs),
    /// Copy a generated default into application source.
    Eject(wamn_cli::build_verbs::EjectArgs),
    /// Build and publish WebAssembly integration artifacts.
    Integration(wamn_cli::integration_verbs::IntegrationArgs),
    /// Watch source and deploy to the signed-in org.
    #[cfg(target_os = "linux")]
    Dev(wamn_cli::dev::command::DevCommandArgs),
    /// Build, push, or upload a web client.
    #[cfg(target_os = "linux")]
    Web(wamn_cli::web::WebArgs),
    /// Print layer 0, the canonical wamn.json, of a package in the signed-in org.
    Inspect(wamn_cli::artifact_verbs::InspectArgs),
    /// Print where layer 0 of two packages in the signed-in org differs.
    Diff(wamn_cli::artifact_verbs::DiffArgs),
}

#[derive(Debug, Subcommand)]
enum OrgCommand {
    /// Stop compute and refuse new commands and logins for an org.
    Deactivate { org: wamn_registry::OrgId },
    /// Restore admission and compute for the active environments of an org.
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
    match command {
        Command::Login(args) => wamn_cli::session::login(args).await,
        Command::Logout(args) => wamn_cli::session::logout(args).await,
        Command::Env(command) => {
            wamn_cli::env_requests::run(command, registry_auth_file().as_deref()).await
        }
        Command::Project(command) => command.run().await,
        Command::RevokePat(args) => wamn_cli::env_requests::revoke_pat(args).await,
        Command::RecoverCaptureGap(args) => {
            wamn_cli::provisioning_verbs::recover_capture_gap(args).await
        }
        Command::CloseCaptureGap(args) => {
            wamn_cli::provisioning_verbs::close_capture_gap(args).await
        }

        Command::GrantProjectEnvMembership(args) => {
            wamn_cli::identity_verbs::change_access(args, "member.grant").await
        }
        Command::RevokeProjectEnvMembership(args) => {
            wamn_cli::identity_verbs::change_access(args, "member.revoke").await
        }
        Command::GrantProjectAdmin(args) => {
            wamn_cli::identity_verbs::change_access(args, "project_admin.grant").await
        }
        Command::RevokeProjectAdmin(args) => {
            wamn_cli::identity_verbs::change_access(args, "project_admin.revoke").await
        }
        Command::Role(command) => wamn_cli::role_verbs::run(command).await,

        Command::EdgeDevice(command) => command.run().await,
        Command::CreateApiService(args) => wamn_cli::identity_verbs::create_api_service(args).await,
        Command::Logs(args) => wamn_cli::component_verbs::logs(args).await,
        Command::Connection(args) => wamn_cli::component_verbs::connection(args).await,
        Command::ExternalSystem(args) => wamn_cli::component_verbs::external_system(args).await,
        Command::IntegrationType(args) => wamn_cli::component_verbs::integration_type(args).await,
        Command::Workflow(command) => wamn_cli::workflow_verbs::run(command).await,
        Command::Deploy(args) => wamn_cli::app_verbs::deploy(args).await,
        Command::Rollback(args) => wamn_cli::app_verbs::rollback(args).await,
        Command::Status(args) => wamn_cli::app_verbs::status(args).await,
        Command::Schema(command) => wamn_cli::schema_verbs::run(command).await,
        Command::Platform(command) => {
            wamn_cli::platform_verbs::run_product(command, registry_auth_file().as_deref()).await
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
            wamn_platform_install::org::create(
                &org,
                &owner,
                registry_auth_file().as_deref(),
                &wamn_cli::package_verbs::registry_ca_paths(),
            )
            .await
        }
        Command::Eject(args) => wamn_cli::build_verbs::eject(args),
        Command::Build(args) => wamn_cli::build_verbs::run(args).await,
        Command::EdgeBundle(args) => wamn_cli::build_verbs::edge_bundle(args).await,
        Command::Publish(args) => wamn_cli::package_verbs::publish(args).await,
        Command::Integration(args) => {
            wamn_cli::integration_verbs::run(args, registry_auth_file()).await
        }
        #[cfg(target_os = "linux")]
        Command::Web(args) => wamn_cli::web::run(args).await,
        Command::Inspect(args) => wamn_cli::artifact_verbs::inspect(args).await,
        Command::Diff(args) => wamn_cli::artifact_verbs::diff(args).await,
        #[cfg(target_os = "linux")]
        Command::Dev(args) => wamn_cli::dev::command::run(args).await,
    }
}
