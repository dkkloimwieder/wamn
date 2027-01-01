//! Private Postgres, NATS, and object store servers using the platform images.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Connection as _, PgConnection};
use tempfile::TempDir;
use testcontainers::{
    ContainerAsync, ContainerRequest, GenericImage, ImageExt as _,
    bollard::models::PortBinding,
    core::{CmdWaitFor, ExecCommand, IntoContainerPort as _, WaitFor},
    runners::AsyncRunner as _,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use url::Url;

/// The platform chart directory used by the test fixtures.
pub const PLATFORM_CHART: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/charts/platform");
const PLATFORM_VALUES: &str = include_str!("../../deploy/charts/platform/values.yaml");
const POSTGRES_IMAGE: &str = include_str!("../../deploy/charts/infrastructure/postgres-image");
const POSTGRES_PORT: u16 = 5432;
const OBJECT_STORE_IMAGE: &str = include_str!("../../deploy/kind/object-store-image");
pub const OBJECT_STORE_PORT: u16 = 9000;
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(10);
/// The Secret and key to which identity-service writes the bootstrap operator include.
const OPERATOR_SECRET: (&str, &str) = ("wamn-nats-operator", "operator.conf");

/// Make each directory up to `--`, then start nats-server with the remaining arguments.
const START_NATS: &str = r#"
while [ "$1" != -- ]; do mkdir -p "$1"; shift; done
shift
exec nats-server "$@"
"#;

const START_POSTGRES: &str = r#"
umask 077
data=$(mktemp -d)
initdb --no-sync -D "$data" --username=postgres --auth-host=scram-sha-256 \
    --auth-local=reject --no-locale --encoding=UTF8 --pwfile=/tmp/wamn-password
cat >> "$data/pg_hba.conf" <<'PG_HBA'
hostssl all all all scram-sha-256
hostssl replication all all scram-sha-256
PG_HBA
cat /tmp/wamn-server.crt > "$data/server.crt"
cat /tmp/wamn-server.key > "$data/server.key"
# Keep synchronous commits so logical decoding can read WAL as soon as a commit returns.
exec postgres -D "$data" -h '*' -k '' \
    -c ssl=on -c wal_level=logical -c fsync=off -c full_page_writes=off "$@"
"#;

#[derive(Deserialize)]
struct PlatformValues<'a> {
    #[serde(borrow)]
    nats: NatsValues<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NatsValues<'a> {
    fullname_override: &'a str,
    #[serde(borrow)]
    container: NatsContainerValues<'a>,
}

#[derive(Deserialize)]
struct NatsContainerValues<'a> {
    #[serde(borrow)]
    image: NatsImageValues<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NatsImageValues<'a> {
    full_image_name: &'a str,
}

/// Use the tag and digest from a rendered platform image.
pub fn pinned_image(reference: &str) -> Result<GenericImage> {
    let (tagged, _) = reference
        .split_once("@sha256:")
        .with_context(|| format!("missing digest in platform image {reference}"))?;
    let separator = tagged
        .rfind(':')
        .with_context(|| format!("missing tag in platform image {reference}"))?;
    let (name, tag_and_digest) = reference.split_at(separator);
    Ok(GenericImage::new(name, &tag_and_digest[1..]))
}

/// Publish one container port on a private loopback address.
pub fn publish_on_loopback(image: GenericImage, port: u16) -> ContainerRequest<GenericImage> {
    image
        .with_exposed_port(port.tcp())
        .with_host_config_modifier(move |config| {
            config.publish_all_ports = Some(false);
            config.port_bindings = Some(
                [(
                    port.tcp().to_string(),
                    Some(vec![PortBinding {
                        host_ip: Some("127.0.0.1".into()),
                        host_port: Some("0".into()),
                    }]),
                )]
                .into(),
            );
        })
}

/// A private Postgres server and its TLS trust file, removed on drop.
pub struct Postgres {
    container: ContainerAsync<GenericImage>,
    _cert_directory: TempDir,
    admin_url: Url,
}

impl fmt::Debug for Postgres {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Postgres")
            .field("container_id", &self.container.id())
            .finish_non_exhaustive()
    }
}

