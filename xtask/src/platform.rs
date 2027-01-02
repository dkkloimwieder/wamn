// BuildKit publication and chart stamping.

use crate::process;
use crate::tasks::checkout_key;
use anyhow::{Context as _, ensure};
use clap::Args as ClapArgs;
use docker_credential::{CredentialRetrievalError, DockerCredential};
use regex::Regex;
use serde_json::Value;
use std::borrow::Cow;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use wamn_build::GuestTarget;
use wamn_component_admission::EngineComponentAdmission;
use wamn_digest::Digest;
use wamn_oci::package_artifact::{
    PackageRegistry, REGISTRY_CA_PATHS_ENV, RegistryAuthSource, Repository,
    parse_registry_ca_paths, registry_credentials::RegistryCredentials,
};
use wamn_platform_install::release_chart;
use wamn_platform_install::release_chart::ImageSet;
use wamn_release::web_artifact::platform_ui;

pub(crate) const APP_CHART: &str = "deploy/charts/app";
pub(crate) const BUILDER: &str = "wamn-platform";
pub(crate) const IMAGES: [&str; 4] = ["host", "control", "identity", "edge-web"];
const GUESTS: [(&str, &str, GuestTarget); 2] = [
    ("ingress", "ingress", GuestTarget::WasiP2),
    ("workflow-service", "workflow", GuestTarget::WasiP3),
];

#[derive(Debug, ClapArgs)]
pub struct Args {
    #[arg(long)]
    pub(crate) registry: String,
    #[arg(long)]
    pub(crate) out: PathBuf,
    #[arg(long, default_value = ".")]
    pub(crate) repository: PathBuf,
    /// Stamp existing published images without building or pushing.
    #[arg(long)]
    pub(crate) stamp_only: bool,
    /// Platform Helm values. A GCP web bucket selects the platform UI.
    #[arg(long)]
    pub(crate) cluster: Option<PathBuf>,
}

pub(crate) fn write_ui_openapi(root: &Path) -> anyhow::Result<()> {
    use wamn_routes::HostRouteSet;

    let output = root.join("packages/target/wamn/platform_ui");
    std::fs::create_dir_all(&output)?;
    for (file, set) in [
        ("app.openapi.json", HostRouteSet::App),
        ("control.openapi.json", HostRouteSet::Control),
    ] {
        let mut document = tempfile::NamedTempFile::new_in(&output)?;
        serde_json::to_writer(&mut document, &set.openapi())?;
        document.write_all(b"\n")?;
        document.persist(output.join(file))?;
    }
    Ok(())
}

pub async fn run(args: Args, registry_auth_file: Option<&Path>) -> anyhow::Result<()> {
    build(args, registry_auth_file, None).await
}

pub(crate) async fn publish_ui(
    root: &Path,
    registry: &str,
    version: &str,
) -> anyhow::Result<Digest> {
    write_ui_openapi(root)?;
    process::run(
        root,
        "pnpm",
        &["--filter", "@wamn/platform-ui", "build:platform"],
    )
    .await?;
    let packed = platform_ui::pack(&root.join("web/platform_ui/dist"), &version.parse()?)?;
    let (artifact_base, credential_host) = platform_ui::registry_location(registry);
    let repository = Repository::with_credentials(
        &PackageRegistry {
            artifact_base,
            auth: RegistryAuthSource::Anonymous,
            insecure_registry: wamn_registry::registry_is_loopback(registry),
            oci_ca_paths: Vec::new(),
        },
        &packed.tag,
        docker_credentials(credential_host)?,
    )?;
    Ok(
        wamn_release::web_artifact::push_archive(&packed, &repository)
            .await?
            .digest,
    )
}

