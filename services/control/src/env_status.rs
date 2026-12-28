//! `env.status` of the control serving root
//! (docs/architecture/execution.md#host-run-routes).
//!
//! Shared host rollout and project-owned workload conditions come from Kubernetes.
//! Workload annotations give the package digest and content revision.
//! Application history remains in Helm, independently of runtime placement.
use k8s_openapi::api::apps::v1::Deployment;
use kube::{
    Api,
    api::{DynamicObject, ListParams},
};
use wamn_env::status::{self, HostDeployment, HostRollout, Workload};
use wamn_kubernetes_client::client::{KubernetesApi, workloads};
use wamn_routes::host_wire::EnvStatusResult;

/// Read runtime status through the control pod's Kubernetes ServiceAccount.
pub(crate) async fn read(
    api: &KubernetesApi,
    namespace: &str,
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
) -> anyhow::Result<EnvStatusResult> {
    let params = ListParams::default();
    let deployments = Api::<Deployment>::namespaced(api.client(), namespace);
    let deployments = tokio::time::timeout(
        wamn_kubernetes_client::client::REQUEST_TIMEOUT,
        deployments.list(&params),
    )
    .await??;
    let workload_list = read_workloads(api, namespace).await?;
    let deployments = deployments.items.iter().map(|deployment| {
        let env = deployment
            .spec
            .as_ref()
            .and_then(|spec| spec.template.metadata.as_ref())
            .and_then(|meta| meta.annotations.as_ref())
            .and_then(|values| values.get("wamn.env"))
            .map(String::as_str);
        let rollout = deployment
            .status
            .as_ref()
            .map_or_else(HostRollout::default, |status| HostRollout {
                replicas: status.replicas,
                updated_replicas: status.updated_replicas,
                ready_replicas: status.ready_replicas,
                available_replicas: status.available_replicas,
            });
        HostDeployment {
            name: deployment.metadata.name.as_deref(),
            env,
            rollout,
        }
    });
    status::runtime_status(
        org,
        project,
        env,
        deployments,
        workload_list.iter().map(workload_data),
    )
}

pub(crate) async fn read_workloads(
    api: &KubernetesApi,
    namespace: &str,
) -> anyhow::Result<Vec<DynamicObject>> {
    let params = ListParams::default();
    let workload_api = workloads(api.client(), namespace);
    let workload_list = tokio::time::timeout(
        wamn_kubernetes_client::client::REQUEST_TIMEOUT,
        workload_api.list(&params),
    )
    .await??;
    Ok(workload_list.items)
}

pub(crate) fn workload_data(item: &DynamicObject) -> Workload<'_> {
    Workload {
        name: item.metadata.name.as_deref(),
        annotations: item.metadata.annotations.as_ref(),
        data: &item.data,
    }
}