/// Route the URL through a relay. Sending false stalls connections until teardown.
/// Sending true restores forwarding for new connections only.
pub async fn relay(url: &mut Url) -> watch::Sender<bool> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = url.socket_addrs(|| None).unwrap()[0];
    url.set_port(Some(listener.local_addr().unwrap().port()))
        .unwrap();
    let (online, state) = watch::channel(true);
    tokio::spawn(async move {
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut state = state.clone();
            let forward = *state.borrow_and_update();
            tokio::spawn(async move {
                if forward {
                    let mut server = TcpStream::connect(upstream).await.unwrap();
                    tokio::select! {
                        biased;
                        _ = state.changed() => {}
                        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => return,
                    }
                }
                // Only new connections recover. Keep this socket open until teardown.
                while state.changed().await.is_ok() {}
                drop(client);
            });
        }
    });
    online
}

/// Start a fresh Postgres server and authenticate over verified TLS.
pub async fn start_postgres() -> Result<Postgres> {
    postgres(&[]).await
}

/// Start Postgres with WAL archiving in the test container.
pub async fn start_postgres_with_archive(command: &str) -> Result<Postgres> {
    postgres(&[
        "-c",
        "archive_mode=on",
        "-c",
        &format!("archive_command={command}"),
    ])
    .await
}

async fn postgres(options: &[&str]) -> Result<Postgres> {
    let password = random_password()?;
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()])?;
    let certificate_pem = certificate.cert.pem();
    let cert_directory = tempfile::tempdir().context("create Postgres certificate directory")?;
    let cert_path = cert_directory.path().join("server.crt");
    std::fs::write(&cert_path, &certificate_pem).context("write Postgres trust certificate")?;

    let image = pinned_image(POSTGRES_IMAGE.trim())?
        .with_entrypoint("/bin/sh")
        .with_wait_for(WaitFor::message_on_stderr(
            "database system is ready to accept connections",
        ));
    let container = publish_on_loopback(image, POSTGRES_PORT)
        .with_copy_to("/tmp/wamn-password", password.as_bytes().to_vec())
        .with_copy_to("/tmp/wamn-server.crt", certificate_pem.into_bytes())
        .with_copy_to(
            "/tmp/wamn-server.key",
            certificate.signing_key.serialize_pem().into_bytes(),
        )
        .with_cmd(
            ["-ec", START_POSTGRES, "postgres"]
                .into_iter()
                .chain(options.iter().copied()),
        )
        .with_startup_timeout(Duration::from_secs(120))
        .start()
        .await
        .context("start the Postgres test container")?;
    let port = container.get_host_port_ipv4(POSTGRES_PORT).await?;
    let mut admin_url = Url::parse(&format!(
        "postgresql://postgres:{password}@127.0.0.1:{port}/postgres"
    ))?;
    admin_url
        .query_pairs_mut()
        .append_pair("sslmode", "verify-full")
        .append_pair(
            "sslrootcert",
            cert_path
                .to_str()
                .context("Postgres certificate path must be UTF-8")?,
        );
    tokio::time::timeout(
        CONNECTION_TIMEOUT,
        PgConnection::connect(admin_url.as_str()),
    )
    .await
    .context("wait for the Postgres test server connection")?
    .context("connect to the Postgres test server")?;

    Ok(Postgres {
        container,
        _cert_directory: cert_directory,
        admin_url,
    })
}

impl Postgres {
    /// Connect as the administrator to the `postgres` database.
    pub fn admin_url(&self) -> &str {
        self.admin_url.as_str()
    }

    /// Build a URL for an existing database and login with the server's TLS settings.
    pub fn database_url(&self, database: &str, login: &str, password: &str) -> Result<Url> {
        let mut url = self.admin_url.clone();
        url.set_username(login)
            .map_err(|()| anyhow!("set Postgres login"))?;
        url.set_password(Some(password))
            .map_err(|()| anyhow!("set Postgres password"))?;
        set_database(&mut url, database);
        Ok(url)
    }

    /// Create an empty database and return its administrator URL.
    pub async fn create_database(&self, name: &str) -> Result<Url> {
        validate_database_name(name)?;
        let mut admin = PgConnection::connect(self.admin_url()).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .execute(&mut admin)
            .await
            .context("create the test database")?;
        let mut url = self.admin_url.clone();
        set_database(&mut url, name);
        Ok(url)
    }
}

