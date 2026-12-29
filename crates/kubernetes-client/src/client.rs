//! Kubernetes client configuration and shared resource access.

use crate::{Error, failure};
use anyhow::Context as _;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited, combinators::UnsyncBoxBody};
use hyper::{Request, Response};
use k8s_openapi::api::{
    authentication::v1::{TokenReview, TokenReviewSpec},
    core::v1::{ConfigMap, Secret},
};
use kube::{
    Api, Client, Config, Resource,
    api::{ApiResource, DynamicObject, GetParams, GroupVersionKind, Patch, PatchParams, PostParams},
    client::{Body, ClientBuilder, DynBody},
};
use serde::{
    Deserialize,
    de::{DeserializeOwned, IgnoredAny},
};
use std::{
    collections::BTreeMap,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tower::{BoxError, Service, layer::layer_fn};

pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const BODY_LIMIT: usize = 16 * 1024 * 1024;

/// A Kubernetes client with the namespace selected by its configuration.
#[derive(Clone)]
pub struct KubernetesApi {
    client: Client,
    pub namespace: String,
}

impl std::fmt::Debug for KubernetesApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KubernetesApi")
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

/// The ServiceAccount authenticated by Kubernetes.
#[derive(Debug)]
pub struct ServiceAccountIdentity {
    pub namespace: String,
    pub name: String,
    pub pod_name: Option<String>,
    pub pod_uid: Option<String>,
}

impl KubernetesApi {
    pub fn from_config(config: Config) -> Result<Self, Error> {
        Self::from_config_with_body_limit(config, BODY_LIMIT)
    }

    /// Configure the client with a response body limit in bytes.
    pub fn from_config_with_body_limit(
        mut config: Config,
        body_limit: usize,
    ) -> Result<Self, Error> {
        config.default_retry = false;
        let namespace = config.default_namespace.trim().to_owned();
        let client = ClientBuilder::try_from(config)
            .map_err(|error| failure("build client", "k8s", error))?
            .with_layer(&layer_fn(|service| Responses {
                service,
                body_limit,
            }))
            .build();
        Ok(Self { client, namespace })
    }

    pub fn in_cluster() -> Result<Self, Error> {
        Self::in_cluster_with_body_limit(BODY_LIMIT)
    }

    /// Use the in-cluster configuration with a response body limit in bytes.
    pub fn in_cluster_with_body_limit(body_limit: usize) -> Result<Self, Error> {
        Self::from_config_with_body_limit(cluster_config()?, body_limit)
    }

    pub fn client(&self) -> Client {
        self.client.clone()
    }

    /// Review an opaque token for the receiving service's audience.
    pub async fn review_service_account_token(
        &self,
        token: &str,
        audience: &str,
    ) -> Result<Option<ServiceAccountIdentity>, Error> {
        let reviews = Api::<TokenReview>::all(self.client());
        let review = TokenReview {
            spec: TokenReviewSpec {
                token: Some(token.to_owned()),
                audiences: Some(vec![audience.to_owned()]),
            },
            ..TokenReview::default()
        };
        let reply = tokio::time::timeout(
            REQUEST_TIMEOUT,
            reviews.create(&PostParams::default(), &review),
        )
        .await
        .map_err(|error| failure("review token", audience, error))?
        .map_err(|error| failure("review token", audience, error))?;
        let Some(status) = reply.status else {
            return Err(failure("decode TokenReview", audience, "status is absent"));
        };
        if !status.authenticated.unwrap_or_default()
            || status.error.is_some_and(|error| !error.is_empty())
            || !status
                .audiences
                .is_some_and(|values| values.iter().any(|value| value == audience))
        {
            return Ok(None);
        }
        let Some(user) = status.user else {
            return Ok(None);
        };
        let Some((namespace, name)) = user
            .username
            .as_deref()
            .and_then(|username| username.strip_prefix("system:serviceaccount:"))
            .and_then(|identity| identity.split_once(':'))
            .filter(|(namespace, name)| {
                !namespace.is_empty() && !name.is_empty() && !name.contains(':')
            })
        else {
            return Ok(None);
        };
        let mut extra = user.extra.unwrap_or_default();
        let mut bound_pod = |key| {
            extra
                .remove(key)
                .filter(|values| values.len() == 1)
                .and_then(|mut values| values.pop())
        };
        Ok(Some(ServiceAccountIdentity {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
            pod_name: bound_pod("authentication.kubernetes.io/pod-name"),
            pod_uid: bound_pod("authentication.kubernetes.io/pod-uid"),
        }))
    }

    /// Read a named Secret in the selected namespace within the request deadline.
    ///
    /// # Errors
    /// Returns the Kubernetes request error or deadline expiry.
    pub async fn secret(&self, name: &str) -> anyhow::Result<Secret> {
        self.namespaced_secret(&self.namespace, name).await
    }

    /// Read a required Secret in the given namespace.
    pub async fn namespaced_secret(&self, namespace: &str, name: &str) -> anyhow::Result<Secret> {
        self.optional_secret(namespace, name)
            .await?
            .with_context(|| format!("Secret {namespace}/{name} is absent"))
    }

    /// Return None only when Kubernetes reports that the Secret is absent.
    pub async fn optional_secret(
        &self,
        namespace: &str,
        name: &str,
    ) -> anyhow::Result<Option<Secret>> {
        self.read_secret(namespace, name).await
    }

    // Client::request logs the response on decode failure. Serde errors can also quote values.
    async fn read_secret<T: DeserializeOwned>(
        &self,
        namespace: &str,
        name: &str,
    ) -> anyhow::Result<Option<T>> {
        tokio::time::timeout(REQUEST_TIMEOUT, async {
            let request = kube::core::Request::new(Secret::url_path(&(), Some(namespace)))
                .get(name, &GetParams::default())?
                .map(Body::from);
            let response = self.client.send(request).await?;
            let success = response.status().is_success();
            let body = response.into_body().collect().await?.to_bytes();
            if !success {
                // Responses has already removed the details from the Status.
                let status: kube::core::Status = serde_json::from_slice(&body)
                    .map_err(|_| anyhow::anyhow!("decode Kubernetes status"))?;
                let error = kube::Error::Api(status.boxed());
                if status_matches(&error, 404, "NotFound") {
                    return Ok(None);
                }
                return Err(anyhow::Error::from(error));
            }
            serde_json::from_slice(&body)
                .map(Some)
                .map_err(|_| anyhow::anyhow!("decode Secret"))
        })
        .await
        .map_err(anyhow::Error::from)
        .flatten()
        .with_context(|| format!("read Secret {namespace}/{name}"))
    }

    /// Return whether every named key exists and the Secret's resource version.
    ///
    /// Secret values are skipped during deserialization.
    pub async fn secret_key_presence(
        &self,
        name: &str,
        keys: &[&str],
    ) -> anyhow::Result<(bool, String)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SecretMetadata {
            resource_version: String,
        }

        #[derive(Deserialize)]
        struct SecretKeys {
            metadata: SecretMetadata,
            data: Option<BTreeMap<String, IgnoredAny>>,
        }

        let namespace = &self.namespace;
        let secret = self
            .read_secret::<SecretKeys>(namespace, name)
            .await?
            .with_context(|| format!("Secret {namespace}/{name} is absent"))?;
        let resource_version = secret.metadata.resource_version;
        anyhow::ensure!(
            !resource_version.is_empty(),
            "Secret {namespace}/{name} has no resource version"
        );
        let has_keys = secret
            .data
            .is_some_and(|data| keys.iter().all(|key| data.contains_key(*key)));
        Ok((has_keys, resource_version))
    }

    /// Read a public root from the named ConfigMap in the selected namespace.
    ///
    /// # Errors
    /// Returns an error if the request fails or the ConfigMap has no certificate.
    pub async fn public_root(&self, name: &str) -> anyhow::Result<Vec<u8>> {
        let maps = Api::<ConfigMap>::namespaced(self.client(), &self.namespace);
        let map = tokio::time::timeout(REQUEST_TIMEOUT, maps.get(name)).await??;
        Ok(map
            .data
            .and_then(|mut data| data.remove("ca.crt"))
            .filter(|pem| !pem.is_empty())
            .with_context(|| format!("ConfigMap {}/{name} lacks ca.crt", self.namespace))?
            .into_bytes())
    }

    pub async fn patch_secret_data(
        &self,
        name: &str,
        key: &str,
        value: &[u8],
    ) -> Result<(), Error> {
        self.patch_namespaced_secret_data(&self.namespace, name, key, value)
            .await
    }

    pub async fn patch_namespaced_secret_data(
        &self,
        namespace: &str,
        name: &str,
        key: &str,
        value: &[u8],
    ) -> Result<(), Error> {
        let secrets = Api::<Secret>::namespaced(self.client(), namespace);
        let patch = serde_json::json!({"data": {key: STANDARD.encode(value)}});
        tokio::time::timeout(
            REQUEST_TIMEOUT,
            secrets.patch_metadata(name, &PatchParams::default(), &Patch::Merge(&patch)),
        )
        .await
        .map_err(|error| failure("patch Secret", name, error))?
        .map_err(|error| failure("patch Secret", name, error))?;
        Ok(())
    }
}

