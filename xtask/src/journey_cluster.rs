//! Install the local kind platform for journey tests and record their inputs.

use crate::journey_support::{
    NATS, OBSERVER_ROLE_SQL, OUTPUTS, Outputs, PLATFORM, PLATFORM_RELEASE_NAMESPACES, PortForward,
    SYSTEM_CLUSTER, SYSTEM_DATABASE, nats_replicas, nats_replicas_ready, nats_stateful_sets,
    secret_key, system_primary_pod,
};
use crate::kind::REGISTRY_ADDRESS;
use crate::{kind, platform, process};
use anyhow::{Context as _, ensure};
use k8s_openapi::api::admissionregistration::v1::ValidatingAdmissionPolicyBinding;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Pod, Secret};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use kube::Api;
use kube::api::{AttachParams, DeleteParams, ListParams, ObjectMeta, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{ConnectOptions as _, Connection as _};
use std::io::{Read as _, Write as _};
use std::net::Ipv4Addr;
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::time::Duration;
use wamn_kubernetes::{Target, helm::org_release_namespace};
use wamn_kubernetes_client::client::{resource, status_matches};
use wamn_oci::package_artifact::REGISTRY_AUTH_FILE_ENV;
use wamn_platform_install::{
    env_install::boundary_release,
    org::{Provider, field},
    org_install::ORG_RELEASE,
    platform_install::PLATFORM_RELEASE,
    provision_org::{OAUTH_ENCRYPTION_INPUT, OAUTH_SECRET},
};
use wamn_registry::{EnvName, OrgId, name};

const HOSTS: &str = "hosts";
/// `deploy/kind/kind-config.yaml` maps host port 80 to the ingress.
const WEB_PORT: u16 = 80;
const OBSERVER: &str = "wamn_journey_observer";
const READY_DEADLINE: Duration = Duration::from_secs(600);
/// The namespace that holds the NetworkPolicy check pods while it runs.
const NETWORK_CHECK: &str = "wamn-journey-network-check";
const NETWORK_DEADLINE: Duration = Duration::from_secs(120);

/// Arguments of `cargo xtask journey-cluster`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// A bundle directory built by `cargo xtask build-platform`. Without it, a new bundle is built.
    #[arg(long)]
    chart: Option<PathBuf>,
    /// Publish the platform console and pin it for new orgs.
    #[arg(long)]
    console: bool,
    /// Number of PostgreSQL instances in the system Cluster.
    /// With three or more, run two replicas each of the CloudNativePG operator,
    /// the barman-cloud plugin and org control.
    #[arg(long, default_value_t = 1)]
    system_database_instances: u32,
}

// The local registry keeps immutable web tags across cluster rebuilds.
async fn remove_tracker_web_tag(root: &Path) -> anyhow::Result<()> {
    const PACKAGE: &str = "wamn_issue_tracker";
    let package: Value = serde_json::from_slice(&std::fs::read(
        root.join("packages/apps")
            .join(PACKAGE)
            .join("web/package.json"),
    )?)?;
    let version = package["version"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("tracker web version")?;
    let (repository, _) = wamn_registry::org_artifact_bases("");
    remove_web_tag(&repository, &format!("{PACKAGE}-web-{version}")).await
}

async fn remove_web_tag(repository: &str, tag: &str) -> anyhow::Result<()> {
    let manifests = format!("http://{REGISTRY_ADDRESS}/v2{repository}/manifests");
    let client = wamn_http_client::HttpClient::shared()?;
    let response = client
        .request(hyper::Method::HEAD, format!("{manifests}/{tag}"))
        .header("Accept", "application/vnd.oci.image.manifest.v1+json")
        .send()
        .await?;
    if response.status() == hyper::StatusCode::NOT_FOUND {
        return Ok(());
    }
    ensure!(
        response.status().is_success(),
        "read web tag: {}",
        response.status()
    );
    let digest: wamn_digest::Digest = response
        .headers()
        .get("docker-content-digest")
        .context("web manifest digest")?
        .to_str()?
        .parse()?;
    let response = client
        .request(hyper::Method::DELETE, format!("{manifests}/{digest}"))
        .send()
        .await?;
    ensure!(
        response.status().is_success() || response.status() == hyper::StatusCode::NOT_FOUND,
        "delete web manifest: {}",
        response.status()
    );
    Ok(())
}

fn copy_bundle(
    source: &Path,
    out: &Path,
    version: &str,
    digest: wamn_digest::Digest,
) -> anyhow::Result<()> {
    fn copy_files(source: &Path, out: &Path, archive: &Path) -> anyhow::Result<()> {
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            let path = entry.path();
            if path == archive || path == archive.with_file_name("chart.ref") {
                continue;
            }
            let target = out.join(entry.file_name());
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                std::fs::create_dir(&target)?;
                copy_files(&path, &target, archive)?;
            } else {
                ensure!(file_type.is_file(), "expected file at {}", path.display());
                std::fs::copy(path, target)?;
            }
        }
        Ok(())
    }

    // The previous Helm archive and reference are outputs, not inputs to the next package.
    copy_files(source, out, &platform::chart_archive(source, version))?;
    platform::stamp_org(out, None, Some(digest))
}

