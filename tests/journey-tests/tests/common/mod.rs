//! Each journey test gets its own org and environment through product commands.
//!
//! `cargo xtask journey-cluster` writes the cluster inputs that these tests read.
//! At most [`CAPACITY`] tests hold an org at one time. Observers use the read-only
//! login that journey-cluster creates on the system Cluster.
#![allow(
    dead_code,
    reason = "each journey target uses part of the shared test support"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::future::{Ready, ready};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, StatusCode, header};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::{
    Client,
    connect::{HttpConnector, dns::Name},
};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, SubjectAccessReview, SubjectAccessReviewSpec,
};
use k8s_openapi::api::batch::v1::{Job, JobSpec};
use k8s_openapi::api::core::v1::{
    Capabilities, Container, Pod, PodSecurityContext, PodSpec, PodTemplateSpec, SeccompProfile,
    SecurityContext, Service,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Api;
use kube::api::{
    ApiResource, AttachParams, DeleteParams, DynamicObject, GroupVersionKind, ListParams,
    LogParams, Patch, PatchParams, PostParams,
};
use rustls::pki_types::{CertificateDer, pem::PemObject as _};
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::time::{Instant, timeout, timeout_at};
use wamn_build_output::package_manifest_path;
use wamn_http_client::{HttpResponse, Protocols, Schemes};
use wamn_identity_protocol::PrincipalId;
use wamn_identity_protocol::wire::{
    PASSWORD_ENROLL_PATH, PASSWORD_RENEW_PATH, PASSWORD_SESSION_PATH, SessionResponse,
};
use wamn_package::local_operation::LocalOperation;
use wamn_package::registered_operation::RegisteredOperation;
use wamn_registry::{OrgId, Triple, name};

pub(crate) mod activity;
pub(crate) mod backup;
pub(crate) mod capture;
pub(crate) mod cluster;
pub(crate) use cluster::{Cluster, Observed, exec, run};
#[path = "../../support/cluster.rs"]
pub(crate) mod cluster_support;
pub(crate) use cluster_support::{PLATFORM, PortForward, secret_key};
pub(crate) mod failure;
pub(super) use failure::capture;
pub mod host;
pub mod nats;
pub mod request;
mod routes;
pub use routes::Routes;

const RESPONSE_LIMIT: usize = 16 * 1024 * 1024;

/// Read a journey response with a size limit.
pub async fn response_body(mut response: HttpResponse) -> anyhow::Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= RESPONSE_LIMIT - body.len(),
            "journey response exceeds {RESPONSE_LIMIT} bytes"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Clone)]
struct FixedAddress(SocketAddr);

impl tower_service::Service<Name> for FixedAddress {
    type Response = std::array::IntoIter<SocketAddr, 1>;
    type Error = Infallible;
    type Future = Ready<Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: Name) -> Self::Future {
        ready(Ok([self.0].into_iter()))
    }
}

pub struct HttpsClient(Client<HttpsConnector<HttpConnector<FixedAddress>>, Full<Bytes>>);

/// Connect to the test address and verify the TLS certificate for the URL hostname.
pub fn https_client(pem: &[u8], address: SocketAddr) -> anyhow::Result<HttpsClient> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(pem) {
        roots.add(cert?)?;
    }
    ensure!(!roots.is_empty(), "HTTPS trust bundle is empty");
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tcp = HttpConnector::new_with_resolver(FixedAddress(address));
    #[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
    let tcp = {
        let mut tcp = tcp;
        tcp.set_tcp_user_timeout(None);
        tcp
    };
    let connector =
        wamn_http_client::tls_connector(tls, tcp, Schemes::HttpsOnly, Protocols::Http1AndHttp2);
    Ok(HttpsClient(
        Client::builder(TokioExecutor::new())
            .timer(TokioTimer::new())
            .pool_timer(TokioTimer::new())
            .retry_canceled_requests(false)
            .build(connector),
    ))
}

pub struct HttpsResponse {
    pub status: StatusCode,
    body: Incoming,
    deadline: Instant,
}

impl HttpsClient {
    pub async fn send(&self, mut request: Request<Bytes>) -> anyhow::Result<HttpsResponse> {
        request
            .headers_mut()
            .entry(header::ACCEPT)
            .or_insert(header::HeaderValue::from_static("*/*"));
        let deadline = Instant::now() + Duration::from_secs(60);
        let response = timeout_at(deadline, self.0.request(request.map(Full::new))).await??;
        Ok(HttpsResponse {
            status: response.status(),
            body: response.into_body(),
            deadline,
        })
    }
}

impl HttpsResponse {
    pub async fn body(self) -> anyhow::Result<Bytes> {
        let body = Limited::new(self.body, RESPONSE_LIMIT);
        let collected = timeout_at(self.deadline, body.collect())
            .await?
            .map_err(anyhow::Error::from_boxed)?;
        Ok(collected.to_bytes())
    }
}

pub fn json_request(
    request: hyper::http::request::Builder,
    body: &impl serde::Serialize,
) -> anyhow::Result<Request<Bytes>> {
    Ok(request
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(body)?.into())?)
}

