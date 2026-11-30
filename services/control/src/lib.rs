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
mod paging;
pub mod platform;
mod platform_event;
mod project_login;
mod retention;
mod writer;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, ensure};
use host_route::{HostRouteDelivery, HostRouteHandlers};
use serde::Deserialize;
use serde_json::json;
use wamn_authentication::route_authentication::ControlRouteAuthenticator;
use wamn_env::database_files::DatabaseFiles;
use wamn_env::env::Platform;
use wamn_identity_client::{TOKEN_PATH, users::UserClient};
use wamn_platform_install::org::WorkloadNetwork;
use wamn_platform_install::release_chart::{PodRegistry, registry_uses_http};
use wamn_postgres::database::{ConnectionConfig, DATABASE_DIR, SecretRef, credential_directory};
use writer::Writer;

const HTTP_PORT: u16 = 8080;
const HTTP_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
const REGISTRY_AUTH_FILE: &str = "/credentials/registry/config.json";
const IDENTITY_CA: &str = "/etc/identity-ca/ca.crt";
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
    pub oauth_encryption: Option<wamn_envelope::encryption::Configuration>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlDatabase {
    host: String,
    port: u16,
    database: String,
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
            configuration: format!(
                "{}-settings",
                wamn_registry::name::control_resource(&self.org)
            ),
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
    ) -> anyhow::Result<Platform> {
        let insecure_registry = registry_uses_http(&self.registry, self.pod_registry.as_ref());
        let (package_base, _) = wamn_registry::org_artifact_bases(&self.registry);
        Ok(Platform {
            system_database_url: database.to_json()?,
            system_transaction_url: self.apply_transaction_database(database)?,
            database_files: Arc::new(database_files),
            cluster: Arc::new(wamn_kubernetes::Target::in_cluster(
                WORKER_KUBECONFIG.into(),
                "operation",
                namespace.to_owned(),
            )?),
            chart: self.chart.clone(),
            chart_download: None,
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
            workload_network: self.workload_network.clone(),
            oauth_encryption: self.oauth_encryption.clone(),
        })
    }
}

const WORKER_KUBECONFIG: &str = "/work/kubeconfig";

fn write_kubeconfig(path: &Path, namespace: &str) -> anyhow::Result<()> {
    let host = std::env::var("KUBERNETES_SERVICE_HOST")?;
    let port = std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or_else(|_| "443".into());
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    let account = "/var/run/secrets/kubernetes.io/serviceaccount";
    let value = json!({"apiVersion":"v1","kind":"Config","current-context":"operation",
        "clusters":[{"name":"cluster","cluster":{"server":format!("https://{host}:{port}"),"certificate-authority":format!("{account}/ca.crt")}}],
        "users":[{"name":"worker","user":{"tokenFile":format!("{account}/token")}}],
        "contexts":[{"name":"operation","context":{"cluster":"cluster","user":"worker","namespace":namespace}}]});
    std::fs::write(path, serde_json::to_vec(&value)?)?;
    Ok(())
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
pub async fn serve(mut config: Configuration) -> anyhow::Result<()> {
    let database = config
        .database
        .take()
        .context("control database configuration is absent")?;
    ensure!(
        database.credentials.namespace == config.org && database.server_ca.namespace == config.org,
        "control database credentials must belong to the org namespace"
    );
    let directory = credential_directory(Path::new(DATABASE_DIR), &database.credentials.name)?;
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
        credentials: database.credentials,
        server_ca: database.server_ca,
    }
    .to_json()?;
    let writer = wait_for_system_schema(&database, &config.org).await?;
    // These four SQLx clients share the control transaction Pooler's backends.
    let pool = wamn_postgres::pool(&database, 3).await?;
    let operation_jobs = wamn_kubernetes_client::client::KubernetesApi::in_cluster()?;
    let logins = Arc::new(project_login::ProjectLogins::new(
        operation_jobs.clone(),
        pool.clone(),
        config.org.clone(),
    ));
    let verifier = wamn_authentication::access_token::access_token_verifier(
        &config.identity_issuer,
        &format!(
            "{}/.well-known/jwks.json",
            config.identity_issuer.trim_end_matches('/')
        ),
        &wamn_registry::name::org_audience(&config.org),
        &["EdDSA".into()],
        Path::new(IDENTITY_CA),
    )?;
    let oauth = config
        .oauth_encryption
        .as_ref()
        .map(|configuration| {
            let envelope = match configuration {
                wamn_envelope::encryption::Configuration::Local => None,
                wamn_envelope::encryption::Configuration::Gcp { project, region } => {
                    Some(wamn_key::from_kms(project, region)?)
                }
            };
            control_route::oauth_authorization::Authorization::new(&config.public_origin, envelope)
                .map(Arc::new)
        })
        .transpose()?;
    let transport = Arc::new(wamn_http::transport::HttpTransport::new()?);
    let handlers = Arc::new(HostRouteDelivery::new(HostRouteHandlers {
        control: pool.clone(),
        writer: Writer::new(database, writer),
        identity: UserClient::new(
            &config.identity_issuer,
            Path::new(IDENTITY_CA),
            Path::new(TOKEN_PATH),
        )?,
        issuer: config.identity_issuer.clone(),
        logins: Arc::clone(&logins),
        org: config.org.clone(),
        control_authenticator: ControlRouteAuthenticator::new(verifier),
        worker: config.worker(),
        operation_jobs,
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
    let shutdown = shutdown();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            signal = &mut shutdown => { signal?; break; }
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(error) = result { tracing::warn!(%error, "control connection failed"); }
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let handlers = Arc::clone(&handlers);
                let oauth = oauth.as_ref().map(Arc::clone);
                let logins = Arc::clone(&logins);
                connections.spawn(async move {
                    let service = hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                        let handlers = Arc::clone(&handlers);
                        let oauth = oauth.as_ref().map(Arc::clone);
                        let logins = Arc::clone(&logins);
                        async move {
                            let request = body::incoming(request);
                            let response = if request.uri().path() == "/oauth/callback" && let Some(oauth) = oauth {
                                control_route::oauth_callback::response(&oauth, &logins, request).await
                            } else { handlers.http(request).await };
                            Ok::<_, std::convert::Infallible>(response)
                        }
                    });
                    if let Err(error) = hyper::server::conn::http1::Builder::new().keep_alive(false)
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), service).await {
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