#[test]
fn console_bundle_preserves_the_source_and_control_image() -> anyhow::Result<()> {
    let source = tempfile::tempdir()?;
    let out = tempfile::tempdir()?;
    let values = Path::new("platform/org/values.yaml");
    let original = b"control:\n  image: control-image\n  platformUi: null\n";
    std::fs::create_dir_all(source.path().join("platform/org"))?;
    std::fs::write(source.path().join(values), original)?;
    let digest = wamn_digest::bytes_sha256(b"console");
    copy_bundle(source.path(), out.path(), "1.0.0", digest)?;

    assert_eq!(std::fs::read(source.path().join(values))?, original);
    let org: Value = serde_saphyr::from_slice(&std::fs::read(out.path().join(values))?)?;
    assert_eq!(org["control"]["image"], "control-image");
    assert_eq!(org["control"]["platformUi"], digest.to_string());
    Ok(())
}

fn deploy_steps(platform_installed: bool) -> &'static [&'static str] {
    if platform_installed {
        &["logs"]
    } else {
        // Deploying the platform also installs the collector.
        &["infrastructure", "platform"]
    }
}

#[test]
fn installed_platform_still_deploys_logs() {
    assert!(deploy_steps(true).contains(&"logs"));
}

/// Create or reuse the cluster and platform, then write the outputs file.
pub async fn run(root: &Path, args: Args, registry_auth_file: Option<&Path>) -> anyhow::Result<()> {
    let (endpoint, object_store) = kind::cluster_resources(root).await?;
    remove_tracker_web_tag(root).await?;
    let directory = root.join(OUTPUTS);
    std::fs::create_dir_all(&directory)?;
    let private = private_directory()?;
    let kubeconfig = private.join("kubeconfig");
    let export = tempfile::NamedTempFile::new_in(&private)?;
    process::run(
        root,
        "kind",
        &[
            "export",
            "kubeconfig",
            "--name",
            kind::CLUSTER,
            "--kubeconfig",
            text(export.path())?,
        ],
    )
    .await?;
    std::fs::set_permissions(export.path(), std::fs::Permissions::from_mode(0o600))?;
    export.persist(&kubeconfig)?;
    let context = kind::context();
    let config = kube::Config::from_custom_kubeconfig(
        Kubeconfig::read_from(&kubeconfig)?,
        &KubeConfigOptions {
            context: Some(context.clone()),
            ..KubeConfigOptions::default()
        },
    )
    .await?;
    let client = kube::Client::try_from(config)?;
    check_network_policy(&client).await?;

    let chart = args
        .chart
        .map(|path| {
            path.canonicalize()
                .with_context(|| format!("resolve bundle {}", path.display()))
        })
        .transpose()?;
    let console = if args.console {
        let source = root.join(platform::APP_CHART);
        let version = wamn_platform_install::release_chart::chart_version(
            chart.as_deref().unwrap_or(&source),
        )?;
        let (base, _) =
            wamn_release::web_artifact::platform_ui::registry_location(REGISTRY_ADDRESS);
        let repository = base
            .strip_prefix(REGISTRY_ADDRESS)
            .context("local UI repository")?;
        remove_web_tag(repository, &version).await?;
        Some((
            platform::publish_ui(root, REGISTRY_ADDRESS, &version).await?,
            version,
        ))
    } else {
        None
    };
    let bundle = if let Some(chart) = chart {
        if let Some((digest, version)) = console {
            let copy = tempfile::Builder::new()
                .prefix("console-")
                .tempdir_in(&directory)?;
            copy_bundle(&chart, copy.path(), &version, digest)?;
            platform::publish_chart(
                root,
                copy.path(),
                REGISTRY_ADDRESS,
                &version,
                registry_auth_file,
            )
            .await?;
            copy.keep()
        } else {
            chart
        }
    } else {
        let out = directory.join("bundle");
        if out.exists() {
            std::fs::remove_dir_all(&out)?;
        }
        platform::build(
            platform::Args {
                registry: REGISTRY_ADDRESS.to_owned(),
                out: out.clone(),
                repository: root.to_owned(),
                stamp_only: false,
                cluster: None,
            },
            registry_auth_file,
            console.map(|(digest, _)| digest),
        )
        .await?;
        out
    };
    kind::provision_platform_stores(root, &client, &bundle.join("platform/logs/files/retention"))
        .await?;
    let platform_values_file = private.join("platform-values.json");
    let (base_domain, oauth_secret) = platform_values(
        &bundle,
        &endpoint,
        object_store.values,
        args.system_database_instances,
        &platform_values_file,
    )?;
    let registry_auth_file = directory.join("registry-auth.json");
    std::fs::write(
        &registry_auth_file,
        serde_json::to_vec(&serde_json::json!({"auths": {REGISTRY_ADDRESS: {}}}))?,
    )?;

    process::run(
        root,
        "cargo",
        &["build", "--locked", "-p", "wamn-cli", "-p", "wamn-edge"],
    )
    .await?;
    let wamn = cargo_metadata::MetadataCommand::new()
        .current_dir(root)
        .no_deps()
        .exec()?
        .target_directory
        .into_std_path_buf()
        .join("debug/wamn");
    ensure!(wamn.is_file(), "wamn is absent at {}", wamn.display());

    let reference = std::fs::read_to_string(bundle.join("chart.ref"))
        .with_context(|| format!("read chart.ref in bundle {}", bundle.display()))?;
    let installed = Api::<ConfigMap>::namespaced(client.clone(), PLATFORM)
        .get_opt("wamn-org-inputs")
        .await?
        .and_then(|map| map.data)
        .and_then(|mut data| data.remove("appChart"));
    let binding = Api::<ValidatingAdmissionPolicyBinding>::all(client.clone())
        .get_opt("wamn-project-operation")
        .await?;
    let denies = binding
        .and_then(|binding| binding.spec)
        .and_then(|spec| spec.validation_actions)
        .is_some_and(|actions| actions == ["Deny"]);
    ensure_release_namespace(&client, HOSTS, PLATFORM_RELEASE, PLATFORM).await?;
    reconcile_object_store_secret(
        &client,
        HOSTS,
        kind::OBJECT_STORE_NAME,
        [
            ("access-key", object_store.access_key),
            ("secret-key", object_store.secret_key),
        ],
    )
    .await?;
    // The kind object store survives cluster replacement. A new database needs an empty archive.
    let clusters = resource(
        client.clone(),
        PLATFORM,
        "postgresql.cnpg.io",
        "v1",
        "Cluster",
        "clusters",
    );
    let system = clusters.get_opt(SYSTEM_CLUSTER).await?;
    if system.is_none() {
        kind::empty_platform_backup_bucket(root).await?;
    }
    let platform_installed = installed.as_deref() == Some(reference.trim())
        && denies
        && system.is_some_and(|cluster| {
            cluster.data["spec"]["instances"] == args.system_database_instances
        });
    for &chart in deploy_steps(platform_installed) {
        let mut command = tokio::process::Command::new(&wamn);
        command
            .current_dir(root)
            .args(["platform", "deploy"])
            .arg(&platform_values_file)
            .arg("--chart")
            .arg(&bundle)
            .args(["--only", chart])
            .env("KUBECONFIG", &kubeconfig)
            .env(REGISTRY_AUTH_FILE_ENV, &registry_auth_file);
        let infrastructure = chart == "infrastructure";
        if infrastructure {
            command.args(["--system-database", "new"]);
        }
        process::execute(&mut command).await?;
        if infrastructure {
            ensure_oauth_key(&client, PLATFORM, &oauth_secret).await?;
        }
    }
    check_startup(&client, &clusters, args.system_database_instances).await?;
    let observer_password = create_observer(&client).await?;
    let observer_password_file = private.join("observer-password");
    let mut file = tempfile::NamedTempFile::new_in(&private)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(observer_password.as_bytes())?;
    file.persist(&observer_password_file)?;

    let outputs = Outputs {
        kubeconfig,
        context,
        bundle,
        wamn,
        xtask: std::env::current_exe()?,
        registry_auth_file,
        registry: REGISTRY_ADDRESS.to_owned(),
        web_address: (Ipv4Addr::LOCALHOST, WEB_PORT).into(),
        object_store_address: kind::OBJECT_STORE_LOCAL_ADDRESS.into(),
        base_domain,
        observer_role: OBSERVER.to_owned(),
        observer_password_file,
        platform_values_file,
    };
    let path = directory.join("cluster.json");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(&serde_json::to_vec_pretty(&outputs)?)?;
    println!("{}", path.display());
    Ok(())
}

