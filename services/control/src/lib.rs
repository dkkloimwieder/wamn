//! Authenticated org administration without a guest runtime.

mod body;
mod connection_health;
mod connections;
mod control_route;
mod control_sql;
mod env_status;
mod execution;
pub mod first_owner;
mod host_route;
pub mod log_read;
mod paging;
pub mod platform;
mod platform_event;
mod project_login;
mod retention;
mod writer;

use std::{
    net::SocketAddr,
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, ensure};
use host_route::{HostRouteDelivery, HostRouteHandlers};
use hyper::{Method, Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Deserialize;
use tokio::sync::Semaphore;
use tracing::Instrument as _;
use wamn_authentication::route_authentication::ControlRouteAuthenticator;
use wamn_env::database_files::DatabaseFiles;
use wamn_env::env::Platform;
use wamn_platform_install::org::TraceSettings;
use wamn_identity_client::{IDENTITY_CA, users::UserClient};
use wamn_platform_install::org::WorkloadNetwork;
use wamn_platform_install::release_chart::{PodRegistry, registry_uses_http};
use wamn_postgres::database::{ConnectionConfig, SecretRef, credential_directory};
use writer::Writer;

const HTTP_PORT: u16 = 8080;
const MAX_CONNECTIONS: usize = 256;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
const HTTP_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
const OAUTH_STATE_KEY: &str = "/etc/wamn/oauth-state/key";
const REGISTRY_AUTH_FILE: &str = "/credentials/registry/config.json";
/// Path to the mounted control configuration.
pub const SETTINGS_FILE: &str = "/etc/wamn/control/settings.json";

/// Public component configuration. Database passwords stay in CNPG Secrets.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub org: wamn_registry::OrgId,
    pub public_origin: String,
    database: Option<ControlDatabase>,
    pub apply_database: Option<ConnectionConfig>,
    pub apply_transaction_host: Option<String>,
    pub identity_issuer: String,
    pub nats_url: String,
    pub nats_members: NonZeroU32,
    /// The org's package and application component origin.
    pub registry: String,
    /// The shared integration origin from the platform installation.
    pub platform_registry: String,
    /// The registry address that pods use on kind.
    pub pod_registry: Option<PodRegistry>,
    pub worker_image: String,
    pub chart: PathBuf,
    #[serde(default)]
    pub registry_token_metadata: bool,
    #[serde(default)]
    pub oci_ca_paths: Vec<PathBuf>,
    pub workload_network: WorkloadNetwork,
    /// Whether project databases and environment hosts run on the nodes of their role.
    #[serde(default)]
    pub node_roles: bool,
    /// Core instances that each environment host pod admits at once. None keeps the host default.
    pub host_core_instances: Option<NonZeroU32>,
    /// WAL thresholds and sampling interval for each host.
    pub host_capture_throttle: Option<serde_json::Value>,
    /// Platform object store settings for environment host releases.
    pub object_store: Option<serde_json::Value>,
    pub log_store: Option<log_read::LogStore>,
    pub oauth_encryption: Option<wamn_envelope::encryption::Configuration>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlDatabase {
    host: String,
    port: u16,
    database: String,
    credential_root: PathBuf,
    credentials: SecretRef,
    server_ca: SecretRef,
}

impl Configuration {
    /// Read one installer-owned configuration before accepting requests.
    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("read control settings {}", path.display()))?;
        let config: Self = serde_json::from_slice(&bytes).context("decode control settings")?;
        let (_, digest) = config
            .worker_image
            .rsplit_once('@')
            .context("worker image must be pinned")?;
        digest.parse::<wamn_digest::Digest>()?;
        Ok(config)
    }

    fn worker(&self) -> wamn_kubernetes::job::Worker {
        wamn_kubernetes::job::Worker {
            image: self.worker_image.clone(),
            configuration: wamn_registry::name::control_settings(&self.org),
            service_account: wamn_platform_install::env_install::ENV_ACCOUNT.into(),
        }
    }

    fn apply_transaction_database(
        &self,
        database: &wamn_postgres::database::ConnectionConfig,
    ) -> anyhow::Result<String> {
        let host = self
            .apply_transaction_host
            .as_deref()
            .context("worker transaction Pooler hostname is absent")?;
        let mut connection = database.clone();
        host.clone_into(&mut connection.host);
        connection.to_json()
    }

    fn platform(
        &self,
        database: &wamn_postgres::database::ConnectionConfig,
        namespace: &str,
        database_files: DatabaseFiles,
        tracing: TraceSettings,
    ) -> anyhow::Result<Platform> {
        let insecure_registry = registry_uses_http(&self.registry, self.pod_registry.as_ref());
        let (package_base, _) = wamn_registry::org_artifact_bases(&self.registry);
        Ok(Platform {
            system_database_url: database.to_json()?,
            system_transaction_url: self.apply_transaction_database(database)?,
            database_files,
            cluster: Arc::new(wamn_kubernetes::Target::in_cluster(namespace)?),
            chart_reference: self.chart.clone(),
            selected_chart: None,
            pod_registry: self.pod_registry.clone(),
            packages: std::sync::Arc::new(wamn_release::deploy_packages::DeployPackages {
                registry_token_metadata: self.registry_token_metadata,
                registry_auth_file: REGISTRY_AUTH_FILE.into(),
                insecure_registry,
                oci_ca_paths: self.oci_ca_paths.clone(),
            }),
            package_artifact_base: Some(package_base),
            identity_issuer: self.identity_issuer.clone(),
            nats_url: self.nats_url.clone(),
            nats_members: self.nats_members,
            workload_network: self.workload_network.clone(),
            node_roles: self.node_roles,
            host_core_instances: self.host_core_instances,
            host_capture_throttle: self.host_capture_throttle.clone(),
            object_store: self.object_store.clone(),
            host_tracing: tracing,
            oauth_encryption: self.oauth_encryption.clone(),
        })
    }
}