/// Start a fresh RustFS server and return its container, loopback URL, and S3 credential.
///
/// # Errors
/// Returns an error if the container fails to start or the test bucket cannot be created.
pub async fn start_object_store(
    bucket: &str,
) -> Result<(ContainerAsync<GenericImage>, Url, String)> {
    let access_key = "wamn-test";
    let mut secret_key = random_password()?;
    // Match the 40-character secret used by the kind store.
    secret_key.truncate(40);
    let image = pinned_image(OBJECT_STORE_IMAGE.trim())?;
    let container = publish_on_loopback(image, OBJECT_STORE_PORT)
        .with_env_var("RUSTFS_ACCESS_KEY", access_key)
        .with_env_var("RUSTFS_SECRET_KEY", &secret_key)
        .with_env_var("RUSTFS_CONSOLE_ENABLE", "false")
        .with_startup_timeout(Duration::from_secs(120))
        .start()
        .await
        .context("start the RustFS test container")?;
    let port = OBJECT_STORE_PORT.to_string();
    let prepare = ExecCommand::new([
        "sh",
        "-ec",
        r#"
        curl -fsS --retry 30 --retry-connrefused --retry-max-time 45 --max-time 5 "http://127.0.0.1:$1/health/ready" > /dev/null
        export RC_HOST_local="http://${RUSTFS_ACCESS_KEY}:${RUSTFS_SECRET_KEY}@127.0.0.1:$1"
        rc bucket create "local/$2"
        "#,
        "sh",
        &port,
        bucket,
    ])
    .with_cmd_ready_condition(CmdWaitFor::exit_code(0));
    tokio::time::timeout(Duration::from_secs(60), container.exec(prepare))
        .await
        .context("wait for the RustFS test server and bucket")?
        .context("prepare the RustFS test bucket")?;
    let host_port = container.get_host_port_ipv4(OBJECT_STORE_PORT).await?;
    let endpoint = Url::parse(&format!("http://127.0.0.1:{host_port}"))?;
    let credential = json!({"ACCESS_KEY_ID": access_key, "ACCESS_SECRET_KEY": secret_key});
    Ok((container, endpoint, credential.to_string()))
}

/// Run an rc script with the RustFS admin credentials confined to the container.
pub fn object_store_admin(script: &str) -> ExecCommand {
    let command = format!(
        r#"
        export RC_HOST_local="http://${{RUSTFS_ACCESS_KEY}}:${{RUSTFS_SECRET_KEY}}@127.0.0.1:{OBJECT_STORE_PORT}"
        {script}"#
    );
    ExecCommand::new(["sh", "-ec", &command]).with_cmd_ready_condition(CmdWaitFor::exit_code(0))
}

/// Create a RustFS user with the supplied policy statements and return its access and secret keys.
///
/// # Errors
/// Returns an error if key generation, user creation or policy setup fails.
pub async fn create_object_store_account(
    rustfs: &ContainerAsync<GenericImage>,
    role: &str,
    statements: Value,
) -> Result<(String, String)> {
    let mut user = random_password()?;
    user.truncate(20);
    let mut secret = random_password()?;
    secret.truncate(32);
    let policy = json!({"Version":"2012-10-17","Statement":statements}).to_string();
    let command = object_store_admin(
        r#"
        printf '%s' "$POLICY" > "/tmp/$ROLE.json"
        rc admin user add local/ "$ACCOUNT" "$SECRET" >/dev/null || exit 11
        rc admin policy create local/ "$ROLE" "/tmp/$ROLE.json" >/dev/null || exit 12
        rc admin policy attach local/ "$ROLE" --user "$ACCOUNT" >/dev/null || exit 13
    "#,
    )
    .with_env_vars([
        ("ACCOUNT", user.as_str()),
        ("SECRET", secret.as_str()),
        ("ROLE", role),
        ("POLICY", &policy),
    ]);
    rustfs
        .exec(command)
        .await
        .with_context(|| format!("create {role}"))?;
    Ok((user, secret))
}

/// Render the platform release with values and optional template paths.
pub fn render_platform_with(values: Value, show_only: &[&str]) -> Result<Vec<Value>> {
    use wamn_platform_install::platform_install::{ChartPhase, write_chart_values};

    let chart = Path::new(PLATFORM_CHART);
    let metadata: Value = serde_saphyr::from_slice(
        &std::fs::read(chart.join("Chart.yaml")).context("read the platform chart metadata")?,
    )?;
    let mut resolved = Vec::new();
    write_chart_values(ChartPhase::Platform(values), &mut resolved)?;
    let entry = json!({
        "chart": chart,
        "version": metadata["version"],
        "name": "wamn",
        "namespace": "platform",
    });
    crate::helm::template_with_values(&entry, &resolved, show_only)
}