pub(super) fn private_directory() -> anyhow::Result<PathBuf> {
    let path = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(path) => PathBuf::from(path),
        None => std::env::home_dir()
            .context("locate the user home directory")?
            .join(".local/state"),
    }
    .join("wamn-journey");
    ensure!(
        path.is_absolute(),
        "journey private state needs an absolute path"
    );
    create_private_directory(&path)?;
    Ok(path)
}

pub(super) fn create_private_directory(path: &Path) -> anyhow::Result<()> {
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)
        .with_context(|| format!("create {}", path.display()))?;
    let metadata =
        std::fs::symlink_metadata(path).with_context(|| format!("inspect {}", path.display()))?;
    ensure!(
        metadata.is_dir()
            && metadata.mode() & 0o7777 == 0o700
            && metadata.uid() == rustix::process::getuid().as_raw(),
        "{} must be a mode 0700 directory owned by the current user",
        path.display()
    );
    Ok(())
}

/// Write the bundle's kind values with the registry and object store addresses.
fn platform_values(
    bundle: &Path,
    endpoint: &kind::RegistryEndpoint,
    storage: serde_json::Map<String, Value>,
    system_database_instances: u32,
    path: &Path,
) -> anyhow::Result<(String, String)> {
    let charts = bundle.join("platform/platform");
    let mut values: Value = serde_saphyr::from_slice_with_options(
        &std::fs::read(charts.join("values-kind.yaml"))?,
        serde_saphyr::options! { with_snippet: false },
    )
    .map_err(|_| anyhow::anyhow!("parse platform values"))?;
    let values = values
        .as_object_mut()
        .context("kind values must be a mapping")?;
    values.insert(
        "registryEndpoint".into(),
        json!({
            "addressType": "IPv4",
            "address": endpoint.address,
            "port": endpoint.port,
        }),
    );
    values.extend(storage);
    values.entry("systemDatabase").or_insert_with(|| json!({}))["instances"] =
        json!(system_database_instances);
    if system_database_instances >= 3 {
        for chart in ["cloudnative-pg", "plugin-barman-cloud"] {
            values.entry(chart).or_insert_with(|| json!({}))["replicaCount"] = json!(2);
        }
        values.entry("control").or_insert_with(|| json!({}))["replicas"] = json!(2);
    }
    let defaults: Value = serde_saphyr::from_slice_with_options(
        &std::fs::read(charts.join("values.yaml"))?,
        serde_saphyr::options! { with_snippet: false },
    )
    .map_err(|_| anyhow::anyhow!("parse platform values"))?;
    let base_domain = values
        .get("platformDomain")
        .unwrap_or(&defaults["platformDomain"])
        .as_str()
        .context("the platform values have no platformDomain")?
        .to_owned();
    let oauth_secret = values
        .get("identity")
        .and_then(|identity| identity.get("oauthSecret"))
        .unwrap_or(&defaults["identity"]["oauthSecret"])
        .as_str()
        .filter(|name| !name.is_empty())
        .context("the platform values have no identity.oauthSecret")?
        .to_owned();
    let file =
        tempfile::NamedTempFile::new_in(path.parent().context("platform values directory")?)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer(file.as_file(), values)?;
    file.persist(path)?;
    Ok((base_domain, oauth_secret))
}