macro_rules! journey {
    ($reason:literal, $(#[$attribute:meta])* async fn $name:ident() -> anyhow::Result<()> $body:block) => {
        $(#[$attribute])*
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = $reason]
        async fn $name() -> anyhow::Result<()> {
            $crate::common::capture(stringify!($name), || async move $body).await
        }
    };
    ($(#[$attribute:meta])* async fn $name:ident() -> anyhow::Result<()> $body:block) => {
        $crate::common::journey! {
            "requires: cluster, bin:helm",
            $(#[$attribute])*
            async fn $name() -> anyhow::Result<()> $body
        }
    };
}
pub(super) use journey;

/// The maximum number of tests that hold an org and environment at one time.
const CAPACITY: usize = 4;
pub(crate) const ENV: &str = "dev";
const PROJECT: &str = "fixture";
pub(super) const DEFAULT_CALLER_SECONDS: u64 = 900;
/// The role of the API service that calls the fixture routes.
pub(super) const CALLER_ROLE: &str = "route-caller";
/// How long CloudNativePG takes to apply the observer's pg_hba line.
const OBSERVER_DEADLINE: Duration = Duration::from_secs(120);
/// How long foreground deletion can wait for the probe pod to terminate.
const PROBE_CLEANUP_DEADLINE: Duration = Duration::from_secs(60);
/// The field manager of the observer's pg_hba patch.
const FIELD_MANAGER: &str = "wamn-journey-observer";

static RUNNING: Mutex<usize> = Mutex::new(0);
static FREED: Condvar = Condvar::new();

pub(super) async fn load_cluster() -> anyhow::Result<Cluster> {
    Cluster::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).await
}

/// One org with its owner session, made for one test.
pub struct Org {
    pub cluster: Cluster,
    pub name: OrgId,
    pub owner: PrincipalId,
    pub management_host: String,
    session: Arc<OwnerSession>,
    _capacity: Option<Capacity>,
}

impl Org {
    /// Run `wamn org create` with a unique org and owner email, and open the owner session.
    pub async fn create() -> anyhow::Result<Self> {
        let (org, _, _) = Self::create_with_password().await?;
        Ok(org)
    }

    /// Create an org and retain its owner's credentials for CLI sign-in.
    pub async fn create_with_password() -> anyhow::Result<(Self, String, SecretString)> {
        let capacity = failure::hold_capacity(Capacity::acquire());
        let cluster = load_cluster().await?;
        let name: OrgId =
            format!("j{}", &uuid::Uuid::new_v4().simple().to_string()[..10]).parse()?;
        failure::org(&name);
        cluster.prepare_inputs(name.as_str()).await?;
        let (command, email) = cluster.org_create_command(&name);
        run(command).await?;
        let (owner, invitation) = invitation(&cluster.client, &email).await?;
        let (credentials, password) =
            session_with_password(&cluster.client, &name, &email, &owner, &invitation).await?;
        let session = Arc::new(OwnerSession {
            client: cluster.client.clone(),
            audience: name::org_audience(&name),
            credentials: tokio::sync::Mutex::new(credentials),
        });
        let org = Self {
            management_host: name::management_host(&name, &cluster.outputs.base_domain.parse()?),
            cluster,
            name,
            owner,
            session,
            _capacity: capacity,
        };
        Ok((org, email, password))
    }

    /// The org's control address through web.
    pub fn control_url(&self) -> String {
        format!("http://{}", self.management_host)
    }

    /// A `wamn` child with the owner session.
    pub async fn command(&self) -> anyhow::Result<std::process::Command> {
        let mut command = self.control_command();
        command.env("WAMN_TOKEN", self.session.command_token().await?);
        Ok(command)
    }

    fn control_command(&self) -> std::process::Command {
        let mut command = self.cluster.command();
        command.env("WAMN_CONTROL_URL", self.control_url());
        command
    }

    pub async fn token(&self) -> anyhow::Result<String> {
        self.session.token(300).await
    }

    pub async fn sign_in(&self, email: &str, password: &SecretString) -> anyhow::Result<()> {
        let (identity, base, _forward) =
            host::identity_client(&self.cluster.client, "password").await?;
        let session = password_session(&identity, &base, &self.name, email, password).await?;
        *self.session.credentials.lock().await = session;
        Ok(())
    }

    /// Exercise the saved session even if its access token has time left.
    pub async fn renewal_status(&self) -> anyhow::Result<StatusCode> {
        let mut credentials = self.session.credentials.lock().await;
        self.session.renew(&mut credentials).await
    }

    /// Provision an env through the operator command.
    pub async fn create_env(&self, file: &Path) -> anyhow::Result<()> {
        let document = wamn_env::env::document::EnvFile::compile(file)?;
        self.cluster
            .prepare_inputs(&format!("{}/{}", document.org, document.env))
            .await?;
        run(self.cluster.env_create_command(file)).await.map(drop)
    }

    /// Write an environment file with one project and one application, and run `wamn env apply`.
    pub async fn apply(self, app: &str) -> anyhow::Result<Env> {
        let env = self.prepare_env(app).await?;
        env.org.create_env(&env.file).await?;
        env.apply().await?;
        Ok(env)
    }

    /// Apply an environment in which a revoked token or grant stops at the next call.
    pub async fn apply_without_grant_cache(self, app: &str) -> anyhow::Result<Env> {
        let env = self.prepare_env(app).await?;
        env.org.create_env(&env.file).await?;
        host::reapply(&env, |file| file["revocation_seconds"] = json!(0)).await?;
        Ok(env)
    }

    /// Create the project and write the production environment file.
    pub async fn prepare_env(self, app: &str) -> anyhow::Result<Env> {
        host::control(&self, "project.create", json!({"project": PROJECT})).await?;
        let scratch = tempfile::tempdir()?;
        let file = scratch.path().join("env.yaml");
        // A JSON document is a YAML document.
        std::fs::write(
            &file,
            serde_json::to_vec(&env_document(&self.name, ENV, app, true))?,
        )?;
        let triple = Triple::new(self.name.clone(), ENV.parse()?, PROJECT.parse()?);
        failure::env(&triple);
        // The guard exists first, so a failed apply is also deleted.
        Ok(Env {
            org: self,
            file,
            triple,
            scratch,
        })
    }
}

fn env_document(org: &OrgId, env: &str, app: &str, prod: bool) -> Value {
    json!({
        "org": org,
        "env": env,
        "prod": prod,
        "target": "cloud",
        "revocation_seconds": 60,
        "projects": [project_input(PROJECT, json!({app: {}}))],
    })
}

/// An authored project with the standard journey database size.
pub(crate) fn project_input(name: &str, apps: Value) -> Value {
    let mut project = json!({
        "name": name,
        "database": {"instances": 1, "storage": "1Gi", "cpu": "100m", "memory": "256Mi"},
    });
    project["apps"] = apps;
    project
}

/// One test environment. Schedules `wamn env deactivate-project` when dropped.
pub struct Env {
    pub org: Org,
    pub file: PathBuf,
    pub triple: Triple,
    scratch: tempfile::TempDir,
}

impl Env {
    pub async fn role_command(&self, args: &[&str]) -> anyhow::Result<String> {
        let mut command = self.org.command().await?;
        command
            .args(args)
            .args(["--project", self.triple.project.as_str(), "--env"])
            .arg(&self.file);
        run(command).await
    }

    /// Apply the prepared environment file.
    pub async fn apply(&self) -> anyhow::Result<()> {
        let mut command = self.org.command().await?;
        command.args(["env", "apply", "--env"]).arg(&self.file);
        run(command).await.map(drop)
    }

    pub fn namespace(&self) -> String {
        name::env_key(&self.triple.org, &self.triple.env)
    }

    /// The primary environment is provisioned as prod and serves the org apex.
    pub fn public_host(&self) -> anyhow::Result<String> {
        Ok(name::org_host(
            &self.triple.org,
            &self.org.cluster.outputs.base_domain.parse()?,
        ))
    }

    /// The public application API base through the org apex.
    pub fn app_api_url(&self, app: &str) -> anyhow::Result<String> {
        Ok(format!(
            "http://{}{}api",
            self.public_host()?,
            name::app_mount(&self.triple.project, &app.parse()?)
        ))
    }

    /// Admit the observer login to the project database, and connect with it.
    ///
    /// Each `wamn env apply` and `wamn deploy` upgrades the project chart, which puts its
    /// pg_hba list back, so the admission runs again on each call.
    pub async fn observe(&self) -> anyhow::Result<Observed> {
        admit_observer(&self.org.cluster, &self.triple).await
    }

    /// Run `wamn deploy` for the application's source package.
    pub async fn deploy(&self, package: &Path, app: &str) -> anyhow::Result<()> {
        let mut command = self.org.command().await?;
        command
            .arg("deploy")
            .arg(package)
            .args(["--app", app, "--env"])
            .arg(&self.file);
        run(command).await.map(drop)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        failure::delete_env(&self.org, &self.triple);
    }
}

/// Collect diagnostics and clean up a project alongside the main project.
pub(super) struct AdditionalProject<'a> {
    org: &'a Org,
    pub(super) triple: Triple,
}

impl<'a> AdditionalProject<'a> {
    pub(super) fn track(org: &'a Org, triple: Triple) -> Self {
        failure::env(&triple);
        Self { org, triple }
    }
}

impl Drop for AdditionalProject<'_> {
    fn drop(&mut self) {
        failure::delete_env(self.org, &self.triple);
    }
}

