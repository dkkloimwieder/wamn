//! Discover web routes and release pins from Service and Namespace metadata.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::Arc,
    time::Duration,
};

use anyhow::Context as _;
use futures_util::TryStreamExt as _;
use k8s_openapi::api::{
    core::v1::{Namespace, Service},
    discovery::v1::EndpointSlice,
};
use kube::{
    Api,
    api::{ListParams, ObjectMeta, WatchEvent, WatchParams},
    core::PartialObjectMeta,
};
use serde::Deserialize;
use tokio::sync::RwLock;
use wamn_registry::{
    AppName, EnvName, OrgId, ProjectId, configuration::Client, name,
    platform_domain::PlatformDomain,
};

use wamn_kubernetes_client::client::{KubernetesApi, REQUEST_TIMEOUT};

/// The chart-owned Service annotation with the route and its release.
pub const WEB_RELEASE_ANNOTATION: &str = "wamn.dev/web-release";

pub(crate) const WEB_RELEASE_LABEL: &str = WEB_RELEASE_ANNOTATION;

/// The project Service annotation with the environment's web clients.
pub const WEB_CLIENTS_ANNOTATION: &str = "wamn.dev/web-clients";

pub(crate) const WEB_CLIENTS_LABEL: &str = WEB_CLIENTS_ANNOTATION;

/// The workload annotation with the application package digest.
pub const PACKAGE_DIGEST_ANNOTATION: &str = "wamn.package-digest";

/// The workload annotation with the Helm revision that rendered the live content.
pub const RELEASE_REVISION_ANNOTATION: &str = "wamn.release-revision";

/// The provisioner-owned label that assigns an org to a namespace.
pub const ROUTE_ORG_LABEL: &str = "wamn.dev/org-name";

/// The coordinates and artifact pins published on a Service.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseAnnotation {
    pub digest: wamn_digest::Digest,
    pub project: Option<ProjectId>,
    pub app: Option<AppName>,
    pub platform_ui: Option<wamn_digest::Digest>,
}

impl ReleaseAnnotation {
    /// The public mount if this record describes an application.
    pub fn app_mount(&self) -> Option<String> {
        let (project, app) = (self.project.as_ref()?, self.app.as_ref()?);
        (self.platform_ui.is_none() && name::valid_resource_segment(app.as_str()))
            .then(|| name::app_mount(project, app))
    }
}

/// The web clients configured for one project deployment.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientsAnnotation {
    pub project: ProjectId,
    pub apps: BTreeMap<AppName, Client>,
}

/// The discovered Service and its release.
#[derive(Debug, PartialEq, Eq)]
pub struct LiveRelease {
    pub upstream_host: String,
    pub org: OrgId,
    pub release: Arc<ReleaseAnnotation>,
    pub client: Option<Client>,
    /// The public mount, including its trailing slash.
    pub mount: Option<String>,
}

/// The public address that selected a release.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PublicHost {
    #[default]
    Application,
    Management,
}

/// The result of an in-memory lookup for a public host and path.
#[derive(Debug)]
pub enum RouteLookup {
    Loading,
    Missing,
    Found(PublicHost, Arc<LiveRelease>),
}

#[derive(Debug, PartialEq, Eq)]
struct RouteScope {
    org: OrgId,
    env: Option<EnvName>,
    prod: bool,
}

impl RouteScope {
    fn host(&self, domain: &PlatformDomain) -> String {
        match &self.env {
            Some(env) if !self.prod => name::env_host(&self.org, env, domain),
            _ => name::org_host(&self.org, domain),
        }
    }
}

fn scope(namespace: &str, metadata: &ObjectMeta) -> Option<RouteScope> {
    let labels = metadata.labels.as_ref()?;
    let marked = |key| labels.get(key).is_some_and(|value| value == "true");
    let org: OrgId = labels.get(ROUTE_ORG_LABEL)?.parse().ok()?;
    let env = if marked("wamn.dev/org") {
        if namespace != org.as_str() {
            return None;
        }
        None
    } else {
        if !marked("wamn.dev/env") || !marked("wamn.dev/org-workloads") {
            return None;
        }
        let (prefix, env) = namespace.split_once("--")?;
        if prefix != org.as_str() {
            return None;
        }
        Some(env.parse().ok()?)
    };
    Some(RouteScope {
        org,
        env,
        prod: marked("wamn.dev/prod"),
    })
}

type ServiceKey = (String, String);

fn service_key(meta: &mut ObjectMeta) -> Option<ServiceKey> {
    Some((meta.name.take()?, meta.namespace.take()?))
}

