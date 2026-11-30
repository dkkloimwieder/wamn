//! Shared cluster access for journeys and the cluster setup command.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, ensure};
use k8s_openapi::api::core::v1::{Pod, Secret};
use kube::Api;
use kube::api::ListParams;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};
pub(crate) use wamn_registry::name::SYSTEM_DATABASE;

pub(crate) const OUTPUTS: &str = "target/journey";
pub(crate) const PLATFORM: &str = "platform";
pub(crate) const SYSTEM_CLUSTER: &str = "wamn-pg";

/// The cluster inputs that journey-cluster writes and the journey tests read.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outputs {
    pub kubeconfig: PathBuf,
    pub context: String,
    pub bundle: PathBuf,
    pub wamn: PathBuf,
    pub registry_auth_file: PathBuf,
    pub registry: String,
    pub web_address: SocketAddr,
    pub base_domain: String,
    pub observer_role: String,
    pub observer_password: String,
}

/// Create or reset the read-only login that journeys use to observe database state.
pub(crate) fn observer_role_sql(role: &str, password: &str, database: &str) -> String {
    // The caller supplies fixed names or chart names and a URL-safe base64 password.
    format!(
        r#"DO $$ BEGIN
             IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = '{role}') THEN
               CREATE ROLE "{role}";
             END IF;
           END $$;
           ALTER ROLE "{role}" LOGIN BYPASSRLS PASSWORD '{password}';
           ALTER ROLE "{role}" SET default_transaction_read_only = on;
           GRANT pg_read_all_data, pg_read_all_stats TO "{role}";
           GRANT CONNECT ON DATABASE "{database}" TO "{role}";"#
    )
}

/// Find the primary pod in the system database Cluster.
pub(crate) async fn system_primary_pod(pods: &Api<Pod>) -> anyhow::Result<String> {
    pods.list(&ListParams::default().labels(&format!(
        "cnpg.io/cluster={SYSTEM_CLUSTER},cnpg.io/instanceRole=primary"
    )))
    .await?
    .items
    .into_iter()
    .find_map(|pod| pod.metadata.name)
    .context("the system Cluster has no primary pod")
}

/// Read one Secret key as bytes for Pooler credentials or a certificate.
pub async fn secret_key(
    client: &kube::Client,
    namespace: &str,
    secret: &str,
    key: &str,
) -> anyhow::Result<Vec<u8>> {
    Api::<Secret>::namespaced(client.clone(), namespace)
        .get(secret)
        .await
        .with_context(|| format!("read key {key} from Secret {namespace}/{secret}"))?
        .data
        .and_then(|mut data| data.remove(key))
        .map(|bytes| bytes.0)
        .with_context(|| format!("Secret {namespace}/{secret} has no key {key}"))
}

/// A local listener that forwards each connection to one pod port. Drop closes it.
pub(crate) struct PortForward {
    pub(crate) address: SocketAddr,
    task: JoinHandle<()>,
}

impl PortForward {
    /// Forward connections to a named pod and port for metrics or a TLS handshake (C7, C11).
    pub(crate) async fn start(pods: Api<Pod>, pod: &str, port: u16) -> anyhow::Result<Self> {
        let namespace = pods
            .namespace()
            .context("a port-forward needs a namespace")?;
        ensure!(port != 0, "a port-forward needs a port");
        pods.get_metadata(pod)
            .await
            .with_context(|| format!("read pod {namespace}/{pod} for port-forward"))?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let pod: Arc<str> = pod.into();
        let task = tokio::spawn(async move {
            // Aborting this task drops the set, which aborts every open connection.
            let mut connections = JoinSet::new();
            while let Ok((mut tcp, _)) = listener.accept().await {
                while connections.try_join_next().is_some() {}
                let pods = pods.clone();
                let pod = Arc::clone(&pod);
                connections.spawn(async move {
                    let forwarded = async {
                        let mut forwarder = pods.portforward(&pod, &[port]).await?;
                        let mut upstream = forwarder
                            .take_stream(port)
                            .context("the port-forward has no stream")?;
                        tokio::io::copy_bidirectional(&mut tcp, &mut upstream).await?;
                        drop(upstream);
                        forwarder.join().await?;
                        anyhow::Ok(())
                    };
                    if let Err(error) = forwarded.await {
                        eprintln!("port-forward to {pod}:{port}: {error:#}");
                    }
                });
            }
        });
        Ok(Self { address, task })
    }
}

impl Drop for PortForward {
    fn drop(&mut self) {
        self.task.abort();
    }
}