/// Prepare operator inputs for one journey org or environment.
#[derive(Debug, clap::Args)]
pub struct InputArgs {
    /// An org name or an org/env coordinate.
    target: String,
}

pub async fn prepare_inputs(args: InputArgs) -> anyhow::Result<()> {
    let (org, env) = if let Some((org, env)) = args.target.split_once('/') {
        (org.parse::<OrgId>()?, Some(env.parse::<EnvName>()?))
    } else {
        (args.target.parse::<OrgId>()?, None)
    };
    let target = Target::developer(PLATFORM).await?;
    ensure!(
        target.context == kind::context(),
        "journey inputs require the {} context",
        kind::context()
    );
    let client = target.client.client();
    let inputs = Api::<ConfigMap>::namespaced(client.clone(), PLATFORM)
        .get("wamn-org-inputs")
        .await?;
    let inputs = serde_json::to_value(inputs.data.context("wamn-org-inputs has no data")?)?;
    let provider = Provider::from_inputs(&inputs)?;
    ensure!(
        provider == Provider::Kind,
        "journey inputs require a kind platform"
    );
    let registry = field(&inputs, "registry")?
        .split('/')
        .next()
        .unwrap_or_default();
    let pod_registry = provider.pod_registry(&inputs)?;
    let pod_registry = pod_registry
        .as_ref()
        .map_or(registry, |registry| registry.address.as_str());
    let storage = org_release_namespace(org.as_str());
    let (namespace, release) = match &env {
        Some(env) => (name::env_key(&org, env), boundary_release(env)),
        None => (org.to_string(), ORG_RELEASE.to_owned()),
    };
    ensure_release_namespace(&client, &namespace, &release, &storage).await?;
    ensure_secret(
        &client,
        registry_secret(&namespace, registry, pod_registry)?,
    )
    .await?;
    if env.is_some() {
        kind::provision_backup(&crate::root(), &client, &namespace).await?;
        let encryption: Value = serde_json::from_str(field(&inputs, OAUTH_ENCRYPTION_INPUT)?)?;
        if encryption["provider"] == "local" {
            ensure_oauth_key(&client, &namespace, OAUTH_SECRET).await?;
        }
    } else if inputs["logsEnabled"] == "true" {
        let root = crate::root();
        let outputs: Outputs =
            serde_json::from_slice(&std::fs::read(root.join(OUTPUTS).join("cluster.json"))?)?;
        kind::provision_log_reader(
            &root,
            &client,
            &org,
            field(&inputs, "logBucket")?,
            &outputs.bundle.join("platform/logs/files/retention"),
        )
        .await?;
    }
    Ok(())
}