fn service_annotation<T: serde::de::DeserializeOwned>(
    (service, namespace): &ServiceKey,
    metadata: &ObjectMeta,
    annotation: &str,
) -> Option<T> {
    let value = metadata.annotations.as_ref()?.get(annotation)?;
    serde_json::from_str(value)
        .inspect_err(|error| {
            tracing::warn!(
                namespace,
                service,
                annotation,
                line = error.line(),
                column = error.column(),
                "dropping malformed Service annotation"
            );
        })
        .ok()
}

#[derive(Debug, Default)]
struct HostRoutes {
    host: PublicHost,
    control: Option<Arc<LiveRelease>>,
    // Use the mount without its final slash as the key so both forms resolve.
    apps: BTreeMap<String, Arc<LiveRelease>>,
}

impl HostRoutes {
    fn route(&self, path: &str) -> Option<&Arc<LiveRelease>> {
        let control = self.control.as_ref();
        let Some(path) = path.strip_prefix('/') else {
            return control;
        };
        let Some((project, rest)) = path.split_once('/') else {
            return control;
        };
        let (app, tail) = rest.split_once('/').unwrap_or((rest, ""));
        let key = &path[..project.len() + 1 + app.len()];
        match self.apps.get(key) {
            Some(route) => Some(route),
            // A missing application API must not fall through to the org's web client.
            None if (tail.starts_with("api/") || tail.starts_with("wamn_control/"))
                && project.parse::<ProjectId>().is_ok() =>
            {
                None
            }
            None => control,
        }
    }
}

#[derive(Debug, Default)]
struct Discovery {
    scopes: Option<BTreeMap<String, RouteScope>>,
    services: Option<BTreeMap<ServiceKey, Arc<ReleaseAnnotation>>>,
    clients: Option<BTreeMap<ServiceKey, ClientsAnnotation>>,
    routes: BTreeMap<String, HostRoutes>,
}

impl Discovery {
    fn namespaces(&mut self, change: MetadataChange) -> bool {
        change.update(
            &mut self.scopes,
            |meta| meta.name.take(),
            |name, meta| scope(name, meta),
        )
    }

    fn services(&mut self, change: MetadataChange) -> bool {
        change.update(&mut self.services, service_key, |key, meta| {
            service_annotation(key, meta, WEB_RELEASE_ANNOTATION).map(Arc::new)
        })
    }

    fn clients(&mut self, change: MetadataChange) -> bool {
        change.update(&mut self.clients, service_key, |key, meta| {
            service_annotation(key, meta, WEB_CLIENTS_ANNOTATION)
        })
    }

    fn ready(&self) -> bool {
        self.scopes.is_some() && self.services.is_some() && self.clients.is_some()
    }

    fn rebuild(&mut self, domain: &PlatformDomain) {
        let (Some(scopes), Some(services), Some(clients)) =
            (&self.scopes, &self.services, &self.clients)
        else {
            return;
        };
        self.routes.clear();
        let mut projects = BTreeMap::new();
        for ((service, namespace), record) in clients {
            let valid = scopes.get(namespace).is_some_and(|scope| {
                scope.env.as_ref().is_some_and(|env| {
                    *service == name::web_clients_service(&scope.org, &record.project, env)
                })
            });
            if valid {
                projects.insert((namespace, &record.project), &record.apps);
            } else {
                tracing::warn!(
                    namespace,
                    service,
                    "dropping web clients outside their project deployment"
                );
            }
        }
        let mut controls = BTreeMap::new();
        for ((service, namespace), release) in services {
            let Some(scope) = scopes.get(namespace) else {
                continue;
            };
            let mount = if scope.env.is_some() && service.ends_with("-http") {
                match release.app_mount() {
                    Some(mount) => Some(mount),
                    None => continue,
                }
            } else if scope.env.is_none()
                && *service == name::resource_suffix(&name::control_resource(&scope.org), "http")
                && release.project.is_none()
                && release.app.is_none()
            {
                None
            } else {
                tracing::warn!(
                    namespace,
                    service,
                    "dropping release outside its namespace scope"
                );
                continue;
            };
            let route = Arc::new(LiveRelease {
                upstream_host: name::service_host(service, namespace),
                org: scope.org.clone(),
                release: Arc::clone(release),
                client: release.project.as_ref().and_then(|project| {
                    projects
                        .get(&(namespace, project))?
                        .get(release.app.as_ref()?)
                        .cloned()
                }),
                mount,
            });
            if let Some(mount) = &route.mount {
                let host = scope.host(domain);
                if host.len() > 253 {
                    continue;
                }
                let apps = &mut self.routes.entry(host).or_default().apps;
                // Keep the first claim in Service name, then namespace order.
                match apps.entry(mount[1..mount.len() - 1].to_owned()) {
                    Entry::Vacant(entry) => {
                        entry.insert(route);
                    }
                    Entry::Occupied(_) => {
                        tracing::warn!(namespace, service, mount, "dropping duplicate web route");
                    }
                }
            } else {
                let host = name::management_host(&scope.org, domain);
                if host.len() <= 253 {
                    self.routes.insert(
                        host,
                        HostRoutes {
                            host: PublicHost::Management,
                            control: Some(Arc::clone(&route)),
                            apps: BTreeMap::new(),
                        },
                    );
                }
                controls.insert(&scope.org, route);
            }
        }
        for scope in scopes.values() {
            let Some(control) = controls.get(&scope.org) else {
                continue;
            };
            let host = scope.host(domain);
            if host.len() <= 253 {
                self.routes.entry(host).or_default().control = Some(Arc::clone(control));
            }
        }
    }
}

