//! Build, push, and upload web clients (docs/operations/web-upload.md).

use std::path::PathBuf;

use anyhow::Context as _;
use clap::{Args, Subcommand};
use wamn_release::web_artifact;
use wamn_release::web_artifact::upload::{upload_platform_ui, upload_web_artifact};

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
    /// Push a built web client as an immutable OCI artifact.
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
    /// The web artifact digest, `sha256:` and 64 lowercase hexadecimal digits.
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
    #[arg(long, required_unless_present = "platform_ui")]
    pub bucket: Option<String>,
    /// The platform UI artifact digest, from the prepared chart.
    #[arg(long, required_unless_present = "web", conflicts_with = "web")]
    pub platform_ui: Option<wamn_digest::Digest>,
}

pub async fn run(args: WebArgs, registry_auth_file: Option<PathBuf>) -> anyhow::Result<()> {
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
            let (registry, _) = package_registry(registry_auth_file)?;
            let pushed = web_artifact::push_web_artifact(&packed, &registry).await?;
            println!("{} {} {:?}", pushed.tag, pushed.digest, pushed.disposition);
            Ok(())
        }
        WebCommand::Upload(args) => upload(args, registry_auth_file).await,
    }
}

async fn upload(args: UploadArgs, registry_auth_file: Option<PathBuf>) -> anyhow::Result<()> {
    let uploaded = if let Some(digest) = args.platform_ui {
        let registry = artifact_registry(registry_auth_file, |origin| {
            web_artifact::platform_ui::registry_location(origin).0
        })?;
        upload_platform_ui(
            &registry,
            &digest,
            args.bucket.as_deref().unwrap_or("gs://wamn-dev-web"),
        )
        .await?
    } else {
        let (registry, _) = package_registry(registry_auth_file)?;
        upload_web_artifact(
            &registry,
            args.web.as_ref().context("upload requires --web")?,
            args.bucket.as_deref().context("--web requires --bucket")?,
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        web: WebArgs,
    }

    #[test]
    fn build_and_push_require_their_own_inputs() {
        assert!(Cli::try_parse_from(["web", "build", "--package", "apps/client"]).is_ok());
        assert!(Cli::try_parse_from(["web", "build"]).is_err());
        assert!(Cli::try_parse_from(["web", "push", "--package", "apps/client"]).is_ok());
        assert!(Cli::try_parse_from(["web", "push"]).is_err());
    }

    #[test]
    fn upload_requires_a_web_digest_and_bucket() {
        let valid = [
            "web",
            "upload",
            "--web",
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "--bucket",
            "gs://web/prefix",
        ];
        assert!(Cli::try_parse_from(valid).is_ok());
        for flag in ["--web", "--bucket"] {
            let index = valid.iter().position(|value| *value == flag).unwrap();
            let mut missing = valid.to_vec();
            missing.drain(index..index + 2);
            assert!(Cli::try_parse_from(missing).is_err(), "missing {flag}");
        }
        assert!(
            Cli::try_parse_from([
                "web",
                "upload",
                "acme/receiving/dev",
                "--release",
                "sha256:abc",
                "--bucket",
                "gs://web"
            ])
            .is_err()
        );
    }

    #[test]
    fn platform_ui_requires_a_digest() {
        let valid = [
            "web",
            "upload",
            "--platform-ui",
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ];
        assert!(Cli::try_parse_from(valid).is_ok());
        assert!(Cli::try_parse_from(&valid[..3]).is_err());
        let mut both = valid.to_vec();
        both.extend(["--web", valid[3]]);
        assert!(Cli::try_parse_from(both).is_err());
    }
}