/// Create the workload namespace with the ownership Helm requires for adoption.
pub(crate) async fn ensure_release_namespace(
    client: &kube::Client,
    name: &str,
    release: &str,
    storage: &str,
) -> anyhow::Result<()> {
    let namespaces = Api::<Namespace>::all(client.clone());
    let labels = [("app.kubernetes.io/managed-by".to_owned(), "Helm".to_owned())].into();
    let annotations = [
        ("meta.helm.sh/release-name".to_owned(), release.to_owned()),
        (
            "meta.helm.sh/release-namespace".to_owned(),
            storage.to_owned(),
        ),
    ]
    .into();
    let namespace = Namespace {
        metadata: ObjectMeta {
            name: Some(name.to_owned()),
            labels: Some(labels),
            annotations: Some(annotations),
            ..ObjectMeta::default()
        },
        ..Namespace::default()
    };
    match namespaces.create(&PostParams::default(), &namespace).await {
        Ok(_) => Ok(()),
        Err(error) if status_matches(&error, 409, "AlreadyExists") => {
            let existing = namespaces.get_metadata(name).await?.metadata;
            for (actual, expected) in [
                (existing.labels, namespace.metadata.labels),
                (existing.annotations, namespace.metadata.annotations),
            ] {
                let actual = actual.unwrap_or_default();
                for (key, value) in expected.into_iter().flatten() {
                    ensure!(
                        actual.get(&key) == Some(&value),
                        "namespace {name} is missing Helm ownership {key}={value}"
                    );
                }
            }
            Ok(())
        }
        Err(error) => Err(error).with_context(|| {
            format!("create namespace {name} for Helm release {storage}/{release}")
        }),
    }
}

pub(crate) fn registry_secret(
    namespace: &str,
    registry: &str,
    pod_registry: &str,
) -> anyhow::Result<Secret> {
    let configuration = json!({"auths": {(registry): {}, (pod_registry): {}}});
    Ok(Secret {
        metadata: ObjectMeta {
            name: Some(name::REGISTRY_PULL.to_owned()),
            namespace: Some(namespace.to_owned()),
            ..ObjectMeta::default()
        },
        type_: Some("kubernetes.io/dockerconfigjson".to_owned()),
        data: Some(
            [(
                ".dockerconfigjson".to_owned(),
                k8s_openapi::ByteString(serde_json::to_vec(&configuration)?),
            )]
            .into(),
        ),
        ..Secret::default()
    })
}

async fn ensure_oauth_key(
    client: &kube::Client,
    namespace: &str,
    name: &str,
) -> anyhow::Result<()> {
    let mut key = vec![0_u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut key)?;
    ensure_secret(
        client,
        Secret {
            metadata: ObjectMeta {
                name: Some(name.to_owned()),
                namespace: Some(namespace.to_owned()),
                ..ObjectMeta::default()
            },
            data: Some([("key".to_owned(), k8s_openapi::ByteString(key))].into()),
            ..Secret::default()
        },
    )
    .await
}