fn cluster_config() -> Result<Config, Error> {
    if std::env::var_os("KUBERNETES_SERVICE_HOST").is_none() {
        return Err(failure(
            "read endpoint",
            "k8s",
            std::env::VarError::NotPresent,
        ));
    }
    Config::incluster().map_err(|error| failure("load ServiceAccount configuration", "k8s", error))
}

struct Responses<S> {
    service: S,
    body_limit: usize,
}

impl<S> Service<Request<Body>> for Responses<S>
where
    S: Service<Request<Body>, Response = Response<Box<DynBody>>, Error = BoxError>,
    S::Future: Send + 'static,
{
    type Response = Response<UnsyncBoxBody<Bytes, BoxError>>;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.service.poll_ready(context)
    }

    fn call(&mut self, request: Request<Body>) -> Self::Future {
        let path = request.uri().path();
        let sensitive = path
            .split('/')
            .any(|segment| matches!(segment, "secrets" | "tokenreviews"));
        let result = self.service.call(request);
        let body_limit = self.body_limit;
        Box::pin(async move {
            let response = match result.await {
                Ok(response) => response,
                Err(error) => return Err(error),
            };
            let (parts, body) = response.into_parts();
            if parts.status.is_redirection() {
                return Err(format!("Kubernetes API answered {}", parts.status).into());
            }
            let body = limited_body(body, body_limit);
            let body = if sensitive
                && (parts.status.is_client_error() || parts.status.is_server_error())
            {
                // Remove details before kube-rs records the error response.
                let bytes = match body.collect().await {
                    Ok(body) => body.to_bytes(),
                    Err(error) => return Err(error),
                };
                let code = parts.status.as_u16();
                let status = serde_json::from_slice::<kube::core::Status>(&bytes).map_or_else(
                    |_| kube::core::Status::failure("", "").with_code(code),
                    |status| kube::core::Status::failure("", &status.reason).with_code(code),
                );
                Full::new(Bytes::from(serde_json::to_vec(&status)?))
                    .map_err(|never| -> BoxError { match never {} })
                    .boxed_unsync()
            } else {
                body
            };
            Ok(Response::from_parts(parts, body))
        })
    }
}

