//! Local kind cluster, registry, and object store setup.

use crate::{
    journey_cluster::{ensure_release_namespace, reconcile_object_store_secret},
    journey_support::PLATFORM,
    process,
};
use anyhow::{Context as _, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::io::Read as _;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::process::Stdio;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use wamn_platform_install::{
    install::{LOGS, LOGS_READER, LOGS_WRITER, READER_KEY, WRITER_KEYS},
    platform_install::PLATFORM_RELEASE,
};

pub(crate) const CLUSTER: &str = "wamn-local";
/// The registry address that local tools use.
pub(crate) const REGISTRY_ADDRESS: &str = "localhost:5001";
const REGISTRY_NAME: &str = "wamn-registry";
pub(crate) const OBJECT_STORE_NAME: &str = "wamn-object-store";
pub(crate) const OBJECT_STORE_IMAGE: &str =
    include_str!("../../deploy/kind/object-store-image").trim_ascii();
const BACKUPS: &str = "wamn-backups";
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
    pub(crate) values: serde_json::Map<String, Value>,
    pub(crate) access_key: String,
    pub(crate) secret_key: String,
}

pub async fn create_cluster(root: &Path) -> anyhow::Result<(RegistryEndpoint, ObjectStore)> {
    let resources = cluster_resources(root).await?;
    let config = process::output(root, "kind", &["get", "kubeconfig", "--name", CLUSTER]).await?;
    let config = kube::Config::from_custom_kubeconfig(
        kube::config::Kubeconfig::from_yaml(&config)?,
        &kube::config::KubeConfigOptions {
            context: Some(context()),
            ..Default::default()
        },
    )
    .await?;
    let client = kube::Client::try_from(config)?;
    provision_platform_stores(
        root,
        &client,
        &root.join("deploy/charts/logs/files/retention"),
    )
    .await?;
    Ok(resources)
}

/// Preflight needs the endpoints without rotating the collector credentials.
pub(crate) async fn cluster_resources(
    root: &Path,
) -> anyhow::Result<(RegistryEndpoint, ObjectStore)> {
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
    print!("{}", serde_saphyr::to_string(&object_store.values)?);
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

pub(crate) fn storage_values(address: Ipv4Addr) -> serde_json::Map<String, Value> {
    let backup = json!({
        "bucketPrefix": BACKUPS,
        "provider": "s3",
        "endpoint": format!("http://{address}:{OBJECT_STORE_PORT}"),
        "secret": BACKUPS,
    });
    [
        ("objectStore".into(), object_store_values(address)),
        ("postgres".into(), json!({"backup": backup})),
    ]
    .into_iter()
    .collect()
}

fn object_store_values(address: Ipv4Addr) -> Value {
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
        values: storage_values(address),
        access_key,
        secret_key,
    })
}

fn retention_periods(retention: &Path) -> anyhow::Result<std::collections::BTreeSet<u32>> {
    let text = std::fs::read_to_string(retention)
        .with_context(|| format!("read {}", retention.display()))?;
    let days = wamn_log_event::parse_retention(&text)
        .with_context(|| format!("invalid retention policy in {}", retention.display()))?;
    Ok(days.into_values().collect())
}

pub(crate) async fn provision_platform_stores(
    root: &Path,
    client: &kube::Client,
    retention: &Path,
) -> anyhow::Result<()> {
    ensure_release_namespace(
        client,
        PLATFORM,
        crate::preflight::INFRASTRUCTURE_RELEASE,
        PLATFORM,
    )
    .await?;
    provision_backup(root, client, PLATFORM).await?;
    ensure_release_namespace(client, LOGS, PLATFORM_RELEASE, PLATFORM).await?;
    let rules: Vec<_> = retention_periods(retention)?
        .into_iter()
        .map(|days| {
            json!({
                "id": format!("logs-{days}"),
                "prefix": format!("logs/retention={days}d/"),
                "status": "Enabled",
                "expiration": {"days": days}
            })
        })
        .collect();
    let rules = json!({"rules": rules});
    let policy = json!({"Version":"2012-10-17","Statement":[{
        "Effect":"Allow", "Action":["s3:PutObject"], "Resource":[format!("arn:aws:s3:::{LOGS}/logs/*")]
    }]});
    let prefix = "wamnlog-";
    let (account, secret) =
        store_account(root, prefix, LOGS_WRITER, Some(LOGS), &policy, Some(&rules)).await?;
    // Include the original fixed account and any writers left by interrupted runs.
    let original = URL_SAFE_NO_PAD.encode(&wamn_digest::sha256(LOGS_WRITER.as_bytes())[..15]);
    let keep = format!("{account}\n{original}\n");
    reconcile_object_store_secret(
        client,
        LOGS,
        LOGS_WRITER,
        WRITER_KEYS.into_iter().zip([account, secret]),
    )
    .await?;
    remove_old_accounts(root, prefix, &keep).await
}