/// A deployed fixture application and routes that an admin API service calls.
pub struct App {
    pub routes: Routes,
    caller: PrincipalId,
    pub env: Env,
}

impl App {
    /// Create an org and environment, and deploy `source` as application `app`.
    pub async fn prepare(source: &Path, app: &str) -> anyhow::Result<Self> {
        let env = Org::create().await?.apply(app).await?;
        Self::deploy(env, source, app, DEFAULT_CALLER_SECONDS).await
    }

    /// Deploy a fixture with fresh grant reads for tests that change grants between calls.
    pub async fn prepare_without_grant_cache(source: &Path, app: &str) -> anyhow::Result<Self> {
        let env = Org::create().await?.apply_without_grant_cache(app).await?;
        Self::deploy(env, source, app, DEFAULT_CALLER_SECONDS).await
    }

    pub(super) async fn deploy(
        env: Env,
        source: &Path,
        app: &str,
        lifetime_seconds: u64,
    ) -> anyhow::Result<Self> {
        env.deploy(source, app).await?;
        let (caller, bearer) = prepare_caller_with_lifetime(
            &env.org,
            &env.triple,
            &env.file,
            source,
            lifetime_seconds,
        )
        .await?;
        let routes = Routes::for_app(&env, app, bearer)?;
        Ok(Self {
            routes,
            caller,
            env,
        })
    }

    /// The API service principal that the routes' bearer token names.
    pub fn caller(&self) -> &PrincipalId {
        &self.caller
    }
}