async fn wait_for_system_schema(
    database: &str,
    org: &wamn_registry::OrgId,
) -> anyhow::Result<sqlx::PgConnection> {
    tokio::time::timeout(Duration::from_mins(5), async {
        loop {
            let ready = tokio::time::timeout(Duration::from_secs(5), async {
                let mut connection = wamn_postgres::connect(database).await?;
                if crate::control_sql::platform_domain(&mut connection)
                    .await?
                    .is_none()
                {
                    return Ok(None);
                }
                let login_matches = sqlx::query_scalar::<_, bool>(
                    "SELECT session_user::text = registry.control_login($1)",
                )
                .bind(org.as_str())
                .fetch_one(&mut connection)
                .await?;
                Ok::<_, anyhow::Error>(Some((connection, login_matches)))
            })
            .await;
            if let Ok(Ok(Some((connection, login_matches)))) = ready {
                ensure!(
                    login_matches,
                    "control database login does not match the org"
                );
                return Ok(connection);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .context("wait for system schema timed out")?
}

/// Serve org routes on native HTTP and drain active requests on shutdown.
pub async fn serve(mut config: Configuration, tracing: TraceSettings) -> anyhow::Result<()> {
    let retention = wamn_log_event::parse_retention(
        &tokio::fs::read_to_string("/etc/wamn/log_retention")
            .await
            .context("read log retention")?,
    )
    .context("invalid log retention table")?;
    let state_key = wamn_key::read_key(Path::new(OAUTH_STATE_KEY))
        .with_context(|| format!("read OAuth state key at {OAUTH_STATE_KEY}"))?;
    let identity_ca = Path::new(IDENTITY_CA);
    let database = config
        .database
        .take()
        .context("control database configuration is absent")?;
    ensure!(
        database.credentials.namespace == config.org && database.server_ca.namespace == config.org,
        "control database credentials must belong to the org namespace"
    );
    let directory = credential_directory(&database.credential_root, &database.credentials.name)?;
    let username = tokio::fs::read_to_string(directory.join("username"))
        .await
        .context("read the control database username")?
        .trim()
        .parse()?;
    let database = ConnectionConfig {
        host: database.host,
        port: database.port,
        database: database.database,
        username,
        credential_root: database.credential_root,
        credentials: database.credentials,
        server_ca: database.server_ca,
    }
    .to_json()?;
    let writer = wait_for_system_schema(&database, &config.org).await?;
    // These four SQLx clients share the control transaction Pooler's backends.
    let pool = wamn_postgres::pool(&database, 3).await?;
    let kubernetes = wamn_kubernetes_client::client::KubernetesApi::in_cluster()?;
    let logins = Arc::new(project_login::ProjectLogins::new(
        kubernetes.clone(),
        pool.clone(),
        config.org.clone(),
    ));
    let verifier = wamn_authentication::access_token::org_access_token_verifier(
        &config.identity_issuer,
        &config.org,
        identity_ca,
    )?;
    let oauth = config
        .oauth_encryption
        .as_ref()
        .map(|configuration| {
            let envelope = match configuration {
                wamn_envelope::encryption::Configuration::Local => None,
                wamn_envelope::encryption::Configuration::Gcp { project, region } => {
                    Some(Arc::new(wamn_key::from_kms(project, region)?))
                }
            };
            control_route::oauth_authorization::Authorization::new(
                &config.public_origin,
                envelope,
                state_key,
            )
            .map(Arc::new)
        })
        .transpose()?;
    let transport = Arc::new(wamn_http::transport::HttpTransport::new()?);
    let handlers = Arc::new(HostRouteDelivery::new(HostRouteHandlers {
        control: pool.clone(),
        writer: Writer::new(database, writer),
        identity: UserClient::new(&config.identity_issuer, identity_ca)?,
        issuer: config.identity_issuer.clone(),
        logins: Arc::clone(&logins),
        org: config.org.clone(),
        control_authenticator: ControlRouteAuthenticator::new(verifier),
        worker: config.worker(),
        log_reader: Arc::new(log_read::Reader::new(log_read::Settings::default())),
        log_store: config.log_store,
        retention,
        worker_tracing: tracing,
        kubernetes: kubernetes.clone(),
        registry_token_metadata: config.registry_token_metadata,
        connection_health: connection_health::ConnectionHealth::new(transport),
        oauth: oauth.as_ref().map(Arc::clone),
    }));
    let listener =
        tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], HTTP_PORT))).await?;
    let mut maintenance = tokio::task::JoinSet::new();
    let retention_logins = Arc::clone(&logins);
    maintenance.spawn(async move {
        let mut ticks = tokio::time::interval(std::time::Duration::from_secs(60));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut history = retention::HistoryPositions::default();
        loop {
            ticks.tick().await;
            if let Err(error) = retention::identities(
                &pool,
                &config.org,
                &config.identity_issuer,
                &mut history,
                |triple, instance| {
                    let logins = &retention_logins;
                    async move {
                        let login = logins.login(&triple, &instance).await;
                        (triple, instance, login)
                    }
                },
            )
            .await
            {
                tracing::warn!(%error, "project database maintenance failed");
            }
        }
    });
    let mut connections = tokio::task::JoinSet::new();
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let shutdown = shutdown();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            signal = &mut shutdown => { signal?; break; }
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(error) = result { tracing::warn!(%error, "control connection failed"); }
            }
            (accepted, permit) = async {
                let permit = Arc::clone(&permits).acquire_owned().await
                    .expect("the connection limit stays open while the server runs");
                (listener.accept().await, permit)
            } => {
                let (stream, _) = match accepted {
                    Ok(connection) => connection,
                    Err(error) => {
                        tracing::warn!(%error, "could not accept control connection");
                        tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                        continue;
                    }
                };
                let handlers = Arc::clone(&handlers);
                let oauth = oauth.as_ref().map(Arc::clone);
                let logins = Arc::clone(&logins);
                connections.spawn(async move {
                    let _permit = permit;
                    let service = hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                        let handlers = Arc::clone(&handlers);
                        let oauth = oauth.as_ref().map(Arc::clone);
                        let logins = Arc::clone(&logins);
                        async move {
                            if let Some(response) = readiness_response(&request) {
                                return Ok(response);
                            }
                            let request = body::incoming(request);
                            let span = tracing::info_span!(
                                "control request",
                                otel.kind = "server",
                                http.route = tracing::field::Empty,
                                http.response.status_code = tracing::field::Empty,
                            );
                            async {
                                let response = if request.uri().path() == "/oauth/callback" && let Some(oauth) = oauth {
                                    tracing::Span::current().record("http.route", "/oauth/callback");
                                    control_route::oauth_callback::response(&oauth, &logins, request).await
                                } else { handlers.http(request).await };
                                tracing::Span::current().record("http.response.status_code", response.status().as_u16());
                                Ok::<_, std::convert::Infallible>(response)
                            }.instrument(span).await
                        }
                    });
                    if let Err(error) = hyper::server::conn::http1::Builder::new()
                        .keep_alive(false)
                        .timer(TokioTimer::new())
                        .header_read_timeout(HEADER_READ_TIMEOUT)
                        .serve_connection(TokioIo::new(stream), service).await {
                        tracing::debug!(%error, "control HTTP connection ended");
                    }
                });
            }
        }
    }
    maintenance.shutdown().await;
    let drain = async { while connections.join_next().await.is_some() {} };
    if tokio::time::timeout(HTTP_DRAIN_TIMEOUT, drain)
        .await
        .is_err()
    {
        connections.abort_all();
    }
    Ok(())
}

