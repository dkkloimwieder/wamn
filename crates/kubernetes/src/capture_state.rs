//! Persist a CDC publish-order stop for one project.

use anyhow::{Context as _, ensure};
use k8s_openapi::api::core::v1::ConfigMap;
use kube::{
    Api,
    api::{Patch, PatchParams},
};
use serde_json::json;
use tokio::time::timeout;
use wamn_kubernetes_client::client::{KubernetesApi, REQUEST_TIMEOUT};

const STOPPED_CAPTURE: &str = "wamn.dev/capture-stopped";

/// The publish-order marker and resource version read together.
#[derive(Debug)]
pub struct CaptureSnapshot {
    version: String,
    stopped: Option<String>,
}

impl CaptureSnapshot {
    /// Report whether a previous session stopped publication for this slot.
    pub fn is_stopped(&self, capture: &str) -> anyhow::Result<bool> {
        ensure!(
            self.stopped.as_deref().is_none_or(|name| name == capture),
            "CDC state refers to a different capture position"
        );
        Ok(self.stopped.is_some())
    }
}

/// Access publish-order state in a project's dedicated ConfigMap.
#[derive(Debug)]
pub struct CaptureState {
    maps: Api<ConfigMap>,
    name: String,
}

impl CaptureState {
    /// Name of the ConfigMap for the given reader Deployment.
    pub fn name(capture: &str) -> String {
        // A dot keeps this name distinct from any project's reader configuration.
        format!("{capture}.state")
    }

    /// Bind to the reader state in the selected namespace.
    pub fn new(client: &KubernetesApi, capture: &str) -> Self {
        Self::for_maps(Api::namespaced(client.client(), &client.namespace), capture)
    }

    fn for_maps(maps: Api<ConfigMap>, capture: &str) -> Self {
        Self {
            maps,
            name: Self::name(capture),
        }
    }

    /// Read the marker and its resource version in one request.
    pub async fn snapshot(&self) -> anyhow::Result<CaptureSnapshot> {
        let map = timeout(REQUEST_TIMEOUT, self.maps.get(&self.name))
            .await?
            .context("read CDC state ConfigMap")?;
        Ok(CaptureSnapshot {
            version: map
                .metadata
                .resource_version
                .context("CDC state has no resource version")?,
            stopped: map
                .metadata
                .annotations
                .and_then(|mut annotations| annotations.remove(STOPPED_CAPTURE)),
        })
    }

    /// Block restart after the reader detects a publish-order failure.
    pub async fn stop(&self, snapshot: &CaptureSnapshot, capture: &str) -> anyhow::Result<()> {
        if !snapshot.is_stopped(capture)? {
            self.write(snapshot, Some(capture)).await?;
        }
        Ok(())
    }

    /// Clear the exact stop that control used to authorize recovery.
    pub async fn clear(&self, snapshot: &CaptureSnapshot) -> anyhow::Result<()> {
        if snapshot.stopped.is_some() {
            self.write(snapshot, None).await?;
        }
        Ok(())
    }

    async fn write(&self, snapshot: &CaptureSnapshot, stopped: Option<&str>) -> anyhow::Result<()> {
        let mut version = snapshot.version.as_str();
        let mut refreshed;
        loop {
            let patch = Patch::Merge(json!({"metadata": {
                "resourceVersion": version,
                "annotations": { (STOPPED_CAPTURE): stopped }
            }}));
            match timeout(
                REQUEST_TIMEOUT,
                self.maps.patch(&self.name, &PatchParams::default(), &patch),
            )
            .await?
            {
                Ok(_) => return Ok(()),
                Err(kube::Error::Api(error)) if error.code == 409 => {
                    refreshed = self.snapshot().await?;
                    // A request whose reply was lost can already have applied.
                    if refreshed.stopped.as_deref() == stopped {
                        return Ok(());
                    }
                    ensure!(refreshed.stopped == snapshot.stopped, "CDC marker changed");
                    version = refreshed.version.as_str();
                }
                Err(error) => return Err(error).context("write CDC state ConfigMap"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;
    use http_body_util::{BodyExt as _, Full};
    use hyper::{Method, Request, Response};

    use super::*;

    #[tokio::test]
    async fn missing_state_cannot_be_read_as_clear() {
        let transport = tower::service_fn(|_: Request<kube::client::Body>| async {
            Ok::<_, Infallible>(Response::builder().status(404).body(Full::new(
                Bytes::from_static(br#"{"apiVersion":"v1","kind":"Status","status":"Failure","code":404,"reason":"NotFound","message":"ConfigMap absent"}"#),
            )).unwrap())
        });
        let maps = Api::namespaced(kube::Client::new(transport, "project"), "project");
        assert!(
            CaptureState::for_maps(maps, "reader")
                .snapshot()
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_stop_survives_restart_and_conflicts_retry_only_when_the_marker_matches() {
        let map = Arc::new(Mutex::new(json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": "reader.state", "namespace": "project", "resourceVersion": "1" }
        })));
        let stored = Arc::clone(&map);
        let transport = tower::service_fn(move |request: Request<kube::client::Body>| {
            let map = Arc::clone(&map);
            async move {
                assert!(request.uri().path().ends_with("/configmaps/reader.state"));
                let patch = if request.method() == Method::PATCH {
                    let body = request.into_body().collect().await.unwrap().to_bytes();
                    Some(serde_json::from_slice::<serde_json::Value>(&body).unwrap())
                } else {
                    None
                };
                let mut map = map.lock().unwrap();
                if let Some(patch) = patch {
                    if patch["metadata"]["resourceVersion"] != map["metadata"]["resourceVersion"] {
                        return Ok::<_, Infallible>(Response::builder().status(409).body(Full::new(
                            Bytes::from_static(br#"{"apiVersion":"v1","kind":"Status","status":"Failure","code":409,"reason":"Conflict","message":"resource version changed"}"#),
                        )).unwrap());
                    }
                    map["metadata"]["annotations"] = patch["metadata"]["annotations"].clone();
                    let current: u64 = map["metadata"]["resourceVersion"]
                        .as_str()
                        .unwrap()
                        .parse()
                        .unwrap();
                    map["metadata"]["resourceVersion"] = json!((current + 1).to_string());
                    map["metadata"]["annotations"]
                        .as_object_mut()
                        .unwrap()
                        .retain(|_, value| !value.is_null());
                }
                Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(map.to_string()))))
            }
        });
        let maps = Api::namespaced(kube::Client::new(transport, "project"), "project");
        let reader = CaptureState::for_maps(maps.clone(), "reader");
        let initial = reader.snapshot().await.unwrap();
        assert!(!initial.is_stopped("capture").unwrap());

        let update_map = |version: &str| {
            let mut map = stored.lock().unwrap();
            map["metadata"]["labels"] = json!({ "generation": version });
            map["metadata"]["resourceVersion"] = json!(version);
        };
        update_map("2");
        reader.stop(&initial, "capture").await.unwrap();

        let replacement = CaptureState::for_maps(maps, "reader");
        let stopped = replacement.snapshot().await.unwrap();
        assert!(stopped.is_stopped("capture").unwrap());
        assert!(stopped.is_stopped("other").is_err());
        assert!(replacement.stop(&initial, "other").await.is_err());

        update_map("4");
        replacement.clear(&stopped).await.unwrap();
        assert!(
            !replacement
                .snapshot()
                .await
                .unwrap()
                .is_stopped("capture")
                .unwrap()
        );
        assert_eq!(
            stored.lock().unwrap()["metadata"]["labels"]["generation"],
            "4"
        );
    }
}