pub(super) fn compiled_manifest(source: &Path) -> anyhow::Result<Vec<u8>> {
    Ok(std::fs::read(package_manifest_path(source))?)
}

/// Read the fixture package identity once and use it to resolve local operation tokens.
pub(super) fn fixture_operation_tokens(
    source: &Path,
) -> anyhow::Result<impl Fn(&str) -> anyhow::Result<RegisteredOperation>> {
    let package =
        wamn_package::manifest::OperationOwners::from_slice(&compiled_manifest(source)?)?.package;
    Ok(move |local: &str| {
        Ok(wamn_package::operation_token(
            &package.id,
            &package.version,
            &local.parse()?,
        )?)
    })
}

/// Grant the fixture's operations to a role and create an API service that holds it.
pub(super) async fn prepare_caller(
    org: &Org,
    triple: &Triple,
    env_file: &Path,
    source: &Path,
) -> anyhow::Result<(PrincipalId, String)> {
    prepare_caller_with_lifetime(org, triple, env_file, source, DEFAULT_CALLER_SECONDS).await
}

async fn prepare_caller_with_lifetime(
    org: &Org,
    triple: &Triple,
    env_file: &Path,
    source: &Path,
    lifetime_seconds: u64,
) -> anyhow::Result<(PrincipalId, String)> {
    prepare_caller_role(org, triple, env_file, source).await?;
    request::caller(
        org,
        triple,
        env_file,
        triple.env.as_str(),
        "Route fixture",
        lifetime_seconds,
    )
    .await
}

pub(super) async fn prepare_caller_role(
    org: &Org,
    triple: &Triple,
    env_file: &Path,
    source: &Path,
) -> anyhow::Result<()> {
    let manifest = compiled_manifest(source)?;
    let owners = wamn_package::manifest::OperationOwners::from_slice(&manifest)?;
    let document: Value = serde_json::from_slice(&manifest)?;
    let reference = |package, version, local: &LocalOperation| {
        let token = wamn_package::operation_token(package, version, local)?;
        anyhow::Ok(wamn_package::sealed_operation_reference(token.as_str()).to_owned())
    };
    let mut operations = BTreeSet::new();
    for local in document["compiled_operations"]
        .as_object()
        .context("the fixture build output has no compiled_operations")?
        .keys()
    {
        operations.insert(reference(
            &owners.package.id,
            &owners.package.version,
            &local.parse()?,
        )?);
    }
    for base in owners.base_dependencies.values() {
        for local in &base.operations {
            operations.insert(reference(&base.package, &base.version, local)?);
        }
    }
    let mut command = org.command().await?;
    command
        .args(["create-role", "--project", triple.project.as_str(), "--env"])
        .arg(env_file)
        .args(["--role", CALLER_ROLE]);
    run(command).await?;
    for operation in &operations {
        let mut command = org.command().await?;
        command
            .args([
                "grant-permission",
                "--project",
                triple.project.as_str(),
                "--env",
            ])
            .arg(env_file)
            .args(["--role", CALLER_ROLE, "--operation", operation]);
        run(command).await?;
    }
    Ok(())
}

pub(super) fn postgres_clusters(client: &kube::Client, namespace: &str) -> Api<DynamicObject> {
    let resource = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("postgresql.cnpg.io", "v1", "Cluster"),
        "clusters",
    );
    Api::namespaced_with(client.clone(), namespace, &resource)
}

/// Resolve the active project Cluster from the registry generation.
pub async fn active_project_cluster(cluster: &Cluster, triple: &Triple) -> anyhow::Result<String> {
    let database = active_project_database(cluster, triple).await?;
    Ok(name::project_cluster(&database))
}

/// Inject a database fault over the primary's local socket.
pub(super) async fn inject_project_fault(env: &Env, sql: &str) -> anyhow::Result<()> {
    let client = &env.org.cluster.client;
    let namespace = env.namespace();
    let database = active_project_database(&env.org.cluster, &env.triple).await?;
    let cluster = postgres_clusters(client, &namespace)
        .get(&name::project_cluster(&database))
        .await?;
    let primary = cluster.data["status"]["currentPrimary"]
        .as_str()
        .context("project database primary")?;
    exec(
        &Api::namespaced(client.clone(), &namespace),
        primary,
        &kube::api::AttachParams::default().container("postgres"),
        [
            "psql",
            "--no-psqlrc",
            "--set=ON_ERROR_STOP=1",
            "--username=postgres",
            "--dbname",
            &database,
            "--command",
            sql,
        ],
    )
    .await?;
    Ok(())
}

pub(super) async fn active_project_database(
    cluster: &Cluster,
    triple: &Triple,
) -> anyhow::Result<String> {
    let mut system = cluster.observe_system().await?;
    let instance = wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
        .await
        .with_context(|| format!("read the active deployment for {triple}"))?
        .with_context(|| format!("{triple} has no active deployment"))?;
    Ok(name::project_env_database_name(
        &triple.org,
        &triple.project,
        &triple.env,
        &instance,
    ))
}

/// Admit the read-only observer to the active project Cluster.
pub async fn admit_observer(cluster: &Cluster, triple: &Triple) -> anyhow::Result<Observed> {
    let name = active_project_cluster(cluster, triple).await?;
    observe_project_cluster(cluster, &name::env_key(&triple.org, &triple.env), &name).await
}

