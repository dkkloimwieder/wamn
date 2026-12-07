//! Local kind cluster, registry, and object store setup.

use crate::process;
use anyhow::{Context as _, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::io::Read as _;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use tokio::process::Command;

pub(crate) const CLUSTER: &str = "wamn-local";
/// The registry address that local tools use.
pub(crate) const REGISTRY_ADDRESS: &str = "localhost:5001";
const REGISTRY_NAME: &str = "wamn-registry";
pub(crate) const OBJECT_STORE_NAME: &str = "wamn-object-store";
pub(crate) const OBJECT_STORE_IMAGE: &str =
    include_str!("../../deploy/kind/object-store-image").trim_ascii();
const OBJECT_STORE_PORT: u16 = 9000;
const OBJECT_STORE_LOCAL_PORT: u16 = 9100;
/// The loopback address that local tools use for S3.
pub(crate) const OBJECT_STORE_LOCAL_ADDRESS: SocketAddrV4 =
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, OBJECT_STORE_LOCAL_PORT);

/// The kubeconfig context that kind writes for the local cluster.
pub(crate) fn context() -> String {
    format!("kind-{CLUSTER}")
}

/// The registry address that the kind nodes and pods reach.
#[derive(Debug)]
pub(crate) struct RegistryEndpoint {
    pub(crate) address: String,
    pub(crate) port: u16,
}

pub(crate) struct ObjectStore {
    pub(crate) values: Value,
    pub(crate) access_key: String,
    pub(crate) secret_key: String,
}

pub async fn create_cluster(root: &Path) -> anyhow::Result<(RegistryEndpoint, ObjectStore)> {
    let clusters = process::output(root, "kind", &["get", "clusters"]).await?;
    if !clusters.lines().any(|cluster| cluster == CLUSTER) {
        process::run(
            root,
            "kind",
            &[
                "create",
                "cluster",
                "--name",
                CLUSTER,
                "--config",
                "deploy/kind/kind-config.yaml",
            ],
        )
        .await?;
    }

    let registry = ensure_registry(root).await?;
    let nodes = process::output(root, "kind", &["get", "nodes", "--name", CLUSTER]).await?;
    ensure!(
        !nodes.trim().is_empty(),
        "kind cluster {CLUSTER} has no nodes"
    );
    let directory = format!("/etc/containerd/certs.d/{REGISTRY_ADDRESS}");
    let endpoint = format!("http://{registry}:5000");
    let hosts = format!(
        "server = \"{endpoint}\"\n[host.\"{endpoint}\"]\n  capabilities = [\"pull\", \"resolve\"]"
    );
    for node in nodes.lines() {
        process::run(
            root,
            "docker",
            &[
                "exec",
                node,
                "sh",
                "-ec",
                r#"if [ ! -f "$1/hosts.toml" ] || [ "$(cat "$1/hosts.toml")" != "$2" ]; then
                       mkdir -p "$1"
                       printf '%s\n' "$2" > "$1/hosts.toml"
                   fi"#,
                "sh",
                &directory,
                &hosts,
            ],
        )
        .await?;
    }
    let address = process::output(
        root,
        "docker",
        &[
            "inspect",
            "--format",
            "{{.NetworkSettings.Networks.kind.IPAddress}}",
            &registry,
        ],
    )
    .await?;
    let address: Ipv4Addr = address
        .trim()
        .parse()
        .context("read the registry address on the kind network")?;
    let endpoint = RegistryEndpoint {
        address: address.to_string(),
        port: 5000,
    };
    let object_store = ensure_object_store(root).await?;
    println!(
        "registryEndpoint:\n  addressType: IPv4\n  address: {}\n  port: {}",
        endpoint.address, endpoint.port
    );
    print!(
        "{}",
        serde_saphyr::to_string(&json!({"objectStore": &object_store.values}))?
    );
    Ok((endpoint, object_store))
}

async fn ensure_registry(root: &Path) -> anyhow::Result<String> {
    let (_, registry_port) = REGISTRY_ADDRESS
        .rsplit_once(':')
        .expect("the local registry address has a port");
    let ids = process::output(root, "docker", &["container", "ls", "--all", "--quiet"]).await?;
    if !ids.trim().is_empty() {
        let mut arguments = vec!["container", "inspect"];
        arguments.extend(ids.split_whitespace());
        let containers: Vec<Value> =
            serde_json::from_str(&process::output(root, "docker", &arguments).await?)?;
        for container in &containers {
            let binds_registry_port = container["HostConfig"]["PortBindings"]["5000/tcp"]
                .as_array()
                .is_some_and(|bindings| {
                    bindings.iter().any(|binding| {
                        binding["HostPort"] == registry_port
                            && matches!(
                                binding["HostIp"].as_str(),
                                Some("" | "127.0.0.1" | "0.0.0.0")
                            )
                    })
                });
            if !binds_registry_port {
                continue;
            }
            let name = container["Name"]
                .as_str()
                .context("read Docker container name")?
                .trim_start_matches('/');
            let image = container["Config"]["Image"]
                .as_str()
                .context("read Docker container image")?;
            let image = image.strip_prefix("docker.io/").unwrap_or(image);
            let image = image.strip_prefix("library/").unwrap_or(image);
            ensure!(
                image.split([':', '@']).next() == Some("registry"),
                "{REGISTRY_ADDRESS} belongs to unrelated container {name}"
            );
            if container["State"]["Running"] != true {
                process::run(root, "docker", &["start", name]).await?;
            }
            if container["NetworkSettings"]["Networks"]["kind"].is_null() {
                process::run(root, "docker", &["network", "connect", "kind", name]).await?;
            }
            return Ok(name.to_owned());
        }
    }

    process::run(
        root,
        "docker",
        &[
            "run",
            "--detach",
            "--name",
            REGISTRY_NAME,
            "--restart=always",
            "--network",
            "kind",
            "--publish",
            &format!("127.0.0.1:{registry_port}:5000"),
            "--env",
            "REGISTRY_STORAGE_DELETE_ENABLED=true",
            "registry:2",
        ],
    )
    .await?;
    Ok(REGISTRY_NAME.into())
}

