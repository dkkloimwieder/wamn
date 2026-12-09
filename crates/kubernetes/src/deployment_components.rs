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
    KubernetesApi, REQUEST_TIMEOUT, ready, resource, status_matches, wait_named, workloads,
};
use wamn_registry::{AppName, Triple, name};

use crate::web_release::{PACKAGE_DIGEST_ANNOTATION, RELEASE_REVISION_ANNOTATION};
use crate::{Target, helm};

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

pub(crate) async fn check_app_replica_sets(
    target: &Target,
    release: &str,
    manifest: &[u8],
    deadline: Instant,
) -> anyhow::Result<()> {
    let expected = app_workloads(target, manifest)?;
    let deployments = workloads(target.client.client(), &target.namespace);
    let replica_sets = resource(
        target.client.client(),
        &target.namespace,
        "runtime.wasmcloud.dev",
        "v1alpha1",
        "WorkloadReplicaSet",
        "workloadreplicasets",
    );
    let mut pending = String::new();
    timeout_at(deadline, async {
        'retry: loop {
            for workload in &expected {
                if let Some(reason) =
                    read_app_replica_set(&deployments, &replica_sets, workload).await?
                {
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

async fn read_app_replica_set(
    deployments: &Api<DynamicObject>,
    replica_sets: &Api<DynamicObject>,
    workload: &Value,
) -> anyhow::Result<Option<String>> {
    let name = workload["metadata"]["name"]
        .as_str()
        .context("Helm workload has no name")?;
    let Some(deployment) = deployments
        .get_opt(name)
        .await
        .with_context(|| format!("read Helm workload {name}"))?
    else {
        return Ok(Some(format!("workload {name} is absent")));
    };
    let Some(current) = deployment.data["status"]["currentReplicaSet"]["name"]
        .as_str()
        .filter(|name| !name.is_empty())
    else {
        return Ok(Some(format!("workload {name} has no current replica set")));
    };
    let Some(replica_set) = replica_sets
        .get_opt(current)
        .await
        .with_context(|| format!("read current replica set {current} for workload {name}"))?
    else {
        return Ok(Some(format!(
            "current replica set {current} for workload {name} is absent"
        )));
    };
    app_replica_set_pending(workload, &deployment, &replica_set)
        .with_context(|| format!("check current replica set {current} for workload {name}"))
        .map(|pending| {
            pending.map(|reason| {
                format!("current replica set {current} for workload {name}: {reason}")
            })
        })
}

fn app_replica_set_pending(
    workload: &Value,
    deployment: &DynamicObject,
    replica_set: &DynamicObject,
) -> anyhow::Result<Option<String>> {
    for key in [PACKAGE_DIGEST_ANNOTATION, RELEASE_REVISION_ANNOTATION] {
        let expected = workload["metadata"]["annotations"][key]
            .as_str()
            .with_context(|| format!("Helm workload has no {key} annotation"))?;
        let actual = replica_set
            .metadata
            .annotations
            .as_ref()
            .and_then(|values| values.get(key))
            .map(String::as_str);
        if actual != Some(expected) {
            return Ok(Some(format!("unexpected {key} annotation")));
        }
    }
    if !ready(deployment) {
        return Ok(Some("workload is not Ready".into()));
    }
    let generation = replica_set
        .metadata
        .generation
        .filter(|generation| *generation > 0);
    let ready = generation.is_some_and(|generation| {
        replica_set.data["status"]["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|condition| {
                condition["type"] == "Ready"
                    && condition["status"] == "True"
                    && condition["observedGeneration"].as_i64() == Some(generation)
            })
    });
    Ok((!ready).then(|| "replica set is not Ready for its generation".into()))
}

fn app_workloads(target: &Target, mut manifest: &[u8]) -> anyhow::Result<Vec<Value>> {
    let mut expected = Vec::new();
    for document in helm::manifest_documents(&mut manifest) {
        let document = document?;
        if document["kind"] == "WorkloadDeployment" {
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

impl Target {
    pub async fn wait_database_cluster(&self, cluster: &str) -> anyhow::Result<()> {
        let clusters = resource(
            self.client.client(),
            &self.namespace,
            "postgresql.cnpg.io",
            "v1",
            "Cluster",
            "clusters",
        );
        wait_named(&clusters, cluster, Duration::from_secs(120), |object| {
            Ok(object.filter(ready).map(drop))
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
        let selector = format!(
            "app.kubernetes.io/name=wamn-cdc-reader,app.kubernetes.io/instance={project_env_key}"
        );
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
                if no_replica_sets && pods.list(&params).await?.items.is_empty() {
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

    pub async fn publication_exists(&self, database: &str) -> anyhow::Result<bool> {
        let publications = resource(
            self.client.client(),
            &self.namespace,
            "postgresql.cnpg.io",
            "v1",
            "Publication",
            "publications",
        );
        Ok(request(publications.get_opt(database)).await?.is_some())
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
                Some((revision, manifest)),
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
        let clusters = resource(
            self.client.client(),
            &self.namespace,
            "postgresql.cnpg.io",
            "v1",
            "Cluster",
            "clusters",
        );
        Ok(request(clusters.get_opt(name)).await?.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn app_readiness_requires_the_selected_replica_set() -> anyhow::Result<()> {
        let digest = wamn_digest::bytes_sha256(b"application package");
        let workload = json!({"metadata": {"annotations": {
            PACKAGE_DIGEST_ANNOTATION: digest, RELEASE_REVISION_ANNOTATION: "2"
        }}});
        let mut deployment: DynamicObject = serde_json::from_value(json!({"status": {
            "currentReplicaSet": {"name": "old"},
            "conditions": [{"type": "Ready", "status": "True"}]
        }}))?;
        let mut replica_set: DynamicObject = serde_json::from_value(json!({
            "metadata": {"name": "old", "generation": 3, "annotations": {
                PACKAGE_DIGEST_ANNOTATION: digest, RELEASE_REVISION_ANNOTATION: "1"
            }},
            "status": {"conditions": [{"type": "Ready", "status": "True", "observedGeneration": 3}]}
        }))?;
        assert!(app_replica_set_pending(&workload, &deployment, &replica_set)?.is_some());

        deployment.data["status"]["currentReplicaSet"]["name"] = json!("new");
        replica_set.metadata.name = Some("new".into());
        replica_set.metadata.annotations = Some(BTreeMap::from([
            (PACKAGE_DIGEST_ANNOTATION.into(), digest.to_string()),
            (RELEASE_REVISION_ANNOTATION.into(), "2".into()),
        ]));
        replica_set.metadata.generation = Some(4);
        assert!(app_replica_set_pending(&workload, &deployment, &replica_set)?.is_some());

        replica_set.data["status"]["conditions"][0]["observedGeneration"] = json!(4);
        assert!(app_replica_set_pending(&workload, &deployment, &replica_set)?.is_none());

        replica_set.data["status"]["conditions"][0]["status"] = json!("False");
        assert!(app_replica_set_pending(&workload, &deployment, &replica_set)?.is_some());

        replica_set.data["status"]["conditions"][0]["status"] = json!("True");
        deployment.data["status"]["conditions"][0]["status"] = json!("False");
        assert!(app_replica_set_pending(&workload, &deployment, &replica_set)?.is_some());
        Ok(())
    }
}