pub(crate) async fn provision_log_reader(
    root: &Path,
    client: &kube::Client,
    org: &wamn_registry::OrgId,
    bucket: &str,
    retention: &Path,
) -> anyhow::Result<()> {
    let prefixes: Vec<_> = retention_periods(retention)?
        .into_iter()
        .map(|days| format!("logs/retention={days}d/apps/org={org}/*"))
        .collect();
    let arn = format!("arn:aws:s3:::{bucket}");
    let objects: Vec<_> = prefixes
        .iter()
        .map(|prefix| format!("{arn}/{prefix}"))
        .collect();
    let policy = json!({"Version":"2012-10-17","Statement":[
        {"Effect":"Allow","Action":["s3:GetObject"],"Resource":objects},
        {"Effect":"Allow","Action":["s3:ListBucket"],"Resource":[arn],
         "Condition":{"StringLike":{"s3:prefix":prefixes}}}
    ]});
    // Keep the 20-character account name specific to this org across rotations.
    let prefix = format!(
        "r{}",
        URL_SAFE_NO_PAD.encode(&wamn_digest::sha256(org.as_str().as_bytes())[..8])
    );
    let (account, secret) = store_account(
        root,
        &prefix,
        &format!("{LOGS_READER}-{org}"),
        None,
        &policy,
        None,
    )
    .await?;
    let key = json!({"ACCESS_KEY_ID":account,"ACCESS_SECRET_KEY":secret}).to_string();
    reconcile_object_store_secret(client, org.as_str(), LOGS_READER, [(READER_KEY, key)]).await?;
    remove_old_accounts(root, &prefix, &format!("{account}\n\n")).await
}

/// Return the kind backup bucket and its RustFS policy statements.
pub fn backup_access(namespace: &str) -> (String, Value) {
    let bucket = wamn_registry::name::backup_bucket(BACKUPS, namespace);
    let arn = format!("arn:aws:s3:::{bucket}");
    let statements = json!([
        {"Effect":"Allow","Action":["s3:ListBucket","s3:GetBucketLocation","s3:ListBucketMultipartUploads"],
         "Resource":[arn]},
        {"Effect":"Allow","Action":["s3:GetObject","s3:PutObject","s3:DeleteObject",
            "s3:AbortMultipartUpload","s3:ListMultipartUploadParts"],"Resource":[format!("{arn}/*")]}
    ]);
    (bucket, statements)
}

pub(crate) async fn empty_platform_backup_bucket(root: &Path) -> anyhow::Result<()> {
    let (bucket, _) = backup_access(PLATFORM);
    store_admin(
        root,
        r#"
            export RC_HOST_local="http://${RUSTFS_ACCESS_KEY}:${RUSTFS_SECRET_KEY}@127.0.0.1:$1"
            rc object remove "local/$2/" --recursive --force --versions
        "#,
        &[&bucket],
        "",
    )
    .await
    .context("empty the platform backup bucket")
}

pub(crate) async fn provision_backup(
    root: &Path,
    client: &kube::Client,
    namespace: &str,
) -> anyhow::Result<()> {
    let (bucket, statements) = backup_access(namespace);
    ensure!(
        bucket.len() <= 63,
        "PostgreSQL backup bucket exceeds 63 bytes"
    );
    let policy = json!({"Version":"2012-10-17","Statement":statements});
    let prefix = format!(
        "b{}",
        URL_SAFE_NO_PAD.encode(&wamn_digest::sha256(bucket.as_bytes())[..8])
    );
    let (account, secret) =
        store_account(root, &prefix, &bucket, Some(&bucket), &policy, None).await?;
    let keep = format!("{account}\n\n");
    reconcile_object_store_secret(
        client,
        namespace,
        BACKUPS,
        [("ACCESS_KEY_ID", account), ("ACCESS_SECRET_KEY", secret)],
    )
    .await?;
    remove_old_accounts(root, &prefix, &keep).await
}