pub(crate) async fn build(
    args: Args,
    registry_auth_file: Option<&Path>,
    console: Option<Digest>,
) -> anyhow::Result<()> {
    let root = args.repository.canonicalize()?;
    ensure!(
        !args.out.exists(),
        "chart output {} exists",
        args.out.display()
    );
    let chart = root.join(APP_CHART);
    let version = release_chart::chart_version(&chart)?;
    let ui = if let Some(file) = args.cluster.as_deref() {
        let values: Value = serde_saphyr::from_slice_with_options(
            &std::fs::read(file)?,
            serde_saphyr::options! { with_snippet: false },
        )
        .map_err(|_| anyhow::anyhow!("parse platform values"))?;
        values
            .pointer("/gcp/buckets/web")
            .and_then(Value::as_str)
            .is_some_and(|bucket| !bucket.is_empty())
    } else {
        false
    };
    publish_modbus(&root, &args.registry, registry_auth_file, args.stamp_only).await?;
    // Even stamp-only runs resolve the named builder for imagetools inspect.
    let status = process::status(&root, "docker", &["buildx", "inspect", BUILDER]).await?;
    if !status.success() {
        process::run(
            &root,
            "docker",
            &[
                "buildx",
                "create",
                "--name",
                BUILDER,
                "--driver",
                "docker-container",
                "--driver-opt",
                "network=host",
            ],
        )
        .await
        .with_context(|| format!("create Buildx builder {BUILDER}"))?;
    }
    let components = tempfile::tempdir()?;
    let mut palette_files = std::collections::BTreeSet::new();
    if !args.stamp_only {
        // Platform guests use the same component build and validation path as packages.
        for (package, image, target) in GUESTS {
            let path =
                wamn_build::build_guest(&root, &root.join("packages/Cargo.toml"), package, target)
                    .await?;
            std::fs::copy(path, components.path().join(format!("{image}.wasm")))?;
        }
        for component in wamn_build::palette::build(&root, &EngineComponentAdmission).await? {
            let bytes = std::fs::read(&component.file)?;
            let file = format!("{}.wasm", component.declaration.component_digest.hex());
            std::fs::write(components.path().join(&file), &bytes)?;
            palette_files.insert(file);
            let repository = format!("{}/wamn/palette/{}", args.registry, component.name);
            let reference = format!("{repository}:{version}");
            wash_runtime::oci::push_component(
                &reference,
                &bytes,
                wash_runtime::oci::OciConfig {
                    insecure: wamn_registry::registry_is_loopback(&args.registry),
                    ..Default::default()
                },
                Some(std::collections::HashMap::from([(
                    wamn_package::PALETTE_DESCRIPTOR_ANNOTATION.to_owned(),
                    serde_json::to_string(&component.declaration)?,
                )])),
            )
            .await?;
        }
        let key = checkout_key(&root);
        let pins: toml::Value = toml::from_str(&std::fs::read_to_string(root.join("mise.toml"))?)?;
        for image in IMAGES {
            let reference = format!("{}/wamn-{image}:{version}", args.registry);
            let cache = format!("{}/wamn-{image}:buildcache", args.registry);
            let mut command = tokio::process::Command::new("docker");
            command.current_dir(&root).args([
                "buildx",
                "--builder",
                BUILDER,
                "build",
                "--platform",
                "linux/amd64",
                "--target",
                image,
                "--tag",
                &reference,
                "--push",
                "--cache-from",
                &format!("type=registry,ref={cache}"),
                "--cache-to",
                &format!("type=registry,ref={cache},mode=max"),
                "--build-arg",
                &format!("WAMN_CHECKOUT_KEY={key}"),
                "--build-arg",
                &format!(
                    "DUCKDB_IMAGE={}",
                    include_str!("../../deploy/duckdb-image").trim()
                ),
            ]);
            // The version manager and Docker consume the same pinned downloads.
            let pin = &pins["tools"]["http:helm"];
            for (field, argument) in [("url", "HELM_URL"), ("checksum", "HELM_CHECKSUM")] {
                let value = pin[field].as_str().context("missing Helm download pin")?;
                command.args(["--build-arg", &format!("{argument}={value}")]);
            }
            command.arg(".");
            process::execute(&mut command).await?;
        }
        for (_, image, _) in GUESTS {
            let file = format!("{image}.wasm");
            let bytes = std::fs::read(components.path().join(file))?;
            wash_runtime::oci::push_component(
                &format!("{}/wamn/{image}:{version}", args.registry),
                &bytes,
                wash_runtime::oci::OciConfig {
                    insecure: wamn_registry::registry_is_loopback(&args.registry),
                    ..Default::default()
                },
                None,
            )
            .await?;
        }
    }
    if args.stamp_only {
        for name in wamn_build::palette::names(&root)? {
            let repository = format!("{}/wamn/palette/{name}", args.registry);
            let reference = format!("{repository}:{version}");
            let digest = inspect(&root, &reference).await?;
            let manifest = process::output(
                &root,
                "docker",
                &[
                    "buildx",
                    "--builder",
                    BUILDER,
                    "imagetools",
                    "inspect",
                    "--raw",
                    &format!("{repository}@{digest}"),
                ],
            )
            .await?;
            let manifest: Value = serde_json::from_str(&manifest)?;
            let descriptor: wamn_component_policy::ComponentDescriptor = serde_json::from_str(
                manifest["annotations"][wamn_package::PALETTE_DESCRIPTOR_ANNOTATION]
                    .as_str()
                    .context("published palette has no sealed descriptor")?,
            )?;
            let (bytes, _) = wash_runtime::oci::pull_component(
                &format!("{repository}@{digest}"),
                wash_runtime::oci::OciConfig {
                    insecure: wamn_registry::registry_is_loopback(&args.registry),
                    ..Default::default()
                },
                wash_runtime::oci::OciPullPolicy::Always,
            )
            .await?;
            let file = format!("{}.wasm", descriptor.component_digest.hex());
            std::fs::write(components.path().join(&file), bytes)?;
            palette_files.insert(file);
        }
    }

    let mut images = std::collections::BTreeMap::new();
    for image in IMAGES {
        let reference = format!("{}/wamn-{image}:{version}", args.registry);
        let digest = inspect(&root, &reference).await?;
        images.insert(image, format!("{reference}@{digest}"));
    }
    let mut guests = std::collections::BTreeMap::new();
    for (_, image, _) in GUESTS {
        let reference = format!("{}/wamn/{image}:{version}", args.registry);
        let digest = inspect(&root, &reference).await?;
        let pinned = format!("{}/wamn/{image}@{digest}", args.registry);
        if args.stamp_only && image == "ingress" {
            let (bytes, _) = wash_runtime::oci::pull_component(
                &pinned,
                wash_runtime::oci::OciConfig {
                    insecure: wamn_registry::registry_is_loopback(&args.registry),
                    ..Default::default()
                },
                wash_runtime::oci::OciPullPolicy::Always,
            )
            .await?;
            std::fs::write(components.path().join("ingress.wasm"), bytes)?;
        }
        guests.insert(image, pinned);
    }
    let ui_digest = if ui && args.stamp_only {
        let (artifact_base, _) = platform_ui::registry_location(&args.registry);
        Some(inspect(&root, &format!("{artifact_base}:{version}")).await?)
    } else if ui {
        Some(publish_ui(&root, &args.registry, &version).await?)
    } else {
        console
    };
    let stamped = release_chart::stamp(
        &chart,
        &ImageSet {
            host: images.remove("host").context("host image")?,
            ingress: guests.remove("ingress").context("ingress image")?,
            workflow: guests.remove("workflow").context("workflow image")?,
        },
        &args.out,
    )?;
    release_chart::bundle::prepare_payload(&root, &stamped)?;
    let control_image = images.remove("control").context("control image")?;
    let path = stamped.join("platform/platform/values.yaml");
    let mut platform: Value = serde_saphyr::from_slice_with_options(
        &std::fs::read(&path)?,
        serde_saphyr::options! { with_snippet: false },
    )
    .map_err(|_| anyhow::anyhow!("parse platform values"))?;
    platform["identity"]["image"] = images.remove("identity").context("identity image")?.into();
    platform["edge"]["image"] = images.remove("edge-web").context("edge web image")?.into();
    platform["systemSql"]["image"] = control_image.as_str().into();
    std::fs::write(path, serde_saphyr::to_string(&platform)?)?;
    stamp_org(&stamped, Some(control_image), ui_digest)?;
    println!("{}", stamped.display());
    std::fs::copy(
        components.path().join("ingress.wasm"),
        args.out.join("ingress.wasm"),
    )?;
    for file in palette_files {
        std::fs::copy(components.path().join(&file), args.out.join(file))?;
    }
    publish_chart(
        &root,
        &args.out,
        &args.registry,
        &version,
        registry_auth_file,
    )
    .await
}

