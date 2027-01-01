//! Cluster observations and resource mutations for deployment.

use anyhow::{Context as _, ensure};
use k8s_openapi::api::{
    apps::v1::{Deployment, ReplicaSet},
    core::v1::{ConfigMap, PersistentVolumeClaim, Pod, Secret},
};
use kube::{
    Api, ResourceExt as _,
    api::{DeleteParams, DynamicObject, ListParams, Preconditions},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, num::NonZeroU32, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};
use wamn_kubernetes_client::client::{
    KubernetesApi, REQUEST_TIMEOUT, WORKLOAD_KIND, ready, resource, status_matches, wait_named,
    workloads,
};
use wamn_registry::{AppName, Triple, name};

use crate::web_release::{PACKAGE_DIGEST_ANNOTATION, RELEASE_REVISION_ANNOTATION};
use crate::{Target, helm};

const READER_SELECTOR: &str = "app.kubernetes.io/name=wamn-cdc-reader";

fn finished(pod: &Pod) -> bool {
    pod_finished(
        pod.status
            .as_ref()
            .and_then(|status| status.phase.as_deref()),
    )
}

/// A terminal pod can remain listed after its containers stop.
pub fn pod_finished(phase: Option<&str>) -> bool {
    matches!(phase, Some("Succeeded" | "Failed"))
}

/// The environment ConfigMap that carries installation settings for PostgreSQL.
pub const POSTGRES_SETTINGS_CONFIG_MAP: &str = "wamn-platform";

/// The ConfigMap data key for the installation PostgreSQL settings.
pub const POSTGRES_SETTINGS_KEY: &str = "postgres.json";

/// The existing project Cluster observed before restore.
#[derive(Debug)]
pub struct RestoreCluster {
    pub uid: String,
    pub deleting: bool,
    pub data: Value,
}

/// Installation settings for project databases in an environment.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PostgresSettings {
    /// The image for the project database Cluster.
    pub image: String,
    /// The destination for projects that enable backups.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<PostgresBackupSettings>,
}

/// Platform storage settings before an environment selects its bucket.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformBackup {
    pub bucket_prefix: String,
    #[serde(flatten)]
    pub storage: BackupStorage,
}

/// The resolved destination for project backups.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PostgresBackupSettings {
    pub bucket: String,
    #[serde(flatten)]
    pub storage: BackupStorage,
}

/// S3 uses a local Secret. GCS uses the pod identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "provider", rename_all = "lowercase", deny_unknown_fields)]
pub enum BackupStorage {
    S3 {
        #[serde(deserialize_with = "s3_endpoint")]
        endpoint: String,
        secret: String,
    },
    Gcs {},
}

fn s3_endpoint<'de, D: serde::Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let endpoint = String::deserialize(input)?;
    if url::Url::parse(&endpoint).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    }) {
        return Ok(endpoint);
    }
    Err(serde::de::Error::custom("invalid S3 endpoint"))
}

#[test]
fn backup_storage_rejects_fields_from_another_provider() {
    let storage = |endpoint: &str| {
        serde_json::from_value::<PlatformBackup>(serde_json::json!({
            "bucketPrefix":"example", "provider":"s3", "secret":"backup", "endpoint":endpoint
        }))
    };
    for endpoint in ["http://store:9000", "https://example.invalid/path"] {
        assert!(storage(endpoint).is_ok());
    }
    for endpoint in [
        "https://",
        "ftp://example.invalid",
        "https://user@example.invalid",
        "https://example.invalid?x",
        "https://example.invalid#x",
    ] {
        assert!(storage(endpoint).is_err());
    }
    for value in [
        serde_json::json!({"bucketPrefix":"example","provider":"gcs","endpoint":"https://example.invalid"}),
        serde_json::json!({"bucketPrefix":"example","provider":"s3","endpoint":"https://example.invalid"}),
        serde_json::json!({"bucketPrefix":"example","provider":"gcs","bucket":"example"}),
    ] {
        assert!(serde_json::from_value::<PlatformBackup>(value).is_err());
    }
}

/// Read the project database for either bootstrap method.
///
/// # Errors
/// Returns an error if the annotation is absent or identifies another Cluster.
pub fn project_database(cluster: &DynamicObject) -> anyhow::Result<&str> {
    let database = cluster
        .metadata
        .annotations
        .as_ref()
        .and_then(|annotations| annotations.get("wamn.dev/database"))
        .context("project Cluster has no database annotation")?;
    ensure!(
        cluster.metadata.name.as_deref() == Some(name::project_cluster(database).as_str()),
        "project Cluster database mismatch"
    );
    Ok(database)
}

/// Check whether Helm can resolve an ObjectStore before installing the system database.
///
/// # Errors
/// Returns an error if Kubernetes cannot read the resource definition.
pub async fn object_store_defined(target: &Target) -> anyhow::Result<bool> {
    use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
    let definitions = Api::<CustomResourceDefinition>::all(target.client.client());
    Ok(
        request(definitions.get_opt("objectstores.barmancloud.cnpg.io"))
            .await?
            .is_some(),
    )
}

async fn request<T>(
    request: impl Future<Output = Result<T, kube::Error>>,
) -> Result<T, kube::Error> {
    timeout(REQUEST_TIMEOUT, request)
        .await
        .map_err(|error| kube::Error::Service(error.into()))?
}

