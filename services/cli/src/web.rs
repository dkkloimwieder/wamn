//! Build, push, and upload web clients (docs/operations/web-upload.md).

use anyhow::Context as _;
use clap::{Args, Subcommand};
use wamn_release::web_artifact;
use wamn_release::web_artifact::upload::{upload_platform_ui, upload_web_artifact};

use crate::operation_verbs::ControlHost;
use crate::package_verbs::{artifact_registry, package_registry};

/// Web client commands.
#[derive(Debug, Args)]
pub struct WebArgs {
    #[command(subcommand)]
    pub command: WebCommand,
}

#[derive(Debug, Subcommand)]
pub enum WebCommand {
    /// Build a package's web client and write web.json beside dist.
    Build(BuildArgs),
    /// Push a built web client to the signed-in org’s registry.
    Push(PushArgs),
    /// Upload a pinned application or platform UI artifact.
    Upload(UploadArgs),
}

#[derive(Debug, Args)]
pub struct BuildArgs {
    /// Source package with a finished build.
    #[arg(long)]
    pub package: std::path::PathBuf,
}

#[derive(Debug, Args)]
pub struct PushArgs {
    /// Source package whose web-artifact directory holds dist and web.json.
    #[arg(long)]
    pub package: std::path::PathBuf,
}

#[derive(Debug, Args)]
pub struct UploadArgs {
    /// The web artifact digest in the signed-in org’s registry.
    /// Use `sha256:` and 64 lowercase hexadecimal digits.
    #[arg(
        long,
        required_unless_present = "platform_ui",
        conflicts_with = "platform_ui"
    )]
    pub web: Option<wamn_digest::Digest>,
    /// The bucket and an optional prefix, `s3://<bucket>[/<prefix>]` or
    /// `gs://<bucket>[/<prefix>]`. For `s3://` the `AWS_*` variables supply
    /// the endpoint and the credentials. For `gs://` the `GOOGLE_*` variables
    /// and Application Default Credentials do.
    #[arg(long)]
    pub bucket: String,
    /// The platform UI digest from the prepared chart.
    /// Uses WAMN_REGISTRY and WAMN_REGISTRY_AUTH_FILE.
    #[arg(long, required_unless_present = "web", conflicts_with = "web")]
    pub platform_ui: Option<wamn_digest::Digest>,
}

pub async fn run(args: WebArgs) -> anyhow::Result<()> {
    match args.command {
        WebCommand::Build(args) => {
            let output =
                web_artifact::build_web_artifact(&args.package, wamn_build::build_web_client)
                    .await?;
            println!("{} built", output.display());
            Ok(())
        }
        WebCommand::Push(args) => {
            let root = web_artifact::artifact_output(&args.package);
            let packed = web_artifact::pack_web_artifact(&root)?;
            let (registry, _) = package_registry(&ControlHost::from_env(None)?).await?;
            let pushed = web_artifact::push_web_artifact(&packed, &registry).await?;
            println!("{} {} {:?}", pushed.tag, pushed.digest, pushed.disposition);
            Ok(())
        }
        WebCommand::Upload(args) => upload(args).await,
    }
}

async fn upload(args: UploadArgs) -> anyhow::Result<()> {
    let uploaded = if let Some(digest) = args.platform_ui {
        let registry = artifact_registry(crate::package_verbs::registry_auth_file(), |origin| {
            web_artifact::platform_ui::registry_location(origin).0
        })?;
        upload_platform_ui(&registry, &digest, &args.bucket).await?
    } else {
        let (registry, _) = package_registry(&ControlHost::from_env(None)?).await?;
        upload_web_artifact(
            &registry,
            args.web.as_ref().context("upload requires --web")?,
            &args.bucket,
        )
        .await?
    };
    println!(
        "{} {} {}",
        uploaded.package,
        uploaded.location,
        if uploaded.written {
            "written"
        } else {
            "present"
        }
    );
    Ok(())
}