/// Admit the read-only observer to a named project Cluster kept after deletion.
pub async fn observe_project_cluster(
    cluster: &Cluster,
    namespace: &str,
    name: &str,
) -> anyhow::Result<Observed> {
    let client = &cluster.client;
    let clusters = postgres_clusters(client, namespace);
    let mut project = clusters
        .get(name)
        .await
        .with_context(|| format!("read Cluster {namespace}/{name}"))?;
    let database = wamn_kubernetes::deployment_components::project_database(&project)?.to_owned();
    let spec = &mut project.data["spec"];
    let server_ca_secret = spec["certificates"]["serverCASecret"]
        .as_str()
        .context("the project Cluster has no server CA Secret")?
        .to_owned();
    let mut rules: Vec<String> = serde_json::from_value(spec["postgresql"]["pg_hba"].take())?;
    let outputs = &cluster.outputs;
    let role = &outputs.observer_role;
    let observer_rule = format!("hostssl {database} {role} 127.0.0.1/32 scram-sha-256");
    if !rules.contains(&observer_rule) {
        let at = rules
            .iter()
            .position(|rule| rule == "host all all all reject")
            .unwrap_or(rules.len());
        rules.insert(at, observer_rule);
        let params = PatchParams {
            field_manager: Some(FIELD_MANAGER.to_owned()),
            ..PatchParams::default()
        };
        let patched = clusters
            .patch(
                name,
                &params,
                &Patch::Merge(json!({"spec": {"postgresql": {"pg_hba": rules}}})),
            )
            .await?;
        // Helm applies the project chart server-side without forcing conflicts. Without
        // this manager's entry, pg_hba has no owner, and the next apply takes it back.
        let kept: Vec<_> = patched
            .metadata
            .managed_fields
            .into_iter()
            .flatten()
            .filter(|entry| entry.manager.as_deref() != Some(FIELD_MANAGER))
            .collect();
        clusters
            .patch(
                name,
                &params,
                &Patch::Merge(json!({"metadata": {
                    "managedFields": kept,
                    "resourceVersion": patched.metadata.resource_version,
                }})),
            )
            .await?;
    }
    let pods = Api::<Pod>::namespaced(client.clone(), namespace);
    let primary = pods
        .list(&ListParams::default().labels(&format!(
            "cnpg.io/cluster={name},cnpg.io/instanceRole=primary"
        )))
        .await?
        .items
        .into_iter()
        .find_map(|pod| pod.metadata.name)
        .with_context(|| format!("the project Cluster {name} has no primary pod"))?;
    let password = &cluster.observer_password;
    let verifier = postgres_protocol::password::scram_sha_256(password.as_bytes());
    let literal = postgres_protocol::escape::escape_literal;
    let sql = format!(
        "SELECT set_config('wamn.observer_role', {}, true),
                set_config('wamn.observer_verifier', {}, true),
                set_config('wamn.observer_database', {}, true);
         {};",
        literal(role),
        literal(&verifier),
        literal(&database),
        cluster_support::OBSERVER_ROLE_SQL,
    );
    // psql diagnostics can include the script and its verifier.
    let params = AttachParams::default()
        .container("postgres")
        .stdin(true)
        .stdout(false)
        .stderr(false);
    timeout(cluster::EXEC_DEADLINE, async {
        let mut process = pods
            .exec(
                &primary,
                [
                    "psql",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-d",
                    "postgres",
                    "--single-transaction",
                    "-f",
                    "-",
                ],
                &params,
            )
            .await
            .context("start psql to create the project observer role")?;
        let mut stdin = process.stdin().context("project observer SQL input")?;
        stdin
            .write_all(sql.as_bytes())
            .await
            .context("write project observer SQL")?;
        stdin
            .shutdown()
            .await
            .context("close project observer SQL input")?;
        let status = process
            .take_status()
            .context("project observer exit status")?
            .await;
        process
            .join()
            .await
            .map_err(|_| anyhow::anyhow!("wait for project observer psql"))?;
        ensure!(
            status.and_then(|status| status.status).as_deref() == Some("Success"),
            "the project Cluster {name} refused the read-only observer role"
        );
        anyhow::Ok(())
    })
    .await
    .with_context(|| format!("psql in {primary} exceeded {:?}", cluster::EXEC_DEADLINE))??;
    let server_ca = secret_key(client, namespace, &server_ca_secret, "ca.crt").await?;
    // CloudNativePG reloads pg_hba after the patch; the first accepted login is the event.
    let deadline = Instant::now() + OBSERVER_DEADLINE;
    loop {
        let observed = cluster
            .observe(namespace, &primary, &database, &server_ca, role, password)
            .await;
        match observed {
            Ok(observed) => return Ok(observed),
            Err(error) if Instant::now() >= deadline => {
                return Err(error.context("the project Cluster never admitted the observer"));
            }
            Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
}

/// Read the digest-pinned PostgreSQL image from the project Cluster used by the observer.
pub async fn probe_image(
    client: &kube::Client,
    namespace: &str,
    cluster: &str,
) -> anyhow::Result<String> {
    let project = postgres_clusters(client, namespace)
        .get(cluster)
        .await
        .with_context(|| format!("read Cluster {namespace}/{cluster}"))?;
    project.data["spec"]["imageName"]
        .as_str()
        .filter(|image| {
            image
                .split_once("@sha256:")
                .is_some_and(|(reference, digest)| {
                    !reference.is_empty()
                        && digest.len() == 64
                        && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        })
        .map(str::to_owned)
        .with_context(|| format!("Cluster {namespace}/{cluster} has no digest-pinned imageName"))
}

/// Scale a Deployment and wait for readiness.
pub async fn scale_deployment(
    client: &kube::Client,
    namespace: &str,
    name: &str,
    replicas: i32,
    deadline: Duration,
) -> anyhow::Result<()> {
    let deployments = Api::<Deployment>::namespaced(client.clone(), namespace);
    let waiting = format!("Deployment {namespace}/{name} reaches {replicas} ready replicas");
    tokio::time::timeout(deadline, async {
        deployments
            .patch_scale(
                name,
                &PatchParams::default(),
                &Patch::Merge(json!({"spec": {"replicas": replicas}})),
            )
            .await
            .with_context(|| format!("scale Deployment {namespace}/{name} to {replicas}"))?;
        request::until(deadline, &waiting, || async {
            let deployment = deployments
                .get(name)
                .await
                .with_context(|| format!("read Deployment {namespace}/{name}"))?;
            Ok(deployment.status.and_then(|status| {
                (status.observed_generation == deployment.metadata.generation
                    && deployment.spec.and_then(|spec| spec.replicas) == Some(replicas)
                    && status.ready_replicas.unwrap_or(0) == replicas
                    && (replicas != 0
                        || (status.replicas.unwrap_or(0) == 0
                            && status.terminating_replicas.unwrap_or(0) == 0)))
                    .then_some(())
            }))
        })
        .await
    })
    .await
    .with_context(|| format!("{waiting} within {deadline:?}"))?
}

pub const PROBE: &str = r#"
export LC_ALL=C
while (( $# )); do
    host=$1 port=$2
    shift 2
    diagnostic=$(timeout 5s bash -c 'exec 3<>"/dev/tcp/$1/$2"' bash "$host" "$port" 2>&1)
    status=$?
    if (( status == 0 )); then
        result=connected
    elif (( status == 124 )); then
        result=timeout
    elif (( status == 1 )) && [[ $diagnostic == *'Connection refused'* ]]; then
        result=refused
    else
        printf 'probe %s %s exited %s: %s\n' "$host" "$port" "$status" "$diagnostic" >&2
        exit 1
    fi
    printf '%s %s %s\n' "$host" "$port" "$result"
done
exit 0
"#;

/// Build the pod template for a TCP probe Job.
pub fn probe_template(
    image: String,
    labels: BTreeMap<String, String>,
    addresses: impl IntoIterator<Item = SocketAddr>,
) -> PodTemplateSpec {
    let mut command = vec!["bash".into(), "-c".into(), PROBE.into(), "probe".into()];
    for address in addresses {
        command.extend([address.ip().to_string(), address.port().to_string()]);
    }
    PodTemplateSpec {
        metadata: Some(ObjectMeta {
            labels: Some(labels),
            ..ObjectMeta::default()
        }),
        spec: Some(PodSpec {
            automount_service_account_token: Some(false),
            containers: vec![Container {
                name: "probe".into(),
                image: Some(image),
                command: Some(command),
                ..Container::default()
            }],
            ..PodSpec::default()
        }),
    }
}

/// Run one restricted PostgreSQL-image probe Job, collect its exit code and logs, and delete it.
pub async fn run_job(
    client: &kube::Client,
    namespace: &str,
    mut template: PodTemplateSpec,
    deadline: Duration,
) -> anyhow::Result<(i32, String)> {
    // The CloudNativePG PostgreSQL image uses UID and GID 26.
    const POSTGRES_ID: i64 = 26;

    ensure!(
        template
            .metadata
            .as_ref()
            .and_then(|meta| meta.labels.as_ref())
            .is_some_and(|labels| !labels.is_empty()),
        "the probe pod needs labels"
    );
    let spec = template.spec.as_mut().context("probe pod spec is absent")?;
    let [container] = spec.containers.as_mut_slice() else {
        bail!("the probe pod must have one container");
    };
    ensure!(
        container
            .image
            .as_ref()
            .is_some_and(|image| !image.is_empty())
            && container
                .command
                .as_ref()
                .is_some_and(|command| !command.is_empty()),
        "the probe container needs an image and command"
    );
    container.security_context = Some(SecurityContext {
        allow_privilege_escalation: Some(false),
        capabilities: Some(Capabilities {
            drop: Some(vec!["ALL".into()]),
            ..Capabilities::default()
        }),
        ..SecurityContext::default()
    });
    spec.security_context = Some(PodSecurityContext {
        run_as_non_root: Some(true),
        run_as_user: Some(POSTGRES_ID),
        run_as_group: Some(POSTGRES_ID),
        fs_group: Some(POSTGRES_ID),
        seccomp_profile: Some(SeccompProfile {
            type_: "RuntimeDefault".into(),
            ..SeccompProfile::default()
        }),
        ..PodSecurityContext::default()
    });
    spec.restart_policy = Some("Never".to_owned());
    let jobs = Api::<Job>::namespaced(client.clone(), namespace);
    let pods = Api::<Pod>::namespaced(client.clone(), namespace);
    let job = Job {
        metadata: ObjectMeta {
            name: Some(format!("journey-probe-{}", uuid::Uuid::new_v4().simple())),
            ..ObjectMeta::default()
        },
        spec: Some(JobSpec {
            backoff_limit: Some(0),
            template,
            ..JobSpec::default()
        }),
        ..Job::default()
    };
    let name = job.metadata.name.as_deref().context("the probe Job name")?;
    let waiting = format!("Job {namespace}/{name} finishes");
    let result = tokio::time::timeout(deadline, async {
        let created = jobs.create(&PostParams::default(), &job).await?;
        let uid = created.metadata.uid.context("the probe Job has no UID")?;
        request::until(deadline, &waiting, || async {
            let job = jobs.get(name).await?;
            Ok(job
                .status
                .is_some_and(|status| {
                    status.conditions.into_iter().flatten().any(|condition| {
                        matches!(condition.type_.as_str(), "Complete" | "Failed")
                            && condition.status == "True"
                    })
                })
                .then_some(()))
        })
        .await?;
        // The Job controller sets the pod's controller reference when it creates the pod.
        let selector =
            ListParams::default().labels(&format!("batch.kubernetes.io/controller-uid={uid}"));
        let [pod] = <[_; 1]>::try_from(pods.list(&selector).await?.items).map_err(|found| {
            anyhow::anyhow!("Job {name} has {} pods, expected one", found.len())
        })?;
        let pod_name = pod.metadata.name.context("the probe pod has no name")?;
        let statuses = pod
            .status
            .and_then(|status| status.container_statuses)
            .with_context(|| format!("probe pod {pod_name} has no container status"))?;
        let [status] = <[_; 1]>::try_from(statuses).map_err(|found| {
            anyhow::anyhow!(
                "probe pod {pod_name} has {} container statuses, expected one",
                found.len()
            )
        })?;
        let exit = status
            .state
            .and_then(|state| state.terminated)
            .with_context(|| format!("probe pod {pod_name} has no exit status"))?
            .exit_code;
        let logs = pods
            .logs(
                &pod_name,
                &LogParams {
                    container: Some(status.name),
                    ..LogParams::default()
                },
            )
            .await?;
        anyhow::Ok((exit, logs))
    })
    .await
    .with_context(|| format!("{waiting} within {deadline:?}"))
    .flatten()
    .with_context(|| format!("run probe Job {namespace}/{name}"));

    let removing = format!("Job {namespace}/{name} is deleted");
    let cleanup = tokio::time::timeout(PROBE_CLEANUP_DEADLINE, async {
        match jobs.delete(name, &DeleteParams::foreground()).await {
            Ok(_) => {}
            Err(kube::Error::Api(error)) if error.code == 404 => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        request::until(PROBE_CLEANUP_DEADLINE, &removing, || async {
            Ok(jobs.get_opt(name).await?.is_none().then_some(()))
        })
        .await
    })
    .await
    .with_context(|| format!("{removing} within {PROBE_CLEANUP_DEADLINE:?}"))
    .flatten()
    .with_context(|| format!("delete probe Job {namespace}/{name}"));

    match (result, cleanup) {
        (result, Ok(())) => result,
        (Ok((exit, logs)), Err(error)) => {
            Err(error.context(format!("probe exited {exit}: {logs}")))
        }
        (Err(run_error), Err(error)) => Err(run_error.context(format!("{error:#}"))),
    }
}

/// Ask the API server to authorize a request with the groups of a service-account token.
pub(crate) async fn service_account_can(
    reviews: &Api<SubjectAccessReview>,
    namespace: &str,
    account: &str,
    attributes: ResourceAttributes,
) -> anyhow::Result<bool> {
    let review = SubjectAccessReview {
        spec: SubjectAccessReviewSpec {
            user: Some(format!("system:serviceaccount:{namespace}:{account}")),
            groups: Some(vec![
                "system:authenticated".into(),
                "system:serviceaccounts".into(),
                format!("system:serviceaccounts:{namespace}"),
            ]),
            resource_attributes: Some(attributes),
            ..SubjectAccessReviewSpec::default()
        },
        ..SubjectAccessReview::default()
    };
    let status = reviews
        .create(&PostParams::default(), &review)
        .await?
        .status
        .context("subject access review has no status")?;
    if let Some(error) = status.evaluation_error.filter(|error| !error.is_empty()) {
        bail!("subject access review evaluation failed: {error}");
    }
    Ok(status.allowed)
}

/// The identity pods that the identity Service selects.
pub(crate) async fn identity_pods(client: &kube::Client) -> anyhow::Result<(Service, Vec<Pod>)> {
    let service = Api::<Service>::namespaced(client.clone(), PLATFORM)
        .get("identity")
        .await?;
    let selector = service
        .spec
        .as_ref()
        .and_then(|spec| spec.selector.as_ref())
        .context("the identity Service has no selector")?
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",");
    let pods = Api::<Pod>::namespaced(client.clone(), PLATFORM)
        .list(&ListParams::default().labels(&selector))
        .await?
        .items;
    Ok((service, pods))
}

/// Use the pod's named identity port so chart overrides reach direct callers.
pub(crate) fn identity_port(pod: &Pod, name: &str) -> anyhow::Result<u16> {
    let port = pod
        .spec
        .as_ref()
        .context("identity pod spec")?
        .containers
        .iter()
        .flat_map(|container| container.ports.iter().flatten())
        .find(|port| port.name.as_deref() == Some(name))
        .with_context(|| format!("identity pod has no {name} port"))?;
    Ok(u16::try_from(port.container_port)?)
}

/// Read a user's invitation from the identity pods' local outbox.
pub(super) async fn invitation(
    client: &kube::Client,
    email: &str,
) -> anyhow::Result<(PrincipalId, String)> {
    let api = Api::<Pod>::namespaced(client.clone(), PLATFORM);
    let (_, pods) = identity_pods(client).await?;
    for pod in pods {
        let name = pod.metadata.name.context("identity pod name")?;
        let mount = pod
            .spec
            .iter()
            .flat_map(|spec| &spec.containers)
            .flat_map(|container| container.volume_mounts.iter().flatten())
            .find(|mount| mount.name == "local-mail")
            .map(|mount| mount.mount_path.clone())
            .context("the identity pod has no local mail volume")?;
        let outbox = exec(
            &api,
            &name,
            &AttachParams::default(),
            ["sh", "-c", r#"cat "$1"/*"#, "sh", &mount],
        )
        .await?;
        for line in outbox.lines() {
            let mail: Value = serde_json::from_str(line)?;
            if mail["to"] != email {
                continue;
            }
            let link = mail["text"]
                .as_str()
                .context("the invitation mail has no text")?
                .lines()
                .filter_map(|line| url::Url::parse(line).ok())
                .find(|url| url.path() == "/invite")
                .context("the invitation mail has no invitation link")?;
            let (principal, secret) = link
                .fragment()
                .and_then(|code| code.split_once(':'))
                .context("the invitation mail has no invitation code")?;
            return Ok((principal.parse()?, secret.to_owned()));
        }
    }
    bail!("no identity pod holds an invitation for {email}")
}

pub(super) struct OwnerSession {
    client: kube::Client,
    audience: String,
    credentials: tokio::sync::Mutex<SessionResponse>,
}

impl OwnerSession {
    async fn command_token(&self) -> anyhow::Result<String> {
        // A fresh token lasts 15 minutes. Allow five minutes between renewals.
        self.token(10 * 60).await
    }

    async fn token(&self, minimum_seconds: i64) -> anyhow::Result<String> {
        let mut credentials = self.credentials.lock().await;
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs(),
        )
        .context("system time in seconds exceeds the session timestamp range")?;
        if credentials.expires_at.saturating_sub(now) < minimum_seconds {
            let status = self
                .renew(&mut credentials)
                .await
                .context("renew the journey owner session")?;
            ensure!(status == StatusCode::OK, "session answered {status}");
        }
        Ok(credentials.access_token.clone())
    }

    async fn renew(&self, credentials: &mut SessionResponse) -> anyhow::Result<StatusCode> {
        let (identity, base, _forward) = host::identity_client(&self.client, "password").await?;
        let response = identity
            .send(json_request(
                Request::post(format!("{base}{PASSWORD_RENEW_PATH}")),
                &json!({"renewal_token": credentials.renewal_token, "aud": self.audience}),
            )?)
            .await?;
        let status = response.status;
        if status == StatusCode::OK {
            *credentials = read_session(response).await?;
        }
        Ok(status)
    }
}

/// Enroll a password and open a session for the org audience.
pub(super) async fn session(
    client: &kube::Client,
    org: &OrgId,
    email: &str,
    principal: &PrincipalId,
    invitation: &str,
) -> anyhow::Result<SessionResponse> {
    let (credentials, _) = session_with_password(client, org, email, principal, invitation).await?;
    Ok(credentials)
}

async fn session_with_password(
    client: &kube::Client,
    org: &OrgId,
    email: &str,
    principal: &PrincipalId,
    invitation: &str,
) -> anyhow::Result<(SessionResponse, SecretString)> {
    let (identity, base, _forward) = host::identity_client(client, "password").await?;
    let password = SecretString::from(uuid::Uuid::new_v4().simple().to_string());
    let enrolled = identity
        .send(json_request(
            Request::post(format!("{base}{PASSWORD_ENROLL_PATH}")),
            &json!({"principal_id": principal, "invitation": invitation, "password": password.expose_secret()}),
        )?)
        .await?;
    let status = enrolled.status;
    ensure!(status == StatusCode::NO_CONTENT, "enroll answered {status}");
    let session = password_session(&identity, &base, org, email, &password).await?;
    Ok((session, password))
}

async fn password_session(
    identity: &HttpsClient,
    base: &str,
    org: &OrgId,
    email: &str,
    password: &SecretString,
) -> anyhow::Result<SessionResponse> {
    let session = identity
        .send(json_request(
            Request::post(format!("{base}{PASSWORD_SESSION_PATH}")),
            &json!({"email": email, "password": password.expose_secret(), "aud": name::org_audience(org)}),
        )?)
        .await?;
    read_session(session).await
}

async fn read_session(response: HttpsResponse) -> anyhow::Result<SessionResponse> {
    let status = response.status;
    ensure!(status == StatusCode::OK, "session answered {status}");
    serde_json::from_slice(&response.body().await?)
        .map_err(|_| anyhow::anyhow!("decode the session"))
}

/// One of [`CAPACITY`] places. Each test thread waits here before it creates an org.
struct Capacity;

impl Capacity {
    fn acquire() -> Self {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        while *running >= CAPACITY {
            running = FREED.wait(running).unwrap_or_else(PoisonError::into_inner);
        }
        *running += 1;
        Self
    }
}

impl Drop for Capacity {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        FREED.notify_one();
    }
}