fn limited_body(body: Box<DynBody>, limit: usize) -> UnsyncBoxBody<Bytes, BoxError> {
    Limited::new(body, limit).boxed_unsync()
}

pub fn status_matches(error: &kube::Error, code: u16, reason: &str) -> bool {
    matches!(error, kube::Error::Api(status) if status.code == code && status.reason == reason)
}

pub fn resource(
    client: Client,
    namespace: &str,
    group: &str,
    version: &str,
    name: &str,
    plural: &str,
) -> Api<DynamicObject> {
    let resource =
        ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk(group, version, name), plural);
    Api::namespaced_with(client, namespace, &resource)
}

/// The object type of an application workload in a Helm manifest.
pub const WORKLOAD_KIND: &str = "WorkloadDaemonSet";

/// The application workloads: one WorkloadDaemonSet for each application release.
pub fn workloads(client: Client, namespace: &str) -> Api<DynamicObject> {
    resource(
        client,
        namespace,
        "runtime.wasmcloud.dev",
        "v1alpha1",
        WORKLOAD_KIND,
        "workloaddaemonsets",
    )
}

/// Poll a named object with an overall deadline using only GET.
pub async fn wait_named<K, T>(
    api: &Api<K>,
    name: &str,
    timeout: Duration,
    mut ready: impl FnMut(Option<K>) -> anyhow::Result<Option<T>>,
) -> anyhow::Result<T>
where
    K: Clone + std::fmt::Debug + DeserializeOwned + Resource,
{
    let path = api.resource_url();
    tokio::time::timeout(timeout, async {
        loop {
            let object = api.get_opt(name).await?;
            if let Some(result) = ready(object)? {
                return Ok(result);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .map_err(anyhow::Error::from)
    .flatten()
    .with_context(|| format!("wait for {path}/{name}"))
}

pub fn ready(object: &DynamicObject) -> bool {
    object.data["status"]["conditions"]
        .as_array()
        .is_some_and(|conditions| {
            conditions
                .iter()
                .any(|condition| condition["type"] == "Ready" && condition["status"] == "True")
        })
}

/// Borrow a decoded entry from a Kubernetes Secret.
pub fn secret_entry<'a>(secret: &'a Secret, key: &str) -> anyhow::Result<&'a [u8]> {
    secret
        .data
        .as_ref()
        .and_then(|data| data.get(key))
        .map(|bytes| bytes.0.as_slice())
        .with_context(|| format!("database Secret key {key} is absent"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::{server::conn::http1, service::service_fn};
    use hyper_util::rt::TokioIo;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;

    struct Logs(Arc<Mutex<Vec<u8>>>);

    impl<'a> MakeWriter<'a> for Logs {
        type Writer = <Mutex<Vec<u8>> as MakeWriter<'a>>::Writer;

        fn make_writer(&'a self) -> Self::Writer {
            self.0.make_writer()
        }
    }

    #[tokio::test]
    async fn malformed_secret_values_stay_out_of_logs_and_errors() -> anyhow::Result<()> {
        const MARKER: &str = "sample-only!";
        let logs = Arc::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(Logs(Arc::clone(&logs)))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::warn!(target: "kube_client::client", "capture check");

        for data in [json!({"entry": MARKER}), json!(MARKER)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let endpoint = format!("http://{}", listener.local_addr()?);
            let api = KubernetesApi::from_config(Config::new(endpoint.parse()?))?;
            let body = Bytes::from(serde_json::to_vec(&json!({
                "metadata": {"resourceVersion": "1"},
                "data": data,
            }))?);
            let server = tokio::spawn(async move {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let service = service_fn(|_| {
                        std::future::ready(Ok::<_, std::convert::Infallible>(Response::new(
                            Full::new(body.clone()),
                        )))
                    });
                    http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(stream), service)
                        .await
                        .unwrap();
                }
            });
            let check = |error: anyhow::Error| {
                assert!(!format!("{error:?}").contains(MARKER));
                assert!(!format!("{error:#}").contains(MARKER));
            };
            let required = api.secret("sample").await;
            check(required.err().context("expected a decode error")?);
            let optional = api.optional_secret(&api.namespace, "sample").await;
            check(optional.err().context("expected a decode error")?);
            let presence = api.secret_key_presence("sample", &["entry"]).await;
            if data.is_object() {
                assert!(presence?.0);
            } else {
                check(presence.unwrap_err());
            }
            server.abort();
        }
        let logs = logs.lock().unwrap();
        let text = std::str::from_utf8(&logs)?;
        assert!(text.contains("capture check"));
        assert!(!text.contains(MARKER));
        Ok(())
    }
}