pub(crate) fn stamp_org(
    bundle: &Path,
    control_image: Option<String>,
    ui_digest: Option<Digest>,
) -> anyhow::Result<()> {
    let path = bundle.join("platform/org/values.yaml");
    let mut org: Value = serde_saphyr::from_slice_with_options(
        &std::fs::read(&path)?,
        serde_saphyr::options! { with_snippet: false },
    )
    .map_err(|_| anyhow::anyhow!("parse platform values"))?;
    if let Some(image) = control_image {
        org["control"]["image"] = image.into();
    }
    org["control"]["platformUi"] = serde_json::to_value(ui_digest)?;
    std::fs::write(path, serde_saphyr::to_string(&org)?)?;
    Ok(())
}

pub(crate) fn chart_archive(bundle: &Path, version: &str) -> PathBuf {
    bundle.join(format!("app-{version}.tgz"))
}

pub(crate) async fn publish_chart(
    root: &Path,
    out: &Path,
    registry: &str,
    version: &str,
    registry_auth_file: Option<&Path>,
) -> anyhow::Result<()> {
    process::run(
        root,
        "helm",
        &[
            "package",
            out.to_str().context("chart path")?,
            "--destination",
            out.to_str().context("chart output")?,
        ],
    )
    .await?;
    let archive = chart_archive(out, version);
    let destination = format!("oci://{registry}/wamn/charts");
    let archive = archive.to_str().context("chart archive")?;
    let mut push = vec!["push", archive, destination.as_str()];
    if wamn_registry::registry_is_loopback(registry) {
        push.push("--plain-http");
    }
    if let Some(configuration) = registry_auth_file.and_then(Path::to_str) {
        push.extend(["--registry-config", configuration]);
    }
    process::run(root, "helm", &push).await?;
    let repository = format!("{registry}/wamn/charts/app");
    let digest = inspect(root, &format!("{repository}:{version}")).await?;
    let reference = format!("oci://{repository}@{digest}");
    let reference_file = out.join("chart.ref");
    std::fs::write(&reference_file, format!("{reference}\n"))
        .with_context(|| format!("write {}", reference_file.display()))?;
    println!("{reference}");
    Ok(())
}