fn readiness_response<B>(request: &Request<B>) -> Option<Response<body::HttpBody>> {
    if request.method() != Method::GET
        || request.uri().path() != "/readyz"
        || request.uri().query().is_some()
    {
        return None;
    }
    let mut response = Response::new(body::full(bytes::Bytes::from_static(b"ok\n")));
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("text/plain"),
    );
    Some(response)
}

async fn shutdown() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! { result = tokio::signal::ctrl_c() => result, _ = terminate.recv() => Ok(()) }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

#[cfg(test)]
mod tests {
    use hyper::{Method, Request, StatusCode};

    use super::readiness_response;

    #[test]
    fn readiness_get_succeeds_without_credentials() {
        let request = Request::get("/readyz").body(()).unwrap();
        let response = readiness_response(&request).expect("serve the readiness probe");
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn readiness_matches_only_get_on_the_probe_path_without_a_query() {
        for (method, path) in [
            (Method::POST, "/readyz"),
            (Method::GET, "/readyz?probe=1"),
            (Method::GET, "/wamn_control/app/mine"),
        ] {
            let request = Request::builder().method(method).uri(path).body(()).unwrap();
            assert!(readiness_response(&request).is_none());
        }
    }

    /// The org inputs that the platform chart writes, without the optional ones.
    fn platform_inputs() -> serde_json::Value {
        let digest = format!("sha256:{}", "a".repeat(64));
        serde_json::json!({
            "base": "wamn.example", "provider": "gcp", "registry": "registry.example/wamn",
            "controlImage": format!("registry.example/wamn-control:test@{digest}"),
            "appChart": format!("oci://registry.example/wamn/app@{digest}"),
            "registryEgress": r#"[{"cidr":"199.36.153.4/30","port":443}]"#,
            "workloadNetwork": r#"{"hostHttpPort":8080,"excludedIpv4Ranges":["10.0.0.0/8"]}"#,
            "oauthEncryption": "null", "natsMembers": "3",
            "traceEndpoint": "http://collector.example:4317", "traceSampler": "always_on",
            "traceSamplingRatio": "1",
            "controlDatabaseHost": "control.platform.svc.cluster.local",
            "applyDatabaseHost": "apply.platform.svc.cluster.local",
            "applyTransactionDatabaseHost": "apply-transaction.platform.svc.cluster.local",
            "postgresImage": "registry.example/postgres:test",
            "identityIssuer": "https://identity.example", "natsUrl": "tls://nats.example:4222",
        })
    }

    #[test]
    fn node_roles_input_reaches_the_control_and_worker_settings() -> anyhow::Result<()> {
        use serde_json::Value;
        use wamn_platform_install::{
            env_install::chart_inputs,
            org::{Provider, org_values},
        };

        let (org, env) = ("acme".parse()?, "prod".parse()?);
        let database = wamn_postgres::database::connection_for(
            &wamn_registry::Triple::new("acme".parse()?, "prod".parse()?, "billing".parse()?),
            &"abcd1234".parse()?,
            "acme--prod",
        );
        let platform_inputs = platform_inputs();
        for (input, expected) in [
            (None, None),
            (Some("false"), None),
            (Some("true"), Some(true)),
        ] {
            let mut inputs = platform_inputs.clone();
            if let Some(input) = input {
                inputs["nodeRoles"] = input.into();
            }
            let control = org_values(&inputs, Provider::Gcp, &database, &org, &[])?;
            let mut worker = chart_inputs(&org, &env, &inputs, &database, &[])?;
            let control = &control["control"]["configuration"];
            let worker = &mut worker["workerSettings"];
            assert_eq!(control.get("node_roles").and_then(Value::as_bool), expected);
            assert_eq!(worker.get("node_roles").and_then(Value::as_bool), expected);
            // The env SQL Job adds the apply login before the worker reads its settings.
            worker["apply_database"]["username"] = "wamn_apply".into();
            let configuration: super::Configuration = serde_json::from_value(worker.take())?;
            assert_eq!(
                configuration.public_origin,
                "https://mgmt.acme.wamn.example"
            );
            assert_eq!(configuration.node_roles, expected == Some(true));
        }
        Ok(())
    }

    #[test]
    fn host_core_instances_input_reaches_the_control_and_worker_settings() -> anyhow::Result<()> {
        use wamn_platform_install::{
            env_install::chart_inputs,
            org::{Provider, org_values},
        };

        let (org, env) = ("acme".parse()?, "prod".parse()?);
        let database = wamn_postgres::database::connection_for(
            &wamn_registry::Triple::new("acme".parse()?, "prod".parse()?, "billing".parse()?),
            &"abcd1234".parse()?,
            "acme--prod",
        );
        let throttle = serde_json::json!({"startPercent":35,"stopPercent":65,"intervalMs":250});
        for expected in [None, super::NonZeroU32::new(768)] {
            let mut inputs = platform_inputs();
            if let Some(count) = expected {
                inputs["hostCoreInstances"] = count.to_string().into();
                inputs["hostCaptureThrottle"] = throttle.to_string().into();
            }
            let control = org_values(&inputs, Provider::Gcp, &database, &org, &[])?;
            let mut worker = chart_inputs(&org, &env, &inputs, &database, &[])?;
            let worker = &mut worker["workerSettings"];
            // The env SQL Job adds the apply login before the worker reads its settings.
            worker["apply_database"]["username"] = "wamn_apply".into();
            let configuration: super::Configuration = serde_json::from_value(worker.take())?;
            assert_eq!(configuration.host_core_instances, expected);
            assert_eq!(
                configuration.host_capture_throttle.as_ref(),
                expected.map(|_| &throttle)
            );
            assert_eq!(
                control["control"]["configuration"]
                    .get("host_core_instances")
                    .and_then(serde_json::Value::as_u64),
                expected.map(|count| u64::from(count.get()))
            );
        }
        Ok(())
    }
}