type MetadataChange = Change<ObjectMeta>;

enum Change<T> {
    List(Vec<T>),
    Apply(T),
    Delete(T),
}

impl<T> Change<T> {
    fn update<K: Ord, V: PartialEq>(
        self,
        index: &mut Option<BTreeMap<K, V>>,
        key: impl Fn(&mut T) -> Option<K>,
        value: impl Fn(&K, &mut T) -> Option<V>,
    ) -> bool {
        match self {
            Self::List(objects) => {
                let next = objects
                    .into_iter()
                    .filter_map(|mut meta| {
                        let key = key(&mut meta)?;
                        let value = value(&key, &mut meta)?;
                        Some((key, value))
                    })
                    .collect();
                if index.as_ref() == Some(&next) {
                    return false;
                }
                *index = Some(next);
                true
            }
            Self::Apply(mut meta) => {
                let Some(key) = key(&mut meta) else {
                    return false;
                };
                let Some(index) = index.as_mut() else {
                    return false;
                };
                match value(&key, &mut meta) {
                    Some(value) if index.get(&key) != Some(&value) => {
                        index.insert(key, value);
                        true
                    }
                    Some(_) => false,
                    None => index.remove(&key).is_some(),
                }
            }
            Self::Delete(mut meta) => key(&mut meta)
                .and_then(|key| index.as_mut()?.remove(&key))
                .is_some(),
        }
    }
}

async fn list<T, K: Clone + std::fmt::Debug + serde::de::DeserializeOwned>(
    api: &Api<K>,
    selector: &str,
    project: fn(K) -> T,
) -> anyhow::Result<(String, Change<T>)> {
    // The client caps each response body. Page the results.
    let mut params = ListParams::default().labels(selector).limit(10);
    let mut objects = Vec::new();
    loop {
        let list = tokio::time::timeout(REQUEST_TIMEOUT, api.list(&params)).await??;
        objects.extend(list.items.into_iter().map(project));
        if let Some(token) = list.metadata.continue_.filter(|token| !token.is_empty()) {
            params = params.continue_token(&token);
        } else {
            let revision = list
                .metadata
                .resource_version
                .context("resource list has no resource version")?;
            return Ok((revision, Change::List(objects)));
        }
    }
}