pub(crate) async fn reconcile_object_store_secret(
    client: &kube::Client,
    namespace: &str,
    name: &str,
    entries: impl IntoIterator<Item = (&'static str, String)>,
) -> anyhow::Result<()> {
    let secrets = Api::<Secret>::namespaced(client.clone(), namespace);
    let data = Some(
        entries
            .into_iter()
            .map(|(name, value)| (name.to_owned(), k8s_openapi::ByteString(value.into_bytes())))
            .collect(),
    );
    let params = PostParams::default();
    let result = match secrets.get_opt(name).await {
        Ok(Some(mut secret)) if secret.data != data => {
            secret.data = data;
            secrets.replace(name, &params, &secret).await
        }
        Ok(Some(_)) => return Ok(()),
        Ok(None) => {
            let secret = Secret {
                metadata: ObjectMeta {
                    name: Some(name.to_owned()),
                    namespace: Some(namespace.to_owned()),
                    ..ObjectMeta::default()
                },
                data,
                ..Secret::default()
            };
            secrets.create(&params, &secret).await
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(status)) => {
            anyhow::bail!("reconcile Secret {namespace}/{name} (HTTP {})", status.code)
        }
        Err(_) => anyhow::bail!("send the request to reconcile Secret {namespace}/{name}"),
    }
}

/// Preserve the operator's existing input on a retry.
async fn ensure_secret(client: &kube::Client, secret: Secret) -> anyhow::Result<()> {
    let namespace = secret
        .metadata
        .namespace
        .as_deref()
        .context("Secret has no namespace")?;
    let name = secret
        .metadata
        .name
        .as_deref()
        .context("Secret has no name")?;
    let secrets = Api::<Secret>::namespaced(client.clone(), namespace);
    match secrets.create(&PostParams::default(), &secret).await {
        Ok(_) => Ok(()),
        Err(error) if status_matches(&error, 409, "AlreadyExists") => Ok(()),
        Err(kube::Error::Api(status)) => {
            anyhow::bail!(
                "create operator Secret {namespace}/{name} (HTTP {})",
                status.code
            )
        }
        Err(_) => anyhow::bail!("send the request to create operator Secret {namespace}/{name}"),
    }
}

/// Wait until each platform pod is ready, and print each restart with its last reason.
async fn check_startup(
    client: &kube::Client,
    clusters: &Api<kube::core::DynamicObject>,
    instances: u32,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + READY_DEADLINE;
    let nats = nats_stateful_sets(client);
    loop {
        let mut pods = Vec::new();
        for namespace in PLATFORM_RELEASE_NAMESPACES
            .into_iter()
            .chain([HOSTS, "cert-manager"])
        {
            pods.extend(
                Api::<Pod>::namespaced(client.clone(), namespace)
                    .list(&ListParams::default())
                    .await?
                    .items,
            );
        }
        // Job pods finish; they are not services that become ready.
        pods.retain(|pod| {
            !pod.metadata
                .owner_references
                .iter()
                .flatten()
                .any(|owner| owner.kind == "Job")
        });
        let mut waiting: Vec<_> = pods
            .iter()
            .filter(|pod| !is_ready(pod))
            .map(pod_name)
            .collect();
        let system = clusters.get(SYSTEM_CLUSTER).await?;
        let ready = &system.data["status"]["readyInstances"];
        if ready.as_u64() != Some(u64::from(instances)) {
            waiting.push(format!(
                "{PLATFORM}/{SYSTEM_CLUSTER} ({ready}/{instances} instances ready)"
            ));
        }
        let set = nats.get(NATS).await.context("read the NATS StatefulSet")?;
        let replicas = nats_replicas(&set)?;
        if replicas == 0 || !nats_replicas_ready(&set, replicas) {
            let ready = set
                .status
                .and_then(|status| status.ready_replicas)
                .unwrap_or(0);
            waiting.push(format!(
                "{PLATFORM}/{NATS} ({ready}/{replicas} replicas ready)"
            ));
        }
        if waiting.is_empty() {
            for pod in &pods {
                let statuses = pod
                    .status
                    .as_ref()
                    .and_then(|status| status.container_statuses.as_ref());
                for container in statuses.into_iter().flatten() {
                    if container.restart_count > 0 {
                        let reason = container
                            .last_state
                            .as_ref()
                            .and_then(|state| state.terminated.as_ref())
                            .and_then(|terminated| terminated.reason.as_deref())
                            .unwrap_or("unknown");
                        println!(
                            "restart: {} container {} restarted {} times, last reason {reason}",
                            pod_name(pod),
                            container.name,
                            container.restart_count
                        );
                    }
                }
            }
            return Ok(());
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "platform pods never became ready within {} s: {}",
            READY_DEADLINE.as_secs(),
            waiting.join(", ")
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn pod_name(pod: &Pod) -> String {
    format!(
        "{}/{}",
        pod.metadata.namespace.as_deref().unwrap_or_default(),
        pod.metadata.name.as_deref().unwrap_or_default()
    )
}

/// Fail unless the cluster network enforces a NetworkPolicy that denies ingress.
async fn check_network_policy(client: &kube::Client) -> anyhow::Result<()> {
    let namespaces = Api::<Namespace>::all(client.clone());
    let deadline = tokio::time::Instant::now() + NETWORK_DEADLINE;
    // A namespace that an interrupted run left behind is removed first.
    while namespaces.get_opt(NETWORK_CHECK).await?.is_some() {
        namespaces
            .delete(NETWORK_CHECK, &DeleteParams::default())
            .await?;
        ensure!(
            tokio::time::Instant::now() < deadline,
            "namespace {NETWORK_CHECK} was not removed within {} s",
            NETWORK_DEADLINE.as_secs()
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let namespace =
        serde_json::from_value(serde_json::json!({"metadata": {"name": NETWORK_CHECK}}))?;
    namespaces
        .create(&PostParams::default(), &namespace)
        .await?;
    let checked = probe_network_policy(client).await;
    namespaces
        .delete(NETWORK_CHECK, &DeleteParams::default())
        .await?;
    checked
}

/// Connect one etcd pod to another, deny the server's ingress, and see the connection refused.
async fn probe_network_policy(client: &kube::Client) -> anyhow::Result<()> {
    // The etcd image is on the node already and holds both a server and a client.
    let image = Api::<Pod>::namespaced(client.clone(), "kube-system")
        .list(&ListParams::default().labels("component=etcd"))
        .await?
        .items
        .into_iter()
        .find_map(|pod| pod.spec?.containers.into_iter().next()?.image)
        .context("the cluster has no etcd pod")?;
    // A new namespace refuses pods until its default ServiceAccount exists.
    // A watch from resource version 0 first reports the objects that exist.
    let accounts = Api::<k8s_openapi::api::core::v1::ServiceAccount>::namespaced(
        client.clone(),
        NETWORK_CHECK,
    );
    let params = kube::api::WatchParams::default().fields("metadata.name=default");
    tokio::time::timeout(NETWORK_DEADLINE, async {
        let events = accounts.watch(&params, "0").await?;
        let mut events = std::pin::pin!(events);
        while let Some(event) = futures_util::TryStreamExt::try_next(&mut events).await? {
            if matches!(event, kube::api::WatchEvent::Added(_)) {
                return anyhow::Ok(());
            }
        }
        anyhow::bail!("the ServiceAccount watch ended before {NETWORK_CHECK}/default existed")
    })
    .await
    .with_context(|| {
        format!(
            "{NETWORK_CHECK}/default did not exist within {} s",
            NETWORK_DEADLINE.as_secs()
        )
    })??;
    let pods = Api::<Pod>::namespaced(client.clone(), NETWORK_CHECK);
    for name in ["server", "client"] {
        let pod = serde_json::from_value(serde_json::json!({
            "metadata": {"name": name, "labels": {"app": name}},
            "spec": {"containers": [{
                "name": "etcd",
                "image": image,
                "imagePullPolicy": "IfNotPresent",
                "command": [
                    "etcd",
                    "--data-dir=/tmp/etcd",
                    "--listen-client-urls=http://0.0.0.0:2379",
                    "--advertise-client-urls=http://127.0.0.1:2379",
                ],
            }]},
        }))?;
        pods.create(&PostParams::default(), &pod).await?;
    }
    let deadline = tokio::time::Instant::now() + NETWORK_DEADLINE;
    let server = loop {
        let server = pods.get("server").await?;
        let client_ready = is_ready(&pods.get("client").await?);
        if let Some(address) = server
            .status
            .as_ref()
            .and_then(|status| status.pod_ip.clone())
            .filter(|_| is_ready(&server) && client_ready)
        {
            break address;
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "the NetworkPolicy check pods never became ready"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    let endpoint = format!("--endpoints=http://{server}:2379");
    let reach = async || {
        let mut process = pods
            .exec(
                "client",
                [
                    "etcdctl",
                    endpoint.as_str(),
                    "--dial-timeout=2s",
                    "--command-timeout=2s",
                    "endpoint",
                    "health",
                ],
                &AttachParams::default(),
            )
            .await?;
        let status = process.take_status().context("etcdctl exit status")?;
        process.join().await?;
        anyhow::Ok(status.await.and_then(|status| status.status).as_deref() == Some("Success"))
    };
    while !reach().await? {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "the NetworkPolicy check client never reached its server"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let policy: NetworkPolicy = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "deny-server"},
        "spec": {"podSelector": {"matchLabels": {"app": "server"}}, "policyTypes": ["Ingress"]},
    }))?;
    Api::<NetworkPolicy>::namespaced(client.clone(), NETWORK_CHECK)
        .create(&PostParams::default(), &policy)
        .await?;
    let deadline = tokio::time::Instant::now() + NETWORK_DEADLINE;
    while reach().await? {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "the cluster network does not enforce NetworkPolicy: \
             the client still reaches a server whose ingress is denied"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(())
}

fn is_ready(pod: &Pod) -> bool {
    pod.status
        .as_ref()
        .and_then(|status| status.conditions.as_ref())
        .is_some_and(|conditions| {
            conditions
                .iter()
                .any(|condition| condition.type_ == "Ready" && condition.status == "True")
        })
}

/// Create or reset the read-only observer login on the system Cluster, and return its password.
async fn create_observer(client: &kube::Client) -> anyhow::Result<String> {
    let pods = Api::<Pod>::namespaced(client.clone(), PLATFORM);
    let primary = system_primary_pod(&pods).await?;
    let forward = PortForward::start(pods.clone(), &primary, 5432).await?;
    let ca = secret_key(
        client,
        PLATFORM,
        &format!("{SYSTEM_CLUSTER}-server-tls"),
        "ca.crt",
    )
    .await?;
    let admin_tls = format!("{SYSTEM_CLUSTER}-postgres-tls");
    let certificate = secret_key(client, PLATFORM, &admin_tls, "tls.crt").await?;
    let key = secret_key(client, PLATFORM, &admin_tls, "tls.key").await?;
    let server = || {
        PgConnectOptions::new()
            .host("127.0.0.1")
            .port(forward.address.port())
            .ssl_mode(PgSslMode::VerifyFull)
            .ssl_root_cert_from_pem(ca.clone())
    };
    // The system pg_hba admits postgres from 127.0.0.1 to the postgres database only.
    let mut admin = server()
        .username("postgres")
        .database("postgres")
        .ssl_client_cert_from_pem(&certificate)
        .ssl_client_key_from_pem(&key)
        .connect()
        .await
        .context("connect to the system Cluster as its admin")?;
    let mut bytes = [0_u8; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let password = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes);
    let verifier = postgres_protocol::password::scram_sha_256(password.as_bytes());
    let mut transaction = admin.begin().await?;
    sqlx::query(
        "SELECT set_config('wamn.observer_role', $1, true),
                set_config('wamn.observer_verifier', $2, true),
                set_config('wamn.observer_database', $3, true)",
    )
    .bind(OBSERVER)
    .bind(&verifier)
    .bind(SYSTEM_DATABASE)
    .execute(&mut *transaction)
    .await
    .map_err(observer_sql_error)
    .context("set the system observer login inputs")?;
    sqlx::raw_sql(OBSERVER_ROLE_SQL)
        .execute(&mut *transaction)
        .await
        .map_err(observer_sql_error)
        .context("create the system observer role")?;
    transaction.commit().await?;
    let grants = format!(
        "GRANT EXECUTE ON FUNCTION identity.project_admin_grant(uuid,text,text,text),
         identity.project_access_grant(uuid,text,text,text),
         registry.env_worker_login(text,text,text) TO {OBSERVER}"
    );
    let mut process = pods
        .exec(
            &primary,
            [
                "psql",
                "-v",
                "ON_ERROR_STOP=1",
                "-d",
                SYSTEM_DATABASE,
                "-c",
                &grants,
            ],
            &AttachParams::default().container("postgres"),
        )
        .await?;
    let status = process
        .take_status()
        .context("observer grants exit status")?;
    process.join().await?;
    ensure!(
        status.await.and_then(|status| status.status).as_deref() == Some("Success"),
        "the system database refused the read-only observer grants"
    );
    server()
        .username(OBSERVER)
        .password(&password)
        .database(SYSTEM_DATABASE)
        .connect()
        .await
        .with_context(|| format!("the system Cluster refuses {OBSERVER} to {SYSTEM_DATABASE}"))?;
    Ok(password)
}

fn observer_sql_error(error: sqlx::Error) -> anyhow::Error {
    if let Some(database) = error.as_database_error() {
        // PostgreSQL error details can contain the password verifier.
        let code = database.code();
        anyhow::anyhow!(
            "PostgreSQL SQLSTATE {}",
            code.as_deref().unwrap_or("unknown")
        )
    } else {
        error.into()
    }
}

fn text(path: &Path) -> anyhow::Result<&str> {
    path.to_str().context("path is not UTF-8")
}