fn belongs_to_release(object: &DynamicObject, release: &str) -> bool {
    object
        .annotations()
        .get("meta.helm.sh/release-name")
        .is_some_and(|name| name == release)
}

fn kept_by_release(object: &DynamicObject, release: &str) -> bool {
    belongs_to_release(object, release)
        && object
            .annotations()
            .get("helm.sh/resource-policy")
            .is_some_and(|policy| policy == "keep")
}

/// Wait until every application workload of the release runs this release on the desired hosts.
pub(crate) async fn check_app_workloads(
    target: &Target,
    release: &str,
    manifest: &[u8],
    deadline: Instant,
) -> anyhow::Result<()> {
    let expected = app_workloads(target, manifest)?;
    let daemon_sets = workloads(target.client.client(), &target.namespace);
    let instances = resource(
        target.client.client(),
        &target.namespace,
        "runtime.wasmcloud.dev",
        "v1alpha1",
        "Workload",
        "workloads",
    );
    let mut pending = String::new();
    timeout_at(deadline, async {
        while let Some(reason) = read_app_workloads(&daemon_sets, &instances, &expected).await? {
            pending = reason;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok(())
    })
    .await
    .with_context(|| {
        if pending.is_empty() {
            format!("timed out waiting for release {release}")
        } else {
            format!("timed out waiting for release {release}: {pending}")
        }
    })?
}

async fn read_app_workloads(
    daemon_sets: &Api<DynamicObject>,
    instances: &Api<DynamicObject>,
    expected: &[Value],
) -> anyhow::Result<Option<String>> {
    let mut workloads = Vec::with_capacity(expected.len());
    for workload in expected {
        let name = workload["metadata"]["name"]
            .as_str()
            .context("Helm workload has no name")?;
        let Some(daemon_set) = daemon_sets
            .get_opt(name)
            .await
            .with_context(|| format!("read Helm workload {name}"))?
        else {
            return Ok(Some(format!("workload {name} is absent")));
        };
        workloads.push((name, workload, daemon_set));
    }
    let instances = instances
        .list(&ListParams::default())
        .await
        .context("list workload instances")?;
    for (name, workload, daemon_set) in workloads {
        if let Some(reason) = app_workload_pending(workload, &daemon_set, &instances.items)
            .with_context(|| format!("check workload {name}"))?
        {
            return Ok(Some(format!("workload {name}: {reason}")));
        }
    }
    Ok(None)
}

/// Why the status of a WorkloadDaemonSet does not yet show every desired host
/// ready and updated, or `None` when it does.
pub fn hosts_pending(daemon_set: &DynamicObject) -> Option<String> {
    if !ready(daemon_set) {
        return Some("workload is not Ready".into());
    }
    let status = &daemon_set.data["status"];
    let hosts = |field: &str| status[field].as_i64().unwrap_or(0);
    let (desired, ready, updated) = (
        hosts("desiredHosts"),
        hosts("readyHosts"),
        hosts("updatedHosts"),
    );
    (desired == 0 || ready != desired || updated != desired)
        .then(|| format!("{ready} ready and {updated} updated of {desired} desired hosts"))
}

/// The operator can report status for the previous template and retain old
/// instances on unschedulable hosts. Check the template and host status, then
/// count only controlled, Ready instances with this release's digest and revision
/// that are not being deleted. The count must equal desired hosts times replicas per host.
fn app_workload_pending(
    workload: &Value,
    daemon_set: &DynamicObject,
    instances: &[DynamicObject],
) -> anyhow::Result<Option<String>> {
    let template = &workload["spec"]["template"]["annotations"];
    let keys = [PACKAGE_DIGEST_ANNOTATION, RELEASE_REVISION_ANNOTATION];
    for key in keys {
        let expected = template[key]
            .as_str()
            .with_context(|| format!("Helm workload template has no {key} annotation"))?;
        if daemon_set.data["spec"]["template"]["annotations"][key].as_str() != Some(expected) {
            return Ok(Some(format!("unexpected {key} annotation")));
        }
    }
    if let Some(reason) = hosts_pending(daemon_set) {
        return Ok(Some(reason));
    }
    let uid = daemon_set
        .metadata
        .uid
        .as_deref()
        .context("workload has no UID")?;
    let mut current = 0;
    for instance in instances {
        let metadata = &instance.metadata;
        if metadata.deletion_timestamp.is_none()
            && metadata
                .owner_references
                .iter()
                .flatten()
                .any(|owner| owner.controller == Some(true) && owner.uid == uid)
            && metadata.annotations.as_ref().is_some_and(|annotations| {
                keys.iter()
                    .all(|&key| annotations.get(key).map(String::as_str) == template[key].as_str())
            })
            && ready(instance)
        {
            current += 1;
        }
    }
    // The runtime operator places one instance on each host when the spec sets no count.
    let per_host = daemon_set.data["spec"]["replicasPerHost"]
        .as_i64()
        .unwrap_or(1);
    let expected = daemon_set.data["status"]["desiredHosts"]
        .as_i64()
        .unwrap_or(0)
        * per_host;
    Ok(
        (current != expected)
            .then(|| format!("{current} of {expected} instances run this release")),
    )
}

fn app_workloads(target: &Target, mut manifest: &[u8]) -> anyhow::Result<Vec<Value>> {
    let mut expected = Vec::new();
    for document in helm::manifest_documents(&mut manifest) {
        let document = document?;
        if document["kind"] == WORKLOAD_KIND {
            ensure!(
                document["metadata"]["namespace"] == target.namespace,
                "Helm workload is outside the selected namespace"
            );
            expected.push(document);
        }
    }
    ensure!(
        !expected.is_empty(),
        "Helm release contains no application workloads"
    );
    Ok(expected)
}

fn instance_ready(pod: &Pod) -> bool {
    pod.status
        .as_ref()
        .and_then(|status| status.conditions.as_ref())
        .is_some_and(|conditions| {
            conditions
                .iter()
                .any(|condition| condition.type_ == "Ready" && condition.status == "True")
        })
}

fn ready_condition(object: &DynamicObject) -> Option<&Value> {
    object.data["status"]["conditions"]
        .as_array()?
        .iter()
        .find(|condition| condition["type"] == "Ready")
}

fn current_ready_condition(object: &DynamicObject) -> Option<&Value> {
    let generation = object.metadata.generation?;
    ready_condition(object)
        .filter(|condition| condition["observedGeneration"].as_i64() == Some(generation))
}

fn cluster_ready(object: &DynamicObject) -> bool {
    current_ready_condition(object).is_some_and(|condition| condition["status"] == "True")
}

fn certificate_ready(object: &DynamicObject) -> bool {
    ready(object)
        && ready_condition(object).is_some_and(|condition| {
            condition["observedGeneration"].is_null()
                || condition["observedGeneration"].as_i64() == object.metadata.generation
        })
}

fn primary_and_standby_ready(object: &DynamicObject) -> bool {
    // Ready can still be false while the remaining standbys start.
    let status = &object.data["status"];
    let primary = &status["currentPrimary"];
    current_ready_condition(object).is_some()
        && primary.as_str().is_some_and(|name| !name.is_empty())
        && status["instancesStatus"]["healthy"]
            .as_array()
            .is_some_and(|healthy| healthy.len() >= 2 && healthy.contains(primary))
}

fn database_clusters(api: &KubernetesApi, namespace: &str) -> Api<DynamicObject> {
    resource(
        api.client(),
        namespace,
        "postgresql.cnpg.io",
        "v1",
        "Cluster",
        "clusters",
    )
}

/// Read the named database Cluster. A missing Cluster has no data.
pub async fn database_cluster(
    api: &KubernetesApi,
    namespace: &str,
    cluster: &str,
) -> Result<Option<Value>, kube::Error> {
    Ok(request(database_clusters(api, namespace).get_opt(cluster))
        .await?
        .map(|object| object.data))
}

/// Read the backup store for the named database Cluster.
pub async fn backup_store(
    api: &KubernetesApi,
    namespace: &str,
    cluster: &str,
) -> Result<Value, kube::Error> {
    let stores = resource(
        api.client(),
        namespace,
        "barmancloud.cnpg.io",
        "v1",
        "ObjectStore",
        "objectstores",
    );
    Ok(request(stores.get(&format!("{cluster}-store"))).await?.data)
}

impl Target {
    pub async fn delete_unready_database_pods(&self, cluster: &str) -> anyhow::Result<Vec<String>> {
        let pods = Api::<Pod>::namespaced(self.client.client(), &self.namespace);
        let params = ListParams::default().labels(&format!(
            "cnpg.io/cluster={cluster},cnpg.io/podRole=instance"
        ));
        let mut deleted = Vec::new();
        for pod in request(pods.list(&params)).await?.items {
            if instance_ready(&pod) {
                continue;
            }
            let name = pod.metadata.name.context("database pod name")?;
            request(pods.delete(&name, &DeleteParams::default()))
                .await
                .with_context(|| format!("delete database pod {name}"))?;
            deleted.push(name);
        }
        Ok(deleted)
    }

    /// Wait for the primary and one standby of a new Cluster.
    pub async fn wait_database_primary_and_standby(
        &self,
        cluster: &str,
        timeout: Duration,
    ) -> anyhow::Result<()> {
        self.wait_database(cluster, timeout, primary_and_standby_ready)
            .await
    }

    pub async fn wait_database_cluster(
        &self,
        cluster: &str,
        timeout: Duration,
    ) -> anyhow::Result<()> {
        self.wait_database(cluster, timeout, cluster_ready).await
    }

    async fn wait_database(
        &self,
        cluster: &str,
        timeout: Duration,
        ready: fn(&DynamicObject) -> bool,
    ) -> anyhow::Result<()> {
        let clusters = database_clusters(&self.client, &self.namespace);
        wait_named(&clusters, cluster, timeout, |object| {
            Ok(object.filter(ready).map(drop))
        })
        .await
    }

    pub async fn has_reader_deployment(&self, triple: &Triple) -> Result<bool, kube::Error> {
        let name = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
        let deployments = Api::<Deployment>::namespaced(self.client.client(), &self.namespace);
        Ok(request(deployments.get_opt(&name)).await?.is_some())
    }

    fn certificates(&self) -> Api<DynamicObject> {
        resource(
            self.client.client(),
            &self.namespace,
            "cert-manager.io",
            "v1",
            "Certificate",
            "certificates",
        )
    }

    /// Wait for all Certificates owned by this release in the target namespace.
    pub async fn wait_release_certificates(
        &self,
        release: &str,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let certificates = self.certificates();
        let mut pending = Vec::new();
        timeout_at(deadline, async {
            loop {
                let listed = request(certificates.list(&ListParams::default())).await?;
                pending.clear();
                for cert in listed.items {
                    if belongs_to_release(&cert, release) && !certificate_ready(&cert) {
                        pending.push(cert.name_any());
                    }
                }
                if pending.is_empty() {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .map_err(anyhow::Error::from)
        .flatten()
        .with_context(|| {
            format!(
                "wait for Certificates of {}/{release}, pending {:?}",
                self.namespace, pending
            )
        })
    }

    pub async fn wait_database_certificates(
        &self,
        owner: &str,
        capture: &str,
    ) -> anyhow::Result<()> {
        let certificates = self.certificates();
        let wait_certificate = |name| {
            wait_named(&certificates, name, Duration::from_secs(120), |object| {
                Ok(object.filter(ready).map(drop))
            })
        };
        tokio::try_join!(wait_certificate(owner), wait_certificate(capture),)?;
        Ok(())
    }

    /// List the host Pods for the specified host group.
    pub async fn host_pods(&self, release_name: &str) -> anyhow::Result<Value> {
        let selector = wamn_registry::name::host_selector(release_name);
        let pods = Api::<Pod>::namespaced(self.client.client(), &self.namespace);
        let objects = request(pods.list(&ListParams::default().labels(&selector)))
            .await
            .with_context(|| format!("list host Pods for {release_name}"))?;
        serde_json::to_value(objects).context("encode the pod list")
    }

    /// After org admission closes, let earlier Jobs finish before observing their effects.
    pub async fn require_compute_stopped(
        &self,
        org: &wamn_registry::OrgId,
        env: &wamn_registry::EnvName,
    ) -> anyhow::Result<()> {
        let namespace = name::env_key(org, env);
        crate::job::wait_for_workers(&self.client, &namespace).await?;
        let pods = Api::<Pod>::namespaced(self.client.client(), &namespace);
        let hosts = name::host_selector(&name::env_host_name(org, env));
        for selector in [hosts.as_str(), READER_SELECTOR] {
            let listed = request(pods.list(&ListParams::default().labels(selector))).await?;
            ensure!(
                listed.items.iter().all(finished),
                "compute pods remain in {namespace}"
            );
        }
        Ok(())
    }

    /// Read the installation PostgreSQL settings for the target environment.
    ///
    /// # Errors
    /// Returns an error if Kubernetes cannot read the settings or the settings are invalid.
    pub async fn postgres_settings(&self) -> anyhow::Result<PostgresSettings> {
        let maps = Api::<ConfigMap>::namespaced(self.client.client(), &self.namespace);
        let configuration = request(maps.get_opt(POSTGRES_SETTINGS_CONFIG_MAP))
            .await?
            .context("installation configuration is absent")?;
        let postgres = configuration
            .data
            .as_ref()
            .and_then(|data| data.get(POSTGRES_SETTINGS_KEY))
            .context("installation PostgreSQL settings are absent")?;
        serde_json::from_str(postgres).context("decode installation PostgreSQL settings")
    }

    /// Delete the checked reader and wait for Kubernetes to remove its dependents.
    pub async fn stop_reader(
        &self,
        triple: &Triple,
        reader_uid: Option<String>,
    ) -> anyhow::Result<()> {
        let name = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
        let deployments = Api::<Deployment>::namespaced(self.client.client(), &self.namespace);
        if let Some(uid) = reader_uid {
            let options = DeleteParams {
                preconditions: Some(Preconditions {
                    uid: Some(uid),
                    resource_version: None,
                }),
                ..DeleteParams::foreground()
            };
            match request(deployments.delete(&name, &options)).await {
                Ok(_) => {}
                Err(error) if status_matches(&error, 404, "NotFound") => {}
                Err(error) => return Err(error).context("delete the CDC reader Deployment"),
            }
        }
        wait_named(&deployments, &name, Duration::from_secs(120), |object| {
            Ok(object.is_none().then_some(()))
        })
        .await?;
        self.wait_reader_dependents(triple, true).await
    }

    /// Wait for reader pods, including pods left by an interrupted Deployment delete.
    pub async fn wait_reader_stopped(&self, triple: &Triple) -> anyhow::Result<()> {
        self.wait_reader_dependents(triple, false).await
    }

    async fn wait_reader_dependents(
        &self,
        triple: &Triple,
        check_replica_sets: bool,
    ) -> anyhow::Result<()> {
        let project_env_key = name::project_env_key(&triple.org, &triple.project, &triple.env);
        let selector = format!("{READER_SELECTOR},app.kubernetes.io/instance={project_env_key}");
        let pods = Api::<Pod>::namespaced(self.client.client(), &self.namespace);
        let replica_sets = check_replica_sets
            .then(|| Api::<ReplicaSet>::namespaced(self.client.client(), &self.namespace));
        let params = ListParams::default().labels(&selector);
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                let no_replica_sets = match &replica_sets {
                    Some(replica_sets) => replica_sets.list(&params).await?.items.is_empty(),
                    None => true,
                };
                if no_replica_sets && pods.list(&params).await?.items.iter().all(finished) {
                    break Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("wait for the old CDC reader to stop")??;
        Ok(())
    }

    pub async fn wait_reader_ready(&self, triple: &Triple) -> anyhow::Result<()> {
        let name = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
        let deployments = Api::<Deployment>::namespaced(self.client.client(), &self.namespace);
        wait_named(&deployments, &name, Duration::from_secs(120), |object| {
            Ok(object
                .filter(|deployment| {
                    let Some(status) = &deployment.status else {
                        return false;
                    };
                    let desired = deployment
                        .spec
                        .as_ref()
                        .and_then(|spec| spec.replicas)
                        .unwrap_or(1);
                    let updated = status.updated_replicas.unwrap_or(0);
                    deployment
                        .metadata
                        .generation
                        .zip(status.observed_generation)
                        .is_some_and(|(generation, observed)| generation <= observed)
                        && updated >= desired
                        && status.replicas.unwrap_or(0) <= updated
                        && status.available_replicas.unwrap_or(0) >= updated
                })
                .map(drop))
        })
        .await
    }

    pub async fn reader_exists(&self, triple: &Triple) -> anyhow::Result<bool> {
        let reader = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
        self.has_reader_deployment(triple)
            .await
            .with_context(|| format!("read CDC reader Deployment {reader}"))
    }

    /// Read the table target when the project chart declares a Publication.
    pub async fn publication_target(&self, database: &str) -> anyhow::Result<Option<Value>> {
        Ok(request(self.publications().get_opt(database))
            .await?
            .map(|mut object| object.data["spec"]["target"].take()))
    }

    /// Remove a Publication with the expected PostgreSQL reclaim policy.
    pub async fn remove_publication(&self, database: &str, reclaim: &str) -> anyhow::Result<()> {
        let publications = self.publications();
        if let Some(object) = request(publications.get_opt(database)).await? {
            ensure!(
                object.data["spec"]["publicationReclaimPolicy"] == reclaim,
                "publication {database} must use reclaim policy {reclaim} before removal"
            );
            let options = DeleteParams {
                preconditions: Some(Preconditions {
                    uid: object.metadata.uid,
                    resource_version: None,
                }),
                ..DeleteParams::foreground()
            };
            match request(publications.delete(database, &options)).await {
                Ok(_) => {}
                Err(error) if status_matches(&error, 404, "NotFound") => {}
                Err(error) => return Err(error).context("remove the capture Publication"),
            }
        }
        wait_named(
            &publications,
            database,
            Duration::from_secs(120),
            |object| Ok(object.is_none().then_some(())),
        )
        .await
    }

    fn publications(&self) -> Api<DynamicObject> {
        resource(
            self.client.client(),
            &self.namespace,
            "postgresql.cnpg.io",
            "v1",
            "Publication",
            "publications",
        )
    }

    /// Remove only this project's entry from the shared environment Secret.
    pub async fn remove_credentials(&self, name: &str, key: &str) -> anyhow::Result<()> {
        use kube::api::{Patch, PatchParams};

        let secrets = Api::<Secret>::namespaced(self.client.client(), &self.namespace);
        let patch = Patch::Merge(serde_json::json!({"data": {key: null}}));
        match request(secrets.patch_metadata(name, &PatchParams::default(), &patch)).await {
            Ok(_) => Ok(()),
            Err(error) if status_matches(&error, 404, "NotFound") => Ok(()),
            Err(error) => Err(error).context("remove project reader credentials"),
        }
    }

    /// Read credentials if the Secret and its data key exist.
    ///
    /// # Errors
    /// Returns the Kubernetes request error or deadline expiry.
    pub async fn read_credentials(&self, name: &str, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let Some(secret) = self.client.optional_secret(&self.namespace, name).await? else {
            return Ok(None);
        };
        Ok(secret
            .data
            .and_then(|mut data| data.remove(key))
            .map(|bytes| bytes.0))
    }

    pub async fn workload_annotations(
        &self,
        triple: &Triple,
        app: &AppName,
    ) -> anyhow::Result<Option<BTreeMap<String, String>>> {
        let release = wamn_registry::resource_names::app_release_name(
            &triple.org,
            &triple.project,
            &triple.env,
            app,
        );
        let workloads = workloads(self.client.client(), &self.namespace);
        let workload = request(workloads.get_opt(&format!("{release}-http"))).await?;
        Ok(workload.map(|item| item.metadata.annotations.unwrap_or_default()))
    }

    pub async fn apps(&self, triple: &Triple) -> anyhow::Result<Vec<AppName>> {
        let mut apps = Vec::new();
        let coordinate = triple.to_string();
        let workloads = workloads(self.client.client(), &self.namespace);
        for item in request(workloads.list(&ListParams::default())).await?.items {
            let annotations = item.metadata.annotations.as_ref();
            let annotation = |key| {
                annotations
                    .and_then(|values| values.get(key))
                    .map(String::as_str)
            };
            if annotation("wamn.env") == Some(coordinate.as_str()) {
                apps.push(
                    annotation("wamn.app")
                        .context("workload has no application annotation")?
                        .parse()?,
                );
            }
        }
        Ok(apps)
    }

    pub async fn current_job(&self) -> anyhow::Result<Value> {
        crate::job::current(&KubernetesApi::in_cluster()?).await
    }

    /// Read the requested or previous Helm revision and its saved app manifest.
    pub async fn rollback_manifest(
        &self,
        release: &str,
        revision: Option<NonZeroU32>,
    ) -> anyhow::Result<(u32, Vec<u8>)> {
        helm::app_revision_manifest(self, release, revision).await
    }

    /// Restore an application release and wait for its workloads to be ready.
    pub async fn rollback(
        &self,
        release: &str,
        revision: u32,
        manifest: &[u8],
        deadline: Instant,
        readiness: Duration,
    ) -> anyhow::Result<()> {
        let namespace = helm::org_release_namespace(&self.namespace);
        timeout_at(
            deadline,
            helm::rollback(
                self,
                &namespace,
                release,
                Some(revision),
                Some(manifest),
                helm::Wait::WatcherUntil {
                    deadline,
                    readiness,
                },
            ),
        )
        .await
        .with_context(|| {
            format!("Job deadline reached rolling back Helm release {namespace}/{release}")
        })?
    }

    pub async fn uninstall(&self, release: &str) -> anyhow::Result<()> {
        let namespace = helm::org_release_namespace(&self.namespace);
        helm::uninstall(self, &namespace, release, helm::Wait::Watcher).await
    }

    /// Refuse foreign resources and return the UID of the checked reader Deployment, if present.
    pub async fn require_ownership(
        &self,
        triple: &Triple,
        database: &str,
    ) -> anyhow::Result<Option<String>> {
        let reader = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
        let deployments = Api::<Deployment>::namespaced(self.client.client(), &self.namespace);
        let reader_uid = if let Some(object) = request(deployments.get_opt(&reader)).await? {
            let coordinate = triple.to_string();
            anyhow::ensure!(
                object
                    .metadata
                    .annotations
                    .as_ref()
                    .and_then(|values| values.get("wamn.env"))
                    .map(String::as_str)
                    == Some(coordinate.as_str()),
                "refused: Deployment {reader} does not belong to {triple}"
            );
            Some(
                object
                    .metadata
                    .uid
                    .context("CDC reader Deployment has no UID")?,
            )
        } else {
            None
        };
        let publications = resource(
            self.client.client(),
            &self.namespace,
            "postgresql.cnpg.io",
            "v1",
            "Publication",
            "publications",
        );
        if let Some(object) = request(publications.get_opt(database)).await? {
            let labels = object.metadata.labels.as_ref();
            let label = |key| {
                labels
                    .and_then(|values| values.get(key))
                    .map(String::as_str)
            };
            anyhow::ensure!(
                label("wamn.org") == Some(triple.org.as_str())
                    && label("wamn.project") == Some(triple.project.as_str())
                    && label("wamn.env") == Some(triple.env.as_str())
                    && object.data["spec"]["dbname"] == database,
                "refused: Publication {database} does not belong to {triple}"
            );
        }
        Ok(reader_uid)
    }

    pub async fn project_release_exists(&self, release: &str) -> anyhow::Result<bool> {
        helm::project_release_exists(self, release).await
    }

    /// List the Cluster and database names kept by this project release.
    ///
    /// # Errors
    /// Returns an error if the Cluster list fails or a matching Cluster has no name.
    pub async fn kept_project_clusters(
        &self,
        triple: &Triple,
        release: &str,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let clusters = database_clusters(&self.client, &self.namespace);
        let coordinate = name::project_env_key(&triple.org, &triple.project, &triple.env);
        let list = request(clusters.list(&ListParams::default()))
            .await
            .with_context(|| format!("list Clusters in {}", self.namespace))?;
        let mut pairs = Vec::new();
        for object in list.items {
            if !kept_by_release(&object, release) {
                continue;
            }
            let database = project_database(&object)?;
            if name::project_database_key(database).as_ref() == Some(&coordinate) {
                let database = database.to_owned();
                pairs.push((
                    object.metadata.name.context("kept Cluster has no name")?,
                    database,
                ));
            }
        }
        Ok(pairs)
    }

    pub async fn database_exists(&self, database: &str) -> anyhow::Result<bool> {
        let databases = resource(
            self.client.client(),
            &self.namespace,
            "postgresql.cnpg.io",
            "v1",
            "Database",
            "databases",
        );
        Ok(request(databases.get_opt(database)).await?.is_some())
    }

    /// Read the status if the backup store survived.
    pub async fn recovery_status(&self, cluster: &str) -> anyhow::Result<Option<Value>> {
        match backup_store(&self.client, &self.namespace, cluster).await {
            Ok(mut store) => Ok(store
                .get_mut("status")
                .filter(|s| !s.is_null())
                .map(Value::take)),
            Err(error) if status_matches(&error, 404, "NotFound") => Ok(None),
            Err(error) => Err(error).context("read the backup store"),
        }
    }

    /// Check Helm ownership before a restore can remove a Cluster.
    pub async fn restore_cluster(
        &self,
        cluster: &str,
        release: &str,
    ) -> anyhow::Result<Option<RestoreCluster>> {
        let clusters = database_clusters(&self.client, &self.namespace);
        let Some(object) = request(clusters.get_opt(cluster)).await? else {
            return Ok(None);
        };
        ensure!(
            kept_by_release(&object, release),
            "Cluster {cluster} does not belong to {release}"
        );
        project_database(&object)?;
        Ok(Some(RestoreCluster {
            uid: object.metadata.uid.context("Cluster has no UID")?,
            deleting: object.metadata.deletion_timestamp.is_some(),
            data: object.data,
        }))
    }

    /// Report failed database Jobs while the Cluster waits for recovery.
    pub async fn wait_for_recovery(&self, cluster: &str, deadline: Instant) -> anyhow::Result<()> {
        use k8s_openapi::api::batch::v1::Job;

        let jobs = Api::<Job>::namespaced(self.client.client(), &self.namespace);
        let params = ListParams::default().labels(&format!("cnpg.io/cluster={cluster}"));
        let failed = async {
            loop {
                for job in request(jobs.list(&params)).await?.items {
                    if job
                        .status
                        .and_then(|s| s.conditions)
                        .is_some_and(|conditions| {
                            conditions
                                .iter()
                                .any(|c| c.type_ == "Failed" && c.status == "True")
                        })
                    {
                        anyhow::bail!(
                            "Database recovery Job {} failed for Cluster {cluster}. Check the archive and target time.",
                            job.metadata.name.as_deref().unwrap_or("unknown")
                        );
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        };
        tokio::select! {
            result = self.wait_database_cluster(cluster, deadline.saturating_duration_since(Instant::now())) => result,
            result = failed => result,
        }
    }

    /// The replacement uses the same pod and volume names. The Job bounds this wait.
    pub async fn remove_restore_cluster(
        &self,
        cluster: &str,
        uid: Option<String>,
    ) -> anyhow::Result<()> {
        let clusters = database_clusters(&self.client, &self.namespace);
        if let Some(uid) = uid {
            let options = DeleteParams {
                preconditions: Some(Preconditions {
                    uid: Some(uid),
                    resource_version: None,
                }),
                ..DeleteParams::foreground()
            };
            match request(clusters.delete(cluster, &options)).await {
                Ok(_) => {}
                Err(error) if status_matches(&error, 404, "NotFound") => {}
                Err(error) => return Err(error).context("delete the previous database Cluster"),
            }
        }
        let pods = Api::<Pod>::namespaced(self.client.client(), &self.namespace);
        let volumes =
            Api::<PersistentVolumeClaim>::namespaced(self.client.client(), &self.namespace);
        let params = ListParams::default().labels(&format!("cnpg.io/cluster={cluster}"));
        while request(clusters.get_opt(cluster)).await?.is_some()
            || !request(pods.list(&params)).await?.items.is_empty()
            || !request(volumes.list(&params)).await?.items.is_empty()
        {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok(())
    }

    pub async fn database_cluster_exists(&self, name: &str) -> anyhow::Result<bool> {
        let clusters = database_clusters(&self.client, &self.namespace);
        Ok(request(clusters.get_opt(name)).await?.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_ready_instances_are_kept() -> anyhow::Result<()> {
        assert!(!instance_ready(&Pod::default()));
        for status in ["False", "Unknown", "True"] {
            let pod = serde_json::from_value(json!({
                "metadata": {},
                "status":{"conditions":[{"type":"ContainersReady","status":"True"},{"type":"Ready","status":status}]}
            }))?;
            assert_eq!(instance_ready(&pod), status == "True");
        }
        Ok(())
    }

    #[test]
    fn certificate_readiness_checks_the_generation_when_reported() -> anyhow::Result<()> {
        let mut cert: DynamicObject = serde_json::from_value(json!({
            "metadata":{"name":"client","generation":2},
            "status":{"conditions":[{"type":"Ready","status":"True"}]}
        }))?;
        assert!(certificate_ready(&cert));
        cert.data["status"]["conditions"][0]["observedGeneration"] = json!(1);
        assert!(!certificate_ready(&cert));
        cert.data["status"]["conditions"][0]["observedGeneration"] = json!(2);
        assert!(certificate_ready(&cert));
        cert.data["status"]["conditions"][0]["status"] = json!("False");
        assert!(!certificate_ready(&cert));
        Ok(())
    }

    #[test]
    fn early_start_needs_a_healthy_primary_and_standby_for_this_generation() -> anyhow::Result<()> {
        let mut cluster: DynamicObject = serde_json::from_value(json!({
            "metadata":{"name":"db","generation":2},
            "status":{
                "conditions":[{"type":"Ready","status":"False","observedGeneration":2}],
                "readyInstances":2,
                "instancesStatus":{"healthy":["db-2","db-3"]}
            }
        }))?;
        assert!(!primary_and_standby_ready(&cluster));
        cluster.data["status"]["currentPrimary"] = json!("db-1");
        assert!(!primary_and_standby_ready(&cluster));
        cluster.data["status"]["currentPrimary"] = json!("db-2");
        assert!(primary_and_standby_ready(&cluster));
        cluster.metadata.generation = Some(3);
        assert!(!primary_and_standby_ready(&cluster));
        cluster.metadata.generation = Some(2);
        cluster.data["status"]["instancesStatus"]["healthy"] = json!(["db-2"]);
        assert!(!primary_and_standby_ready(&cluster));
        Ok(())
    }

    #[test]
    fn cluster_needs_ready_for_its_current_generation() -> anyhow::Result<()> {
        let mut cluster: DynamicObject = serde_json::from_value(json!({
            "metadata":{"name":"db","generation":2},
            "status":{"conditions":[{"type":"Ready","status":"True"},{"type":"Other","status":"True","observedGeneration":2}]}
        }))?;
        assert!(!cluster_ready(&cluster));
        cluster.data["status"]["conditions"][0]["observedGeneration"] = json!(1);
        assert!(!cluster_ready(&cluster));
        cluster.data["status"]["conditions"][0]["observedGeneration"] = json!(2);
        assert!(cluster_ready(&cluster));
        cluster.data["status"]["conditions"][0]["status"] = json!("False");
        assert!(!cluster_ready(&cluster));
        Ok(())
    }

    const DAEMON_SET_UID: &str = "0b6f3c1e-daemon-set";

    #[test]
    fn shutdown_waits_for_pods_until_their_phase_is_terminal() {
        assert!(pod_finished(Some("Succeeded")));
        assert!(pod_finished(Some("Failed")));
        assert!(!pod_finished(Some("Running")));
        assert!(!pod_finished(None));
    }

    /// Runtime operator 2.14.0 omits observedGeneration from the WorkloadDaemonSet Ready condition.
    fn daemon_set(digest: &str, revision: &str, hosts: i64) -> anyhow::Result<DynamicObject> {
        Ok(serde_json::from_value(json!({
            "metadata": {"name": "app-http", "generation": 3, "uid": DAEMON_SET_UID},
            "spec": {"replicasPerHost": 1, "template": {"annotations": {
                PACKAGE_DIGEST_ANNOTATION: digest, RELEASE_REVISION_ANNOTATION: revision
            }}},
            "status": {
                "conditions": [{"type": "Ready", "status": "True"}],
                "desiredHosts": hosts, "readyHosts": hosts, "updatedHosts": hosts
            }
        }))?)
    }

    /// An instance that the WorkloadDaemonSet controls, as the operator starts it.
    fn instance(name: &str, digest: &str, revision: &str) -> anyhow::Result<DynamicObject> {
        Ok(serde_json::from_value(json!({
            "metadata": {
                "name": name,
                "annotations": {
                    PACKAGE_DIGEST_ANNOTATION: digest, RELEASE_REVISION_ANNOTATION: revision
                },
                "ownerReferences": [{
                    "apiVersion": "runtime.wasmcloud.dev/v1alpha1",
                    "kind": "WorkloadDaemonSet",
                    "name": "app-http",
                    "uid": DAEMON_SET_UID,
                    "controller": true
                }]
            },
            "status": {"conditions": [{"type": "Ready", "status": "True"}]}
        }))?)
    }

    fn release(digest: &str) -> Value {
        json!({"spec": {"template": {"annotations": {
            PACKAGE_DIGEST_ANNOTATION: digest, RELEASE_REVISION_ANNOTATION: "2"
        }}}})
    }

    #[test]
    fn app_readiness_requires_every_host_on_the_selected_template() -> anyhow::Result<()> {
        let digest = wamn_digest::bytes_sha256(b"application package").to_string();
        let workload = release(&digest);
        let instances = [instance("a", &digest, "2")?, instance("b", &digest, "2")?];
        let mut daemon_set = daemon_set(&digest, "1", 2)?;
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_some());

        daemon_set.data["spec"]["template"]["annotations"][RELEASE_REVISION_ANNOTATION] =
            json!("2");
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_none());

        daemon_set.data["status"]["conditions"][0]["status"] = json!("False");
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_some());

        daemon_set.data["status"]["conditions"][0]["status"] = json!("True");
        daemon_set.data["status"]["updatedHosts"] = json!(1);
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_some());

        daemon_set.data["status"]["updatedHosts"] = json!(2);
        daemon_set.data["status"]["readyHosts"] = json!(1);
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_some());

        for field in ["desiredHosts", "readyHosts", "updatedHosts"] {
            daemon_set.data["status"][field] = json!(0);
        }
        assert!(app_workload_pending(&workload, &daemon_set, &[])?.is_some());
        Ok(())
    }

    #[test]
    fn app_readiness_waits_for_instances_of_the_selected_package() -> anyhow::Result<()> {
        let old = wamn_digest::bytes_sha256(b"old application package").to_string();
        let new = wamn_digest::bytes_sha256(b"new application package").to_string();
        let workload = release(&new);
        let daemon_set = daemon_set(&new, "2", 1)?;

        let mut instances = vec![instance("old", &old, "1")?, instance("new", &new, "2")?];
        // Status can still describe the previous template.
        assert!(app_workload_pending(&workload, &daemon_set, &instances[..1])?.is_some());

        // The operator retains the old instance on an unschedulable host.
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_none());
        instances[0].data["status"]["conditions"][0]["status"] = json!("False");
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_none());
        instances[0].data["status"]["conditions"][0]["status"] = json!("True");

        instances[0].metadata.deletion_timestamp =
            serde_json::from_value(json!("2026-12-10T23:00:00Z"))?;
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_none());

        instances[1].data["status"]["conditions"][0]["status"] = json!("False");
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_some());

        instances[1].data["status"]["conditions"][0]["status"] = json!("True");
        instances[1].metadata.owner_references = None;
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_some());

        // A redeploy of the same package does not pass on the previous revision's instance.
        let redeploy = [instance("previous", &new, "1")?];
        assert!(app_workload_pending(&workload, &daemon_set, &redeploy)?.is_some());
        Ok(())
    }
}