pub(crate) fn object_store_values(address: Ipv4Addr) -> Value {
    json!({
        "addressType": "IPv4",
        "address": address.to_string(),
        "port": OBJECT_STORE_PORT,
        "egress": [{"cidr": format!("{address}/32"), "port": OBJECT_STORE_PORT}],
    })
}

async fn ensure_object_store(root: &Path) -> anyhow::Result<ObjectStore> {
    let existing = process::output(
        root,
        "docker",
        &[
            "container",
            "ls",
            "--all",
            "--quiet",
            "--filter",
            &format!("name=^/{OBJECT_STORE_NAME}$"),
        ],
    )
    .await?;
    if existing.trim().is_empty() {
        let mut keys = [0_u8; 45];
        std::fs::File::open("/dev/urandom")?
            .read_exact(&mut keys)
            .context("generate object store keys")?;
        let (access_key, secret_key) = keys.split_at(15);
        process::execute(
            Command::new("docker")
                .current_dir(root)
                .args([
                    "run",
                    "--detach",
                    "--name",
                    OBJECT_STORE_NAME,
                    "--restart=always",
                    "--network",
                    "kind",
                    "--publish",
                    &format!("{OBJECT_STORE_LOCAL_ADDRESS}:{OBJECT_STORE_PORT}"),
                    "--volume",
                    &format!("{OBJECT_STORE_NAME}:/data"),
                    "--env",
                    "RUSTFS_ACCESS_KEY",
                    "--env",
                    "RUSTFS_SECRET_KEY",
                    "--env",
                    "RUSTFS_CONSOLE_ENABLE=false",
                    OBJECT_STORE_IMAGE,
                ])
                .env("RUSTFS_ACCESS_KEY", URL_SAFE_NO_PAD.encode(access_key))
                .env("RUSTFS_SECRET_KEY", URL_SAFE_NO_PAD.encode(secret_key)),
        )
        .await?;
    }

    let [container]: [Value; 1] = serde_json::from_str(
        &process::output(root, "docker", &["container", "inspect", OBJECT_STORE_NAME]).await?,
    )
    .context("inspect the object store container")?;
    ensure!(
        container["Config"]["Image"] == OBJECT_STORE_IMAGE,
        "{OBJECT_STORE_NAME} does not use the pinned RustFS image"
    );
    if container["State"]["Running"] != true {
        process::run(root, "docker", &["start", OBJECT_STORE_NAME]).await?;
    }

    let address_args = [
        "inspect",
        "--format",
        "{{with index .NetworkSettings.Networks \"kind\"}}{{.IPAddress}}{{end}}",
        OBJECT_STORE_NAME,
    ];
    let mut address = process::output(root, "docker", &address_args).await?;
    if address.trim().is_empty() {
        process::run(
            root,
            "docker",
            &["network", "connect", "kind", OBJECT_STORE_NAME],
        )
        .await?;
        address = process::output(root, "docker", &address_args).await?;
    }
    let address = address
        .trim()
        .parse()
        .context("read the object store address")?;

    let env = container["Config"]["Env"]
        .as_array()
        .context("read object store environment")?;
    let read_key = |name: &str| {
        env.iter()
            .filter_map(Value::as_str)
            .filter_map(|entry| entry.split_once('='))
            .find_map(|(key, value)| (key == name && !value.is_empty()).then_some(value))
            .map(str::to_owned)
            .with_context(|| format!("{OBJECT_STORE_NAME} has no {name}"))
    };
    let access_key = read_key("RUSTFS_ACCESS_KEY")?;
    let secret_key = read_key("RUSTFS_SECRET_KEY")?;

    process::run(
        root,
        "docker",
        &[
            "exec",
            OBJECT_STORE_NAME,
            "sh",
            "-ec",
            r#"
                curl -fsS --retry 30 --retry-connrefused --retry-max-time 45 --max-time 5 "http://127.0.0.1:$1/health/ready" > /dev/null
                export RC_HOST_local="http://${RUSTFS_ACCESS_KEY}:${RUSTFS_SECRET_KEY}@127.0.0.1:$1"
                rc bucket create --ignore-existing local/wamn-files
                rc bucket create --ignore-existing local/wamn-web
            "#,
            "sh",
            &OBJECT_STORE_PORT.to_string(),
        ],
    )
    .await?;
    Ok(ObjectStore {
        values: object_store_values(address),
        access_key,
        secret_key,
    })
}