async fn watch<K, T, F, Fut>(api: Api<K>, selector: &str, project: fn(K) -> T, mut update: F)
where
    K: Clone + std::fmt::Debug + serde::de::DeserializeOwned,
    F: FnMut(Change<T>) -> Fut,
    Fut: Future<Output = ()> + Send,
{
    const WATCH_SECONDS: u32 = 290;
    // Allow the server to close an idle watch even if it sends no bookmarks.
    let idle_timeout = Duration::from_secs(u64::from(WATCH_SECONDS)) + REQUEST_TIMEOUT;
    loop {
        let result = async {
            let (revision, initial) = list(&api, selector, project).await?;
            update(initial).await;
            let params = WatchParams::default()
                .labels(selector)
                .timeout(WATCH_SECONDS);
            let events =
                tokio::time::timeout(REQUEST_TIMEOUT, api.watch(&params, &revision)).await??;
            tokio::pin!(events);
            while let Some(event) = tokio::time::timeout(idle_timeout, events.try_next())
                .await
                .context("web discovery watch is idle")??
            {
                match event {
                    WatchEvent::Added(item) | WatchEvent::Modified(item) => {
                        update(Change::Apply(project(item))).await;
                    }
                    WatchEvent::Deleted(item) => {
                        update(Change::Delete(project(item))).await;
                    }
                    WatchEvent::Bookmark(_) => {}
                    WatchEvent::Error(error) => anyhow::bail!("web discovery watch: {error:?}"),
                }
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, resource = std::any::type_name::<K>(), "refresh web discovery");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Whether Kubernetes lists an address for the Service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAddress {
    Unknown,
    Listed,
    Absent,
}

type SliceHosts = BTreeMap<(String, String), String>;

struct Slice {
    key: Option<(String, String)>,
    host: Option<String>,
}

fn slice_host(slice: &EndpointSlice) -> Option<String> {
    let namespace = slice.metadata.namespace.as_deref()?;
    let service = slice
        .metadata
        .labels
        .as_ref()?
        .get("kubernetes.io/service-name")?;
    slice
        .endpoints
        .iter()
        .any(|endpoint| !endpoint.addresses.is_empty())
        .then(|| name::service_host(service, namespace))
}

/// Keep the route table and Service addresses independently.
#[derive(Debug)]
pub struct Releases {
    api: KubernetesApi,
    platform_domain: PlatformDomain,
    discovery: RwLock<Discovery>,
    slices: Arc<std::sync::RwLock<Option<SliceHosts>>>,
}

impl Releases {
    /// Start serving after the Namespace and Service lists arrive.
    pub fn new(api: KubernetesApi, platform_domain: PlatformDomain) -> Self {
        Self {
            api,
            platform_domain,
            discovery: RwLock::default(),
            slices: Arc::default(),
        }
    }

    /// Look up Service hosts in memory. The first complete list ends the unknown state.
    pub fn address_lookup(&self) -> impl Fn(&str) -> ServiceAddress + use<> {
        let slices = Arc::clone(&self.slices);
        move |host| {
            let slices = slices.read().expect("read Service addresses");
            match slices.as_ref() {
                None => ServiceAddress::Unknown,
                Some(hosts) if hosts.values().any(|value| value == host) => ServiceAddress::Listed,
                Some(_) => ServiceAddress::Absent,
            }
        }
    }

    /// Return the base domain for the public hosts.
    pub fn platform_domain(&self) -> &PlatformDomain {
        &self.platform_domain
    }

    /// Return whether the Namespace and Service lists have arrived, even if empty.
    pub async fn ready(&self) -> bool {
        self.discovery.read().await.ready()
    }

    /// Resolve a host and path from memory without waiting for Kubernetes.
    pub async fn route(&self, host: &str, path: &str) -> RouteLookup {
        let discovery = self.discovery.read().await;
        if !discovery.ready() {
            return RouteLookup::Loading;
        }
        match discovery
            .routes
            .get(host)
            .and_then(|routes| routes.route(path).map(|release| (routes.host, release)))
        {
            Some((host, release)) => RouteLookup::Found(host, Arc::clone(release)),
            None => RouteLookup::Missing,
        }
    }

    /// Maintain the route table until the caller stops polling the watches.
    pub async fn watch(&self) {
        self.watch_resources(self.api.client()).await;
    }

    async fn update(
        &self,
        change: MetadataChange,
        apply: fn(&mut Discovery, MetadataChange) -> bool,
    ) {
        let mut discovery = self.discovery.write().await;
        if apply(&mut discovery, change) {
            discovery.rebuild(&self.platform_domain);
        }
    }

    async fn watch_resources(&self, client: kube::Client) {
        let service_selector = format!("{WEB_RELEASE_LABEL}=true");
        let clients_selector = format!("{WEB_CLIENTS_LABEL}=true");
        tokio::join!(
            watch(
                Api::<PartialObjectMeta<Namespace>>::all(client.clone()),
                ROUTE_ORG_LABEL,
                |item| item.metadata,
                |change| self.update(change, Discovery::namespaces)
            ),
            watch(
                Api::<PartialObjectMeta<Service>>::all(client.clone()),
                &service_selector,
                |item| item.metadata,
                |change| self.update(change, Discovery::services)
            ),
            watch(
                Api::<PartialObjectMeta<Service>>::all(client.clone()),
                &clients_selector,
                |item| item.metadata,
                |change| self.update(change, Discovery::clients)
            ),
            watch(
                Api::<EndpointSlice>::all(client),
                "wasmcloud.dev/route-manager=true",
                |slice| Slice {
                    host: slice_host(&slice),
                    key: slice.metadata.namespace.zip(slice.metadata.name),
                },
                |change| {
                    change.update(
                        &mut self.slices.write().expect("write Service addresses"),
                        |slice| slice.key.take(),
                        |_, slice| slice.host.take(),
                    );
                    std::future::ready(())
                }
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use bytes::Bytes;
    use http_body_util::Full;
    use hyper::{Request, Response, header::ACCEPT};
    use serde_json::{Value, json};
    use tokio::sync::{Notify, mpsc};

    use super::*;

    fn namespace(name: &str, labels: Value) -> ObjectMeta {
        ObjectMeta {
            name: Some(name.to_owned()),
            labels: Some(serde_json::from_value(labels).unwrap()),
            ..ObjectMeta::default()
        }
    }

    fn annotated_service(name: &str, namespace: &str, release: &Value) -> Value {
        json!({"metadata":{"name":name,"namespace":namespace,"annotations":{
            (WEB_RELEASE_ANNOTATION):release.to_string()
        }}})
    }

    fn service(name: &str, namespace: &str, app: &str, pin: &str) -> Value {
        annotated_service(
            name,
            namespace,
            &json!({
                "project":"shop", "app":app, "digest":wamn_digest::bytes_sha256(pin.as_bytes())
            }),
        )
    }

    fn web_client(pin: &str) -> Value {
        json!({"package":"app","web":wamn_digest::bytes_sha256(pin.as_bytes())})
    }

    fn clients(env: &str, project: &str, apps: &Value) -> ObjectMeta {
        let name = name::web_clients_service(
            &"acme".parse().unwrap(),
            &project.parse().unwrap(),
            &env.parse().unwrap(),
        );
        let record = json!({"project":project, "apps":apps});
        ObjectMeta {
            name: Some(name),
            namespace: Some(format!("acme--{env}")),
            annotations: Some(BTreeMap::from([(
                WEB_CLIENTS_ANNOTATION.into(),
                record.to_string(),
            )])),
            ..ObjectMeta::default()
        }
    }

    fn env_labels(org: &str) -> Value {
        json!({(ROUTE_ORG_LABEL):org,"wamn.dev/env":"true","wamn.dev/org-workloads":"true"})
    }

    #[test]
    fn namespace_coordinates_scope_apps_and_share_control_across_the_org_hosts() {
        let mut discovery = Discovery::default();
        let domain = "example.test".parse().unwrap();
        let dev = "dev.acme.example.test";
        let apex = "acme.example.test";
        let mut prod_labels = env_labels("acme");
        prod_labels["wamn.dev/prod"] = json!("true");
        discovery.namespaces(MetadataChange::List(vec![
            namespace("acme--dev", env_labels("acme")),
            namespace("acme--test", env_labels("acme")),
            namespace("acme--main", prod_labels),
            namespace("other--dev", env_labels("acme")),
            namespace(
                "acme",
                json!({(ROUTE_ORG_LABEL):"acme","wamn.dev/org":"true"}),
            ),
        ]));
        assert!(!discovery.ready());
        let objects = [
            service("b-http", "acme--dev", "stock", "first"),
            service("c-http", "acme--dev", "stock", "duplicate"),
            service("d-http", "acme--dev", "orders", "orders"),
            service("a-http", "acme--main", "stock", "prod"),
            service("a-http", "other--dev", "stock", "foreign"),
            annotated_service(
                "c-acme-http",
                "acme",
                &json!({"digest":wamn_digest::bytes_sha256(b"control")}),
            ),
            annotated_service(
                "e-http",
                "acme--test",
                &json!({
                    "host":apex, "digest":wamn_digest::bytes_sha256(b"bad"),
                    "project":"shop", "app":"stock"
                }),
            ),
        ];
        discovery.services(MetadataChange::List(
            objects
                .into_iter()
                .map(|mut item| serde_json::from_value(item["metadata"].take()).unwrap())
                .collect(),
        ));
        assert!(!discovery.ready());
        discovery.clients(MetadataChange::List(vec![
            clients(
                "dev",
                "shop",
                &json!({"stock":web_client("first"), "orders":web_client("orders")}),
            ),
            clients("main", "shop", &json!({"stock":web_client("prod")})),
        ]));
        discovery.rebuild(&domain);
        assert!(discovery.ready());
        let routes = &discovery.routes;
        for (host, path, pin, upstream) in [
            (
                dev,
                "/shop/stock",
                "first",
                "b-http.acme--dev.svc.cluster.local",
            ),
            (
                dev,
                "/shop/orders/api/health",
                "orders",
                "d-http.acme--dev.svc.cluster.local",
            ),
            (
                apex,
                "/shop/stock/",
                "prod",
                "a-http.acme--main.svc.cluster.local",
            ),
        ] {
            let route = routes[host].route(path).unwrap();
            assert_eq!(
                route.client.as_ref().unwrap().web,
                wamn_digest::bytes_sha256(pin.as_bytes())
            );
            assert_eq!(
                route.release.digest,
                wamn_digest::bytes_sha256(pin.as_bytes())
            );
            assert_eq!(route.upstream_host, upstream);
        }
        let management = &routes["mgmt.acme.example.test"];
        assert_eq!(management.host, PublicHost::Management);
        assert!(management.apps.is_empty());
        assert_eq!(management.control, routes[apex].control);
        for host in [apex, dev, "test.acme.example.test"] {
            assert_eq!(routes[host].host, PublicHost::Application);
            for path in [
                "/",
                "/config.json",
                "/password/login",
                "/oauth/callback",
                "/wamn_control/control/mine",
            ] {
                let route = routes[host].route(path).unwrap();
                assert!(route.mount.is_none());
                assert!(route.client.is_none());
                assert_eq!(route.upstream_host, "c-acme-http.acme.svc.cluster.local");
            }
        }
        assert!(routes[apex].route("/shop/orders/api/health").is_none());
        assert!(routes[apex].route("/shop/orders/").unwrap().mount.is_none());
        assert!(
            routes[dev]
                .route("/shop/stockroom/")
                .unwrap()
                .mount
                .is_none()
        );
        assert!(routes["test.acme.example.test"].apps.is_empty());
        assert!(!routes.contains_key("other.example.test"));
        assert!(!routes.contains_key("main.acme.example.test"));
        assert!(!routes.contains_key("stock--acme.example.test"));

        assert!(discovery.namespaces(MetadataChange::Apply(namespace(
            "acme--dev",
            env_labels("other")
        ))));
        discovery.rebuild(&domain);
        assert!(!discovery.routes.contains_key(dev));
        assert!(discovery.routes.contains_key(apex));
    }

    fn app_discovery() -> Discovery {
        let mut discovery = Discovery::default();
        discovery.namespaces(MetadataChange::List(vec![
            namespace("acme--dev", env_labels("acme")),
            namespace("acme--test", env_labels("acme")),
            namespace(
                "acme",
                json!({(ROUTE_ORG_LABEL):"acme","wamn.dev/org":"true"}),
            ),
        ]));
        let app = |project: &str| {
            let mut service = annotated_service(
                &format!("{project}-http"),
                "acme--dev",
                &json!({
                    "project":project, "app":"stock", "digest":wamn_digest::bytes_sha256(b"release")
                }),
            );
            serde_json::from_value(service["metadata"].take()).unwrap()
        };
        discovery.services(MetadataChange::List(vec![app("shop"), app("store")]));
        discovery
    }

    #[test]
    fn client_changes_keep_the_app_release() {
        let mut discovery = app_discovery();
        let domain = "example.test".parse().unwrap();
        let host = "dev.acme.example.test";
        let record = |pin| clients("dev", "shop", &json!({"stock":web_client(pin)}));
        discovery.clients(MetadataChange::List(vec![record("first")]));
        discovery.rebuild(&domain);
        let first = Arc::clone(discovery.routes[host].route("/shop/stock/").unwrap());
        assert_eq!(
            first.client.as_ref().unwrap().web,
            wamn_digest::bytes_sha256(b"first")
        );
        for (change, pin) in [
            (MetadataChange::Apply(record("second")), "second"),
            (MetadataChange::List(vec![record("relisted")]), "relisted"),
        ] {
            assert!(discovery.clients(change));
            discovery.rebuild(&domain);
            let updated = discovery.routes[host].route("/shop/stock/").unwrap();
            assert_eq!(updated.release, first.release);
            assert_eq!(
                updated.client.as_ref().unwrap().web,
                wamn_digest::bytes_sha256(pin.as_bytes())
            );
        }
        assert!(discovery.clients(MetadataChange::Delete(record("relisted"))));
        discovery.rebuild(&domain);
        assert!(
            discovery.routes[host]
                .route("/shop/stock/")
                .unwrap()
                .client
                .is_none()
        );
        assert!(discovery.clients(MetadataChange::Apply(record("restored"))));
        discovery.rebuild(&domain);
        assert!(
            discovery.routes[host]
                .route("/shop/stock/")
                .unwrap()
                .client
                .is_some()
        );
        assert!(discovery.clients(MetadataChange::Apply(clients(
            "dev",
            "shop",
            &json!({"orders":web_client("other")}),
        ))));
        discovery.rebuild(&domain);
        let routes = &discovery.routes[host];
        assert!(routes.route("/shop/stock/").unwrap().client.is_none());
        assert!(routes.route("/shop/orders/").is_none());
    }

    #[test]
    fn clients_require_the_project_service_in_the_app_environment() {
        let mut discovery = app_discovery();
        let apps = json!({"stock":web_client("foreign")});
        let mut wrong_name = clients("dev", "shop", &apps);
        wrong_name.name = clients("dev", "store", &json!({})).name;
        let mut org = clients("dev", "shop", &apps);
        org.namespace = Some("acme".into());
        discovery.clients(MetadataChange::List(vec![
            wrong_name,
            org,
            clients("test", "shop", &apps),
        ]));
        discovery.rebuild(&"example.test".parse().unwrap());
        let routes = &discovery.routes["dev.acme.example.test"];
        assert!(routes.route("/shop/stock/").unwrap().client.is_none());
        assert!(routes.route("/store/stock/").unwrap().client.is_none());
    }

    #[test]
    fn missing_web_digest_removes_only_the_affected_projects_client() {
        let mut discovery = app_discovery();
        let domain = "example.test".parse().unwrap();
        discovery.clients(MetadataChange::List(vec![
            clients("dev", "shop", &json!({"stock":web_client("first")})),
            clients("dev", "store", &json!({"stock":web_client("other")})),
        ]));
        discovery.rebuild(&domain);
        let host = "dev.acme.example.test";
        assert!(
            discovery.routes[host]
                .route("/shop/stock/")
                .unwrap()
                .client
                .is_some()
        );
        assert!(discovery.clients(MetadataChange::Apply(clients(
            "dev",
            "shop",
            &json!({"stock":{"package":"app"}}),
        ))));
        discovery.rebuild(&domain);
        let routes = &discovery.routes[host];
        assert!(routes.route("/shop/stock/").unwrap().client.is_none());
        assert_eq!(
            routes
                .route("/store/stock/")
                .unwrap()
                .client
                .as_ref()
                .unwrap()
                .web,
            wamn_digest::bytes_sha256(b"other")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn slice_watch_tracks_service_addresses_independently_of_routes() {
        use tokio::sync::oneshot;

        let ns = "acme--dev";
        let (requests, mut slices) = mpsc::unbounded_channel();
        let (started, mut watches) = mpsc::unbounded_channel();
        let transport = tower::service_fn(move |request: Request<kube::client::Body>| {
            let (reply, response) = oneshot::channel::<String>();
            let query = request.uri().query().unwrap_or_default();
            let watching = query.contains("watch=true");
            let items = match request.uri().path() {
                "/apis/discovery.k8s.io/v1/endpointslices" => {
                    assert!(query.contains("labelSelector=wasmcloud.dev%2Froute-manager%3Dtrue"));
                    assert!(!request.headers().get(ACCEPT).is_some_and(|value| {
                        value.to_str().unwrap().contains("PartialObjectMetadata")
                    }));
                    requests.send((watching, reply)).unwrap();
                    None
                }
                "/api/v1/namespaces" => {
                    Some(json!([{"metadata":{"name":ns,"labels":env_labels("acme")}}]))
                }
                "/api/v1/services" => Some(json!([service("app-http", ns, "app", "first")])),
                path => panic!("unexpected Kubernetes request {path}"),
            };
            if items.is_some() && watching {
                started.send(()).unwrap();
            }
            async move {
                let body = match items {
                    None => response.await.unwrap(),
                    Some(_) if watching => return std::future::pending().await,
                    Some(items) => {
                        json!({"metadata":{"resourceVersion":"1"},"items":items}).to_string()
                    }
                };
                Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(body))))
            }
        });
        let api =
            KubernetesApi::from_config(kube::Config::new("http://127.0.0.1:1".parse().unwrap()))
                .unwrap();
        let releases = Releases::new(api, "example.test".parse().unwrap());
        let address = releases.address_lookup();
        let slice = |name: &str, namespace: &str, endpoints: &Value| {
            json!({
                "metadata":{"name":name,"namespace":namespace,"labels":{"kubernetes.io/service-name":"app-http"}},
                "addressType":"IPv4","endpoints":endpoints
            })
        };
        let endpoints = json!([{"addresses":["192.0.2.1"],"conditions":{"ready":false}}]);
        let check = async {
            let (watching, list) = slices.recv().await.unwrap();
            assert!(!watching);
            watches.recv().await.unwrap();
            watches.recv().await.unwrap();
            watches.recv().await.unwrap();
            assert!(releases.ready().await);
            let RouteLookup::Found(_, route) =
                releases.route("dev.acme.example.test", "/shop/app/").await
            else {
                panic!("missing app route");
            };
            let host = &route.upstream_host;
            assert_eq!(address(host), ServiceAddress::Unknown);
            let third = slice("third", "acme--test", &endpoints);
            list.send(
                json!({"metadata":{"resourceVersion":"2"},"items":[
                    slice("first", ns, &endpoints), slice("second", ns, &json!([])),
                    slice("first", "acme--other", &endpoints), third
                ]})
                .to_string(),
            )
            .unwrap();
            let (watching, events) = slices.recv().await.unwrap();
            assert!(watching);
            assert_eq!(address(host), ServiceAddress::Listed);
            assert_eq!(address("missing"), ServiceAddress::Absent);
            let deleted_host = name::service_host("app-http", "acme--test");
            assert_eq!(address(&deleted_host), ServiceAddress::Listed);
            events
                .send(format!(
                    "{}\n{}\n{}\n",
                    json!({"type":"MODIFIED","object":slice("first", ns, &json!([]))}),
                    json!({"type":"DELETED","object":third}),
                    json!({"type":"ERROR","object":{"code":410,"reason":"Expired"}})
                ))
                .unwrap();
            let (watching, relist) = slices.recv().await.unwrap();
            assert!(!watching);
            assert_eq!(address(host), ServiceAddress::Absent);
            assert_eq!(address(&deleted_host), ServiceAddress::Absent);
            assert_eq!(
                address(&name::service_host("app-http", "acme--other")),
                ServiceAddress::Listed
            );
            relist
                .send(json!({"metadata":{"resourceVersion":"4"},"items":[]}).to_string())
                .unwrap();
            let (watching, _events) = slices.recv().await.unwrap();
            assert!(watching);
            assert_eq!(
                address(&name::service_host("app-http", "acme--other")),
                ServiceAddress::Absent
            );
        };
        tokio::select! {
            () = releases.watch_resources(kube::Client::new(transport, ns)) => panic!("watch stopped"),
            result = tokio::time::timeout(Duration::from_secs(5), check) => result.unwrap(),
        }
    }

    #[tokio::test]
    async fn service_watch_retains_routes_until_relist_and_applies_event_changes() {
        let host = "dev.acme.example.test";
        let ns = "acme--dev";
        let first = service("app-http", ns, "app", "first");
        let second = service("app-http", ns, "app", "updated");
        let mut responses = [
            ("limit=", json!({"metadata":{"resourceVersion":"1","continue":"next"},"items":[]}).to_string()),
            ("continue=next", json!({"metadata":{"resourceVersion":"1"},"items":[first]}).to_string()),
            ("resourceVersion=1", format!("{}\n{}\n",
                json!({"type":"MODIFIED","object":second}),
                json!({"type":"ERROR","object":{"code":410,"reason":"Expired"}}),
            )),
            ("limit=", json!({"metadata":{"resourceVersion":"3"},"items":[service("replacement-http", ns, "app", "relisted")]}).to_string()),
            ("resourceVersion=3", format!("{}\n", json!({"type":"DELETED","object":{
                "metadata":{"name":"replacement-http","namespace":ns}
            }}))),
        ].into_iter();
        let relist = Arc::new(Notify::new());
        let resume = Arc::clone(&relist);
        let transport = tower::service_fn(move |request: Request<kube::client::Body>| {
            let response = responses.next();
            let resume = Arc::clone(&resume);
            async move {
                let Some((expected_query, response)) = response else {
                    return std::future::pending().await;
                };
                let query = request.uri().query().unwrap_or_default();
                assert!(query.contains(expected_query), "{query}");
                let accept = request.headers()[ACCEPT].to_str().unwrap();
                if query.contains("watch=true") {
                    assert!(!accept.contains("PartialObjectMetadataList"));
                } else {
                    assert!(accept.contains("PartialObjectMetadataList"));
                    if response.contains("replacement-http") {
                        resume.notified().await;
                    }
                }
                assert!(accept.contains("as=PartialObjectMetadata"));
                Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(response))))
            }
        });
        let client = kube::Client::new(transport, ns);
        let (changes, mut updates) = mpsc::unbounded_channel();
        let watcher = tokio::spawn(async move {
            watch(
                Api::<PartialObjectMeta<Service>>::all(client),
                "",
                |item| item.metadata,
                |change| {
                    changes.send(change).unwrap();
                    std::future::ready(())
                },
            )
            .await;
        });

        let mut discovery = Discovery::default();
        let domain = "example.test".parse().unwrap();
        discovery.namespaces(MetadataChange::List(vec![namespace(
            ns,
            env_labels("acme"),
        )]));
        discovery.clients(MetadataChange::List(vec![clients(
            "dev",
            "shop",
            &json!({"app":web_client("web")}),
        )]));
        tokio::time::timeout(Duration::from_secs(5), async {
            for pin in [b"first".as_slice(), b"updated"] {
                assert!(discovery.services(updates.recv().await.unwrap()));
                discovery.rebuild(&domain);
                let route = discovery.routes[host].route("/shop/app/").unwrap();
                assert_eq!(route.release.digest, wamn_digest::bytes_sha256(pin));
                assert_eq!(
                    route.client.as_ref().unwrap().web,
                    wamn_digest::bytes_sha256(b"web")
                );
            }
            relist.notify_one();
            assert!(discovery.services(updates.recv().await.unwrap()));
            discovery.rebuild(&domain);
            let route = discovery.routes[host].route("/shop/app/").unwrap();
            assert_eq!(route.release.digest, wamn_digest::bytes_sha256(b"relisted"));
            assert_eq!(
                route.client.as_ref().unwrap().web,
                wamn_digest::bytes_sha256(b"web")
            );
            assert!(discovery.services(updates.recv().await.unwrap()));
            discovery.rebuild(&domain);
            assert!(!discovery.routes.contains_key(host));
        })
        .await
        .expect("apply watch updates and the replacement list");
        watcher.abort();
    }
}
