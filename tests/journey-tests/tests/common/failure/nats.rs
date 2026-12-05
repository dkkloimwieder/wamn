use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use futures_util::{StreamExt as _, stream};
use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::jiff::Timestamp;
use kube::api::{AttachParams, ListParams, LogParams};
use kube::{Api, ResourceExt as _};
use serde_json::Value;
use tokio::time::Instant;

use super::{Cluster, PLATFORM, save_logs, scrub_status};
use crate::common::{exec, host};

pub(crate) const NATS: &str = "wamn-nats";
const CONTAINER: &str = "nats";

pub(super) async fn save(
    cluster: &Cluster,
    root: &Path,
    started: Timestamp,
    before_outage: bool,
) -> anyhow::Result<()> {
    let root = root.join("nats");
    std::fs::create_dir_all(&root)?;
    let stateful_set = Api::<StatefulSet>::namespaced(cluster.client.clone(), PLATFORM)
        .get(NATS)
        .await
        .context("read the NATS StatefulSet")?;
    let spec = stateful_set
        .spec
        .context("the NATS StatefulSet has no spec")?;
    let expected = usize::try_from(spec.replicas.unwrap_or(1))?;
    ensure!(expected > 0, "the NATS StatefulSet has no replicas");
    let labels = spec
        .selector
        .match_labels
        .filter(|labels| !labels.is_empty())
        .context("the NATS StatefulSet has no selector labels")?
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",");
    let params = ListParams::default().labels(&labels);
    let pods = Api::namespaced(cluster.client.clone(), PLATFORM);
    let deadline = Instant::now() + Duration::from_secs(10);
    let members = loop {
        let members = pods.list(&params).await?.items;
        if (members.len() == expected && members.iter().all(host::ready))
            || Instant::now() >= deadline
        {
            break members;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let mut errors = Vec::new();
    if members.len() != expected {
        errors.push(format!(
            "found {} of {expected} NATS members",
            members.len()
        ));
    }
    let mut results = stream::iter(&members)
        .map(|pod| save_member(cluster, &pods, pod, &root, started, before_outage))
        .buffer_unordered(4);
    while let Some(member_errors) = results.next().await {
        errors.extend(member_errors);
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

async fn save_member(
    cluster: &Cluster,
    pods: &Api<Pod>,
    pod: &Pod,
    root: &Path,
    started: Timestamp,
    before_outage: bool,
) -> Vec<String> {
    let name = pod.name_any();
    let mut errors = Vec::new();
    let reports: &[(&str, &str)] = if before_outage {
        &[]
    } else {
        &[
            ("jsz", "jsz?accounts=true&consumers=true&limit=2147483647"),
            ("accountz", "accountz"),
            ("routez", "routez"),
        ]
    };
    for &(report, endpoint) in reports {
        let result = async {
            let url = format!("http://127.0.0.1:8222/{endpoint}");
            let params = AttachParams::default().container(CONTAINER);
            let body = exec(pods, &name, &params, ["wget", "-qO-", &url]).await?;
            let mut response: Value = serde_json::from_str(&body).context("decode NATS JSON")?;
            ensure!(
                response["server_id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
                    && response.get("error").is_none(),
                "expected a NATS monitoring response with a server ID"
            );
            match report {
                "jsz" => {
                    let total = response["total"]
                        .as_u64()
                        .context("JSZ account total is missing")?;
                    let details = response["account_details"].as_array();
                    ensure!(
                        response["streams"].is_u64()
                            && response["consumers"].is_u64()
                            && response["disabled"] != true
                            && (response.get("account_details").is_none() || details.is_some()),
                        "invalid JSZ response"
                    );
                    let captured = details.map_or(0, Vec::len);
                    ensure!(
                        captured as u64 == total,
                        "JSZ returned {captured} of {total} accounts"
                    );
                }
                "accountz" => ensure!(
                    response["accounts"]
                        .as_array()
                        .is_some_and(|accounts| accounts.iter().all(Value::is_string)),
                    "invalid ACCOUNTZ response"
                ),
                _ => ensure!(
                    response["num_routes"].is_u64() && response["routes"].is_array(),
                    "invalid ROUTEZ response"
                ),
            }
            scrub_status(&mut response, &cluster.observer_password);
            std::fs::write(
                root.join(format!("{name}.{report}.json")),
                serde_json::to_vec_pretty(&response)?,
            )?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = result {
            errors.push(format!("NATS {name} {report}: {error:#}"));
        }
    }
    let restarted = pod
        .status
        .iter()
        .flat_map(|status| status.container_statuses.iter().flatten())
        .any(|container| container.name == CONTAINER && container.restart_count > 0);
    for previous in [false, true] {
        if previous && !restarted {
            break;
        }
        let phase = if before_outage { ".before-outage" } else { "" };
        let instance = if previous { ".previous" } else { "" };
        let path = root.join(format!("{name}{phase}{instance}.log"));
        if let Err(error) = save_log(cluster, pods, &name, started, previous, &path).await {
            errors.push(format!("save {}: {error:#}", path.display()));
        }
    }
    errors
}

async fn save_log(
    cluster: &Cluster,
    pods: &Api<Pod>,
    pod: &str,
    started: Timestamp,
    previous: bool,
    path: &Path,
) -> anyhow::Result<()> {
    let params = LogParams {
        container: Some(CONTAINER.to_owned()),
        previous,
        timestamps: true,
        since_time: Some(started),
        ..LogParams::default()
    };
    save_logs(pods, pod, &params, path, &cluster.observer_password).await
}
