//! Install the local kind platform for journey tests and record their inputs.

use crate::journey_support::{
    OUTPUTS, Outputs, PLATFORM, PortForward, SYSTEM_CLUSTER, SYSTEM_DATABASE, secret_key,
    system_primary_pod,
};
use crate::kind::REGISTRY_ADDRESS;
use crate::{kind, platform, process};
use anyhow::{Context as _, ensure};
use k8s_openapi::api::admissionregistration::v1::ValidatingAdmissionPolicyBinding;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Pod, Secret};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use kube::Api;
use kube::api::{AttachParams, DeleteParams, ListParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use sqlx::ConnectOptions as _;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use std::io::{Read as _, Write as _};
use std::net::Ipv4Addr;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The namespaces that the infrastructure and platform charts fill.
const PLATFORM_NAMESPACES: [&str; 3] = [PLATFORM, "hosts", "cert-manager"];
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
}

/// Create or reuse the cluster and platform, then write the outputs file.
pub async fn run(root: &Path, args: Args) -> anyhow::Result<()> {
    let endpoint = kind::create_cluster(root).await?;
    let directory = root.join(OUTPUTS);
    std::fs::create_dir_all(&directory)?;
    let kubeconfig = directory.join("kubeconfig");
    process::run(
        root,
        "kind",
        &[
            "export",
            "kubeconfig",
            "--name",
            kind::CLUSTER,
            "--kubeconfig",
            text(&kubeconfig)?,
        ],
    )
    .await?;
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

    let bundle = if let Some(chart) = args.chart {
        chart
            .canonicalize()
            .with_context(|| format!("resolve bundle {}", chart.display()))?
    } else {
        let out = directory.join("bundle");
        if out.exists() {
            std::fs::remove_dir_all(&out)?;
        }
        platform::run(platform::Args {
            registry: REGISTRY_ADDRESS.to_owned(),
            out: out.clone(),
            repository: root.to_owned(),
            stamp_only: false,
            cluster: None,
        })
        .await?;
        out
    };
    let (values, base_domain, oauth_secret) = platform_values(&bundle, &endpoint, &directory)?;
    let registry_auth_file = directory.join("registry-auth.json");
    std::fs::write(
        &registry_auth_file,
        serde_json::to_vec(&serde_json::json!({"auths": {REGISTRY_ADDRESS: {}}}))?,
    )?;
    ensure_platform_inputs(&client, &oauth_secret).await?;

    process::run(root, "cargo", &["build", "--locked", "-p", "wamn-cli"]).await?;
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
    if installed.as_deref() == Some(reference.trim()) && denies {
        println!("The platform is installed at {}.", reference.trim());
    } else {
        process::execute(
            tokio::process::Command::new(&wamn)
                .current_dir(root)
                .args(["platform", "deploy"])
                .arg(&values)
                .arg("--chart")
                .arg(&bundle)
                .env("KUBECONFIG", &kubeconfig)
                .env("WAMN_REGISTRY_AUTH_FILE", &registry_auth_file),
        )
        .await?;
    }
    check_startup(&client).await?;
    let observer_password = create_observer(&client).await?;

    let outputs = Outputs {
        kubeconfig,
        context,
        bundle,
        wamn,
        registry_auth_file,
        registry: REGISTRY_ADDRESS.to_owned(),
        web_address: (Ipv4Addr::LOCALHOST, WEB_PORT).into(),
        base_domain,
        observer_role: OBSERVER.to_owned(),
        observer_password,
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

/// Write the bundle's kind values with the registry endpoint.
fn platform_values(
    bundle: &Path,
    endpoint: &kind::RegistryEndpoint,
    directory: &Path,
) -> anyhow::Result<(PathBuf, String, String)> {
    let charts = bundle.join("platform/platform");
    let mut values: serde_yaml::Value =
        serde_yaml::from_slice(&std::fs::read(charts.join("values-kind.yaml"))?)?;
    values.apply_merge()?;
    let values = values
        .as_mapping_mut()
        .context("kind values must be a mapping")?;
    values.insert(
        "registryEndpoint".into(),
        serde_yaml::to_value(serde_json::json!({
            "addressType": "IPv4",
            "address": endpoint.address,
            "port": endpoint.port,
        }))?,
    );
    values.insert("projectOperationAdmission".into(), "Deny".into());
    let mut defaults: serde_yaml::Value =
        serde_yaml::from_slice(&std::fs::read(charts.join("values.yaml"))?)?;
    defaults.apply_merge()?;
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
    let path = directory.join("platform-kind.yaml");
    std::fs::write(&path, serde_yaml::to_string(&values)?)?;
    Ok((path, base_domain, oauth_secret))
}

/// Create the platform namespace and the identity encryption key if they are absent.
async fn ensure_platform_inputs(client: &kube::Client, oauth_secret: &str) -> anyhow::Result<()> {
    let namespaces = Api::<Namespace>::all(client.clone());
    if namespaces.get_opt(PLATFORM).await?.is_none() {
        let namespace =
            serde_json::from_value(serde_json::json!({"metadata": {"name": PLATFORM}}))?;
        namespaces
            .create(&PostParams::default(), &namespace)
            .await?;
    }
    let secrets = Api::<Secret>::namespaced(client.clone(), PLATFORM);
    if secrets.get_opt(oauth_secret).await?.is_none() {
        let mut key = [0_u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut key)?;
        let secret = Secret {
            metadata: kube::api::ObjectMeta {
                name: Some(oauth_secret.to_owned()),
                ..kube::api::ObjectMeta::default()
            },
            data: Some(
                [("key".to_owned(), k8s_openapi::ByteString(key.to_vec()))]
                    .into_iter()
                    .collect(),
            ),
            ..Secret::default()
        };
        secrets.create(&PostParams::default(), &secret).await?;
    }
    Ok(())
}

/// Wait until each platform pod is ready, and print each restart with its last reason.
async fn check_startup(client: &kube::Client) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + READY_DEADLINE;
    loop {
        let mut pods = Vec::new();
        for namespace in PLATFORM_NAMESPACES {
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
        let waiting: Vec<_> = pods
            .iter()
            .filter(|pod| !is_ready(pod))
            .map(pod_name)
            .collect();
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
    // The names are constants and the password is URL-safe base64.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DO $$ BEGIN
           IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = '{OBSERVER}') THEN
             CREATE ROLE {OBSERVER};
           END IF;
         END $$;
         ALTER ROLE {OBSERVER} LOGIN BYPASSRLS PASSWORD '{password}';
         ALTER ROLE {OBSERVER} SET default_transaction_read_only = on;
         GRANT pg_read_all_data, pg_read_all_stats TO {OBSERVER};
         GRANT CONNECT ON DATABASE {SYSTEM_DATABASE} TO {OBSERVER};"
    )))
    .execute(&mut admin)
    .await
    .context("create the observer role")?;
    let grants = format!(
        "GRANT EXECUTE ON FUNCTION identity.project_admin_grant(uuid,text,text),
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

fn text(path: &Path) -> anyhow::Result<&str> {
    path.to_str().context("path is not UTF-8")
}
