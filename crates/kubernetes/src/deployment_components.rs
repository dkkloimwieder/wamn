//! Cluster observations and resource mutations for deployment.

use anyhow::{Context as _, ensure};
use k8s_openapi::api::{
    apps::v1::{Deployment, ReplicaSet},
    core::v1::{ConfigMap, Pod, Secret},
};
use kube::{
    Api,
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

/// Installation settings for project databases in an environment.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PostgresSettings {
    /// The image for the project database Cluster.
    pub image: String,
    /// The destination for projects that enable backups.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<PostgresBackupSettings>,
}

/// The object storage destination and Secret reference for project backups.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PostgresBackupSettings {
    /// The object storage service URL.
    pub endpoint: String,
    /// The object storage bucket name.
    pub bucket: String,
    /// The name of the credentials Secret in the environment namespace.
    pub secret: String,
}

async fn request<T>(
    request: impl Future<Output = Result<T, kube::Error>>,
) -> Result<T, kube::Error> {
    timeout(REQUEST_TIMEOUT, request)
        .await
        .map_err(|error| kube::Error::Service(error.into()))?
}

fn kept_by_release(object: &kube::api::DynamicObject, release: &str) -> bool {
    object
        .metadata
        .annotations
        .as_ref()
        .is_some_and(|annotations| {
            let value = |key| annotations.get(key).map(String::as_str);
            value("meta.helm.sh/release-name") == Some(release)
                && value("helm.sh/resource-policy") == Some("keep")
        })
}

/// Wait until every application workload of the release runs this release on every host.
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
        'retry: loop {
            for workload in &expected {
                if let Some(reason) = read_app_workload(&daemon_sets, &instances, workload).await? {
                    pending = reason;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue 'retry;
                }
            }
            return Ok(());
        }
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

async fn read_app_workload(
    daemon_sets: &Api<DynamicObject>,
    instances: &Api<DynamicObject>,
    workload: &Value,
) -> anyhow::Result<Option<String>> {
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
    let instances = instances
        .list(&ListParams::default())
        .await
        .with_context(|| format!("list the instances of workload {name}"))?;
    app_workload_pending(workload, &daemon_set, &instances.items)
        .with_context(|| format!("check workload {name}"))
        .map(|pending| pending.map(|reason| format!("workload {name}: {reason}")))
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

/// The instances of a WorkloadDaemonSet carry its template annotations. The
/// runtime operator stamps no generation on a WorkloadDaemonSet, so its status
/// can still describe the previous template. The workload is current when its
/// template carries this release's package digest and revision, its status
/// shows every desired host ready and updated, and every instance it controls
/// that is not being deleted is Ready and carries this release's package
/// digest and revision, one set of `replicasPerHost` instances for each
/// desired host. The chart writes the revision into the template spec too, so
/// each release starts new instances.
fn app_workload_pending(
    workload: &Value,
    daemon_set: &DynamicObject,
    instances: &[DynamicObject],
) -> anyhow::Result<Option<String>> {
    let annotation = |key: &str| {
        workload["spec"]["template"]["annotations"][key]
            .as_str()
            .with_context(|| format!("Helm workload template has no {key} annotation"))
    };
    let keys = [PACKAGE_DIGEST_ANNOTATION, RELEASE_REVISION_ANNOTATION];
    for key in keys {
        let expected = annotation(key)?;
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
    for instance in instances.iter().filter(|instance| {
        instance.metadata.deletion_timestamp.is_none()
            && instance
                .metadata
                .owner_references
                .iter()
                .flatten()
                .any(|owner| owner.controller == Some(true) && owner.uid == uid)
    }) {
        let name = instance.metadata.name.as_deref().unwrap_or_default();
        for key in keys {
            let found = instance
                .metadata
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.get(key));
            if found.map(String::as_str) != Some(annotation(key)?) {
                return Ok(Some(format!(
                    "instance {name} has another {key} annotation"
                )));
            }
        }
        if !ready(instance) {
            return Ok(Some(format!("instance {name} is not Ready")));
        }
        current += 1;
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

fn cluster_ready(object: &DynamicObject) -> bool {
    object.metadata.generation.is_some_and(|generation| {
        object.data["status"]["conditions"]
            .as_array()
            .is_some_and(|conditions| {
                conditions.iter().any(|condition| {
                    condition["type"] == "Ready"
                        && condition["status"] == "True"
                        && condition["observedGeneration"].as_i64() == Some(generation)
                })
            })
    })
}

impl Target {
    fn database_clusters(&self) -> Api<DynamicObject> {
        resource(
            self.client.client(),
            &self.namespace,
            "postgresql.cnpg.io",
            "v1",
            "Cluster",
            "clusters",
        )
    }

    pub async fn database_cluster_generation(&self, name: &str) -> anyhow::Result<Option<i64>> {
        Ok(request(self.database_clusters().get_opt(name))
            .await?
            .and_then(|cluster| cluster.metadata.generation))
    }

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

    pub async fn wait_database_cluster(
        &self,
        cluster: &str,
        timeout: Duration,
    ) -> anyhow::Result<()> {
        let clusters = self.database_clusters();
        wait_named(&clusters, cluster, timeout, |object| {
            Ok(object.filter(cluster_ready).map(drop))
        })
        .await
    }

    pub async fn has_reader_deployment(&self, triple: &Triple) -> Result<bool, kube::Error> {
        let name = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
        let deployments = Api::<Deployment>::namespaced(self.client.client(), &self.namespace);
        Ok(request(deployments.get_opt(&name)).await?.is_some())
    }

    pub async fn wait_database_certificates(
        &self,
        owner: &str,
        capture: &str,
    ) -> anyhow::Result<()> {
        let certificates = resource(
            self.client.client(),
            &self.namespace,
            "cert-manager.io",
            "v1",
            "Certificate",
            "certificates",
        );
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
        match request(secrets.patch(name, &PatchParams::default(), &patch)).await {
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
        let secrets = Api::<Secret>::namespaced(self.client.client(), &self.namespace);
        let Some(secret) = request(secrets.get_opt(name)).await? else {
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
        let clusters = resource(
            self.client.client(),
            &self.namespace,
            "postgresql.cnpg.io",
            "v1",
            "Cluster",
            "clusters",
        );
        let coordinate = name::project_env_key(&triple.org, &triple.project, &triple.env);
        let list = request(clusters.list(&ListParams::default()))
            .await
            .with_context(|| format!("list Clusters in {}", self.namespace))?;
        let mut pairs = Vec::new();
        for object in list.items {
            if !kept_by_release(&object, release) {
                continue;
            }
            let Some(database) = object.data["spec"]["bootstrap"]["initdb"]["database"].as_str()
            else {
                continue;
            };
            if name::project_database_key(database).as_ref() == Some(&coordinate) {
                pairs.push((
                    object.metadata.name.context("kept Cluster has no name")?,
                    database.to_owned(),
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

    pub async fn database_cluster_exists(&self, name: &str) -> anyhow::Result<bool> {
        let clusters = self.database_clusters();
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
        // The status still describes the old template when the instances are read.
        let daemon_set = daemon_set(&new, "2", 1)?;

        let mut instances = vec![instance("old", &old, "1")?, instance("new", &new, "2")?];
        assert!(app_workload_pending(&workload, &daemon_set, &instances)?.is_some());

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