async fn publish_modbus(
    root: &Path,
    origin: &str,
    auth_file: Option<&Path>,
    stamp_only: bool,
) -> anyhow::Result<()> {
    let migrations = sqlx::migrate::Migrator::new(root.join("deploy/sql/system")).await?;
    let insert = Regex::new(
        r"(?im)^[ \t]*INSERT\s+INTO\s+registry\.integration_type_version\b[^;]*?\bVALUES\b([^;]*);",
    )?;
    let row = Regex::new(r"\(\s*'modbus'\s*,\s*[0-9]+\s*,\s*'([^']+)'")?;
    let mut expected = None;
    for migration in migrations
        .iter()
        .filter(|migration| migration.migration_type.is_up_migration())
    {
        let version = migration.version;
        let mut pins = insert
            .captures_iter(migration.sql.as_str())
            .flat_map(|statement| {
                let (_, [rows]) = statement.extract();
                row.captures_iter(rows)
            });
        if let Some(pin) = pins.next() {
            ensure!(
                pins.next().is_none(),
                "multiple Modbus digests in system migration {version}"
            );
            let digest: Digest = pin[1]
                .parse()
                .with_context(|| format!("invalid Modbus digest in system migration {version}"))?;
            expected = Some((digest, version));
        }
    }
    let (expected, version) = expected.context("missing Modbus digest in the system migrations")?;
    let built = if stamp_only {
        None
    } else {
        let built = wamn_build::integration::build(root, "modbus".parse()?).await?;
        let actual = built.digest();
        ensure!(
            actual == expected,
            "built Modbus manifest digest {actual} differs from {expected} in system migration {version}"
        );
        Some(built)
    };
    let (origin, credential_host) = wamn_registry::platform_registry_location(origin);
    let registry = PackageRegistry {
        artifact_base: wamn_registry::integration_artifact_base(&origin),
        auth: auth_file.map_or(RegistryAuthSource::Anonymous, |path| {
            RegistryAuthSource::File(path.to_owned())
        }),
        insecure_registry: wamn_registry::registry_is_loopback(&origin),
        oci_ca_paths: parse_registry_ca_paths(std::env::var_os(REGISTRY_CA_PATHS_ENV).as_deref()),
    };
    let credentials = if auth_file.is_some() {
        registry.resolve_credentials()?.map(Cow::into_owned)
    } else {
        docker_credentials(credential_host)?
    };
    if let Some(built) = built {
        built.push(&registry, credentials).await?;
    } else {
        let repository = Repository::with_credentials(&registry, &expected, credentials)?;
        repository
            .manifest()
            .await?
            .with_context(|| format!("missing Modbus manifest {}", repository.reference()))?;
    }
    Ok(())
}

fn docker_credentials(host: &str) -> anyhow::Result<Option<RegistryCredentials>> {
    match docker_credential::get_credential(host) {
        Ok(DockerCredential::UsernamePassword(user, password)) => {
            Ok(Some(RegistryCredentials::new(user, password)))
        }
        Ok(DockerCredential::IdentityToken(_)) => {
            anyhow::bail!("an identity token is not a registry credential")
        }
        Err(
            CredentialRetrievalError::ConfigNotFound
            | CredentialRetrievalError::ConfigReadError
            | CredentialRetrievalError::NoCredentialConfigured,
        ) => Ok(None),
        Err(CredentialRetrievalError::HelperFailure { stdout, .. })
            if stdout.contains("credentials not found in native keychain") =>
        {
            Ok(None)
        }
        Err(error) => Err(error).context("read registry credential"),
    }
}

async fn inspect(root: &std::path::Path, reference: &str) -> anyhow::Result<wamn_digest::Digest> {
    let json = process::output(
        root,
        "docker",
        &[
            "buildx",
            "--builder",
            BUILDER,
            "imagetools",
            "inspect",
            "--format",
            "{{json .Manifest}}",
            reference,
        ],
    )
    .await?;
    let value: Value = serde_json::from_str(&json)?;
    let digest = value["digest"]
        .as_str()
        .context("registry returned no digest")?;
    Ok(digest.parse()?)
}
