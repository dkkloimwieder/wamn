//! `wamn build`: the two-pass package build (docs/operations/building.md#wamn-build).

use std::path::PathBuf;

use wamn_build::{BuildRequest, DescribeMode, build_package, default_output_root, package_output};

/// Arguments of `wamn build`.
#[derive(Debug, clap::Args)]
pub struct BuildArgs {
    /// The package directories, built in the order given. Give a base package
    /// before its overlays.
    #[arg(required = true)]
    pub packages: Vec<PathBuf>,
    #[command(flatten)]
    describe: RefreshDescribeArgs,
    /// Compare the committed SQL describe evidence with PostgreSQL.
    #[arg(long, conflicts_with = "refresh_describe")]
    check_describe: bool,
}

#[derive(Debug, Default, clap::Args)]
pub(crate) struct RefreshDescribeArgs {
    /// Recreate the committed SQL describe evidence using DATABASE_URL.
    #[arg(long)]
    pub(crate) refresh_describe: bool,
}

impl RefreshDescribeArgs {
    pub(crate) fn mode<'a>(
        &self,
        database_url: Option<&'a str>,
        check: bool,
    ) -> anyhow::Result<DescribeMode<'a>> {
        DescribeMode::from_options(database_url, self.refresh_describe, check)
    }
}

/// Build each package and print its manifest digest and output directory.
///
/// # Errors
///
/// When a build fails. The packages before it keep their output.
pub async fn run(args: BuildArgs) -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL").ok();
    let describe = args
        .describe
        .mode(database_url.as_deref(), args.check_describe)?;
    for package in &args.packages {
        let output_root = default_output_root(package);
        let built = build_package(&BuildRequest::new(package, &output_root, describe)).await?;
        println!(
            "{} {} {} {}",
            built.package.id,
            built.package.version,
            built.manifest_digest,
            package_output(&output_root, &built.package.id).display()
        );
    }
    Ok(())
}

/// Copy a generated action into application source.
#[derive(Debug, clap::Args)]
pub struct EjectArgs {
    #[command(subcommand)]
    pub target: EjectTarget,
}
/// The generated default to copy.
#[derive(Debug, clap::Subcommand)]
pub enum EjectTarget {
    /// Replace an empty Action implementation with its current default body.
    Action { package: PathBuf, operation: String },
}
/// Eject a generated default into application source.
pub fn eject(args: EjectArgs) -> anyhow::Result<()> {
    let EjectTarget::Action { package, operation } = args.target;
    println!(
        "{}",
        wamn_build::eject::action(&package, &operation)?.display()
    );
    Ok(())
}

/// Build one package for an edge device.
#[derive(Debug, clap::Args)]
pub struct EdgeBundleArgs {
    package: PathBuf,
    /// YAML map from role names to package operations.
    #[arg(long)]
    grants: PathBuf,
    /// New bundle directory.
    #[arg(long)]
    output: PathBuf,
}

/// Build the package and print the bundle location and pinned digest.
pub async fn edge_bundle(args: EdgeBundleArgs) -> anyhow::Result<()> {
    let root = default_output_root(&args.package);
    let built = build_package(&BuildRequest::new(
        &args.package,
        &root,
        DescribeMode::Cached,
    ))
    .await?;
    let digest = wamn_release::release_package::edge_bundle::write(
        &wamn_component_admission::EngineComponentAdmission,
        &package_output(&root, &built.package.id),
        &args.grants,
        &args.output,
    )?;
    println!("{}\n{digest}", args.output.display());
    Ok(())
}