async fn store_account(
    root: &Path,
    prefix: &str,
    name: &str,
    bucket: Option<&str>,
    policy: &Value,
    lifecycle: Option<&Value>,
) -> anyhow::Result<(String, String)> {
    let mut bytes = [0; 39];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut account = format!("{prefix}{}", URL_SAFE_NO_PAD.encode(&bytes[..9]));
    account.truncate(20);
    let secret = URL_SAFE_NO_PAD.encode(&bytes[9..]);
    store_admin(
        root,
        r#"
            read -r account
            read -r secret
            export RC_HOST_local="http://${RUSTFS_ACCESS_KEY}:${RUSTFS_SECRET_KEY}@127.0.0.1:$1"
            dir=$(mktemp -d)
            trap 'rm -rf "$dir"' EXIT
            if [ -n "$2" ]; then
                rc bucket create --ignore-existing "local/$2"
            fi
            if [ -n "$3" ]; then
                printf '%s' "$3" > "$dir/rules.json"
                rc ilm rule import "local/$2" "$dir/rules.json"
            fi
            printf '%s' "$4" > "$dir/policy.json"
            rc admin policy create local/ "$5" "$dir/policy.json"
            rc admin user add local/ -- "$account" "$secret"
            rc admin policy attach local/ "$5" --user "$account"
        "#,
        &[
            bucket.unwrap_or_default(),
            &lifecycle.map_or_else(String::new, Value::to_string),
            &policy.to_string(),
            name,
        ],
        &format!("{account}\n{secret}\n"),
    )
    .await
    .context("configure RustFS account")?;
    Ok((account, secret))
}

async fn remove_old_accounts(root: &Path, prefix: &str, input: &str) -> anyhow::Result<()> {
    store_admin(
        root,
        r#"
        read -r current
        read -r original
        export RC_HOST_local="http://${RUSTFS_ACCESS_KEY}:${RUSTFS_SECRET_KEY}@127.0.0.1:$1"
        users=$(rc admin user ls local/ --json)
        previous=$(printf '%s' "$users" | jq -r --arg original "$original" --arg prefix "$2" '
            .users[].accessKey | select(. == $original or (startswith($prefix) and test("^[A-Za-z0-9_-]{20}$")))
        ')
        for user in $previous; do
            if [ "$user" != "$current" ]; then
                rc admin user rm local/ -- "$user"
            fi
        done
    "#,
        &[prefix],
        input,
    )
    .await
    .context("remove previous RustFS accounts")
}

async fn store_admin(root: &Path, script: &str, args: &[&str], input: &str) -> anyhow::Result<()> {
    let mut child = Command::new("docker")
        .current_dir(root)
        .args([
            "exec",
            "-i",
            OBJECT_STORE_NAME,
            "sh",
            "-ec",
            script,
            "sh",
            &OBJECT_STORE_PORT.to_string(),
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    child
        .stdin
        .take()
        .context("open RustFS admin input")?
        .write_all(input.as_bytes())
        .await?;
    ensure!(
        child.wait().await?.success(),
        "RustFS administration failed"
    );
    Ok(())
}

#[test]
fn collector_uses_the_kind_store_and_api_destinations() -> anyhow::Result<()> {
    use wamn_platform_install::install::logs_values;

    let charts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/charts");
    let mut values: Value =
        serde_saphyr::from_slice(&std::fs::read(charts.join("platform/values-kind.yaml"))?)?;
    let api = [json!({"cidr": "10.96.0.1/32", "port": 443})];
    let address = Ipv4Addr::new(172, 18, 0, 4);
    values["objectStore"] = object_store_values(address);
    let logs = logs_values(&charts, &values, &api)?.context("kind enables log collection")?;
    assert_eq!(
        logs["objectStore"]["endpoint"],
        format!("http://{address}:{OBJECT_STORE_PORT}")
    );
    assert_eq!(logs["objectStore"]["bucket"], LOGS);
    assert_eq!(logs["clusterName"], CLUSTER);
    assert_eq!(logs["egress"], values["objectStore"]["egress"]);
    assert_eq!(logs["apiServer"], json!(api));
    assert_eq!(
        logs["buffer"]["storeDirLimitSize"],
        values["logs"]["storeDirLimitSize"]
    );
    Ok(())
}