/// A private NATS server with the rendered platform configuration, removed on drop.
pub struct Nats {
    container: ContainerAsync<GenericImage>,
    _peers: Vec<ContainerAsync<GenericImage>>,
    _cert_directory: TempDir,
    ca_file: PathBuf,
    url: Url,
}

impl fmt::Debug for Nats {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Nats")
            .field("container_id", &self.container.id())
            .finish_non_exhaustive()
    }
}

impl Nats {
    /// The server's connection URL.
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    /// Stop the server's processes. Its connections stay open.
    ///
    /// # Errors
    /// Returns an error if Docker cannot pause the container.
    pub async fn pause(&self) -> Result<()> {
        self.container.pause().await.context("pause NATS")
    }

    /// Continue a paused server.
    ///
    /// # Errors
    /// Returns an error if Docker cannot continue the container.
    pub async fn unpause(&self) -> Result<()> {
        self.container.unpause().await.context("unpause NATS")
    }

    /// Client options that require TLS and trust only the server's certificate.
    pub fn connect_options(&self) -> async_nats::ConnectOptions {
        // A test binary links more than one rustls provider, so it names one.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        async_nats::ConnectOptions::new()
            .require_tls(true)
            .add_root_certificates(self.ca_file.clone())
    }
}

/// Start the NATS members of the rendered platform chart.
///
/// Each container uses the server's rendered mounts, arguments and environment.
/// The operator Secret holds `operator_include`. The containers share a test
/// certificate and use Docker DNS in place of the Kubernetes headless Service.
pub async fn start_nats(platform: &[Value], operator_include: &str) -> Result<Nats> {
    let values: PlatformValues<'_> = serde_saphyr::from_str(PLATFORM_VALUES)?;
    let image_reference = values.nats.container.image.full_image_name;
    let statefulset = values.nats.fullname_override;
    let spec = &rendered(platform, "StatefulSet", statefulset)?["spec"];
    let replicas = spec["replicas"]
        .as_u64()
        .context("read rendered NATS replica count")?;
    let pod = &spec["template"]["spec"];
    let container = items(pod, "containers")
        .find(|container| container["image"] == image_reference)
        .context("the NATS pod has no container of the platform NATS image")?;

    let cert_directory = tempfile::Builder::new()
        .prefix("wamn-nats-test-")
        .tempdir()
        .context("create NATS certificate directory")?;
    let network = cert_directory
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .context("derive NATS test network name")?;
    let members: Vec<_> = (0..replicas)
        .map(|index| format!("{network}-{index}"))
        .collect();
    let mut names = members.clone();
    let mut route_domain = None;
    for certificate in platform
        .iter()
        .filter(|object| object["kind"] == "Certificate")
    {
        let spec = &certificate["spec"];
        let Some(secret) = spec["secretName"].as_str() else {
            continue;
        };
        if !items(pod, "volumes").any(|volume| volume["secret"]["secretName"] == secret) {
            continue;
        }
        for name in ["dnsNames", "ipAddresses"]
            .into_iter()
            .flat_map(|key| items(spec, key))
        {
            let name = name.as_str().context("Certificate names must be text")?;
            if items(spec, "usages").any(|usage| usage == "client auth")
                && let Some(domain) = name.strip_prefix("*.")
            {
                route_domain = Some(domain);
            }
            names.push(name.to_owned());
        }
    }
    let certificate = rcgen::generate_simple_self_signed(names)?;
    let pem = certificate.cert.pem().into_bytes();
    let key = certificate.signing_key.serialize_pem().into_bytes();
    let ca_file = cert_directory.path().join("ca.crt");
    std::fs::write(&ca_file, &pem).context("write NATS trust certificate")?;

    let mut files = Vec::new();
    let mut directories = Vec::new();
    for mount in items(container, "volumeMounts") {
        let path = text(mount, "mountPath")?;
        let volume = items(pod, "volumes").find(|volume| volume["name"] == mount["name"]);
        if let Some(name) = volume.and_then(|volume| volume["configMap"]["name"].as_str()) {
            let config = rendered(platform, "ConfigMap", name)?;
            for (key, data) in config["data"].as_object().into_iter().flatten() {
                let mut data = data
                    .as_str()
                    .context("ConfigMap data must be text")?
                    .to_owned();
                if replicas > 1 && key == "nats.conf" {
                    let domain = route_domain.context("read the NATS route certificate domain")?;
                    for (index, member) in members.iter().enumerate() {
                        let route = format!("{statefulset}-{index}.{domain}:");
                        ensure!(
                            data.contains(&route),
                            "rendered NATS route for member {index} is missing"
                        );
                        data = data.replace(&route, &format!("{member}:"));
                    }
                }
                files.push((format!("{path}/{key}"), data.into_bytes()));
            }
        } else if let Some(name) = volume.and_then(|volume| volume["secret"]["secretName"].as_str())
        {
            if name == OPERATOR_SECRET.0 {
                files.push((
                    format!("{path}/{}", OPERATOR_SECRET.1),
                    operator_include.as_bytes().to_vec(),
                ));
            } else {
                for (file, data) in [("ca.crt", &pem), ("tls.crt", &pem), ("tls.key", &key)] {
                    files.push((format!("{path}/{file}"), data.clone()));
                }
            }
        } else {
            // emptyDir and volume claim mounts start empty.
            directories.push(path);
        }
    }

    let port = items(container, "ports")
        .find(|port| port["name"] == "nats")
        .and_then(|port| port["containerPort"].as_u64())
        .context("the NATS container has no client port")?;
    let port = u16::try_from(port)?;
    let arguments = items(container, "args")
        .map(|argument| {
            argument
                .as_str()
                .context("container arguments must be text")
        })
        .collect::<Result<Vec<_>>>()?;

    let image = pinned_image(image_reference)?
        .with_entrypoint("/bin/sh")
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"));
    let mut peers = Vec::with_capacity(members.len());
    for (index, member) in members.into_iter().enumerate() {
        let mut request = publish_on_loopback(image.clone(), port).with_cmd(
            ["-ec", START_NATS, "sh"]
                .into_iter()
                .chain(directories.iter().copied())
                .chain(["--"])
                .chain(arguments.iter().copied()),
        );
        if replicas > 1 {
            request = request.with_network(network).with_container_name(member);
        }
        for (path, data) in &files {
            request = request.with_copy_to(path, data.clone());
        }
        let mut environment: Vec<(&str, String)> = Vec::new();
        for variable in items(container, "env") {
            let name = text(variable, "name")?;
            let value = if variable["valueFrom"]["fieldRef"]["fieldPath"] == "metadata.name" {
                format!("{statefulset}-{index}")
            } else {
                let value = text(variable, "value")?;
                environment
                    .iter()
                    .fold(value.to_owned(), |value, (name, known)| {
                        value.replace(&format!("$({name})"), known)
                    })
            };
            environment.push((name, value));
        }
        for (name, value) in environment {
            request = request.with_env_var(name, value);
        }
        peers.push(
            request
                .with_startup_timeout(Duration::from_secs(120))
                .start()
                .await
                .context("start the NATS test container")?,
        );
    }
    let container = peers
        .pop()
        .context("the rendered NATS StatefulSet has no members")?;
    let host_port = container.get_host_port_ipv4(port).await?;
    Ok(Nats {
        container,
        _peers: peers,
        _cert_directory: cert_directory,
        ca_file,
        url: Url::parse(&format!("nats://127.0.0.1:{host_port}"))?,
    })
}

fn rendered<'a>(platform: &'a [Value], type_: &str, name: &str) -> Result<&'a Value> {
    platform
        .iter()
        .find(|object| object["kind"] == type_ && object["metadata"]["name"] == name)
        .with_context(|| format!("the platform chart renders no {type_} {name}"))
}

fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("rendered field {key} must be text"))
}

fn set_database(url: &mut Url, name: &str) {
    url.path_segments_mut()
        .expect("Postgres URL permits a database path")
        .clear()
        .push(name);
}

pub(crate) fn validate_database_name(name: &str) -> Result<()> {
    ensure!(
        name.len() <= 63
            && name.starts_with(|letter: char| letter.is_ascii_lowercase())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'),
        "the test database name must be a lowercase SQL identifier"
    );
    Ok(())
}

pub(crate) fn random_password() -> Result<String> {
    let random = ring::rand::generate::<[u8; 24]>(&ring::rand::SystemRandom::new())
        .map_err(|_| anyhow!("generate test password"))?;
    Ok(hex::encode(random.expose()))
}
