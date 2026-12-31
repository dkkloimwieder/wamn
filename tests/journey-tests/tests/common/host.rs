//! Host journey helpers: the environment's host pod, the stock runtime objects,
//! calls through web and identity, and a changed environment file.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{ConfigMap, Pod};
use kube::Api;
use kube::api::{ApiResource, DynamicObject, GroupVersionKind, ListParams};
use serde_json::{Value, json};
use wamn_http_client::{HttpClient, HttpResponse};

use super::request::until;
use super::{Env, HttpsClient, Org, PLATFORM, PortForward, identity_pods, identity_port, run};

/// The fixture application that every host journey deploys.
pub const FIXTURE: &str = "platform-fixture";
pub const FIXTURE_PACKAGE: &str = "platform_fixture";

/// The source package of [`FIXTURE`].
pub fn fixture() -> PathBuf {
    super::request::fixture(FIXTURE_PACKAGE)
}

/// Change the environment file with `edit`, and run `wamn env apply` on it.
pub async fn reapply(env: &Env, edit: impl FnOnce(&mut Value)) -> anyhow::Result<()> {
    let mut file: Value = serde_json::from_slice(&std::fs::read(&env.file)?)?;
    edit(&mut file);
    // A JSON document is a YAML document.
    std::fs::write(&env.file, serde_json::to_vec(&file)?)?;
    let mut command = env.org.command().await?;
    command.args(["env", "apply", "--env"]).arg(&env.file);
    run(command).await.map(drop)
}

/// Declare `app` in the environment's one project.
pub fn declare(file: &mut Value, app: &str) {
    file["projects"][0]["apps"][app] = json!({});
}

/// A stock wasmCloud runtime resource, such as `Host` or `Workload`.
pub fn runtime(
    client: &kube::Client,
    namespace: &str,
    kind: &str,
    plural: &str,
) -> Api<DynamicObject> {
    let resource = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("runtime.wasmcloud.dev", "v1alpha1", kind),
        plural,
    );
    Api::namespaced_with(client.clone(), namespace, &resource)
}

/// The status of the condition `type_` of a stock runtime object.
pub fn condition<'a>(object: &'a DynamicObject, type_: &str) -> Option<&'a str> {
    object.data["status"]["conditions"]
        .as_array()?
        .iter()
        .find(|condition| condition["type"] == type_)?["status"]
        .as_str()
}

/// Whether a pod is Ready and has no deletion timestamp.
pub fn ready(pod: &Pod) -> bool {
    pod.metadata.deletion_timestamp.is_none()
        && pod
            .status
            .as_ref()
            .and_then(|status| status.conditions.as_ref())
            .is_some_and(|conditions| {
                conditions
                    .iter()
                    .any(|condition| condition.type_ == "Ready" && condition.status == "True")
            })
}

/// The pods of the environment's host Deployment that are not being deleted.
pub async fn host_pods(env: &Env) -> anyhow::Result<Vec<Pod>> {
    environment_host_pods(&env.org, &env.triple).await
}

pub async fn environment_host_pods(
    org: &Org,
    triple: &wamn_registry::Triple,
) -> anyhow::Result<Vec<Pod>> {
    let client = &org.cluster.client;
    let namespace = &wamn_registry::name::env_key(&triple.org, &triple.env);
    let name = wamn_registry::name::host_deployment_name(&wamn_registry::name::env_host_name(
        &triple.org,
        &triple.env,
    ));
    let selector = Api::<Deployment>::namespaced(client.clone(), namespace)
        .get(&name)
        .await?
        .spec
        .and_then(|spec| spec.selector.match_labels)
        .with_context(|| format!("the host Deployment {name} has no selector"))?
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",");
    Ok(Api::<Pod>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().labels(&selector))
        .await?
        .items
        .into_iter()
        .filter(|pod| pod.metadata.deletion_timestamp.is_none())
        .collect())
}

/// Wait until the environment has one host pod and it is Ready.
pub async fn ready_host_pod(env: &Env, deadline: Duration) -> anyhow::Result<Pod> {
    until(deadline, "one Ready host pod", || async {
        let pods = host_pods(env).await?;
        Ok(match <[_; 1]>::try_from(pods) {
            Ok([pod]) if ready(&pod) => Some(pod),
            _ => None,
        })
    })
    .await
}

/// The stock Host object of the host pod `pod`. Every Host lives in the operator's
/// namespace, and names its pod by namespace and pod address.
pub async fn host_object(
    client: &kube::Client,
    pod: &Pod,
) -> anyhow::Result<Option<DynamicObject>> {
    let address = pod
        .status
        .as_ref()
        .and_then(|status| status.pod_ip.as_deref())
        .context("the host pod has no address")?;
    let namespace = pod
        .metadata
        .namespace
        .as_deref()
        .context("host pod namespace")?;
    Ok(runtime(client, PLATFORM, "Host", "hosts")
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .find(|host| host.data["environment"] == namespace && host.data["hostname"] == address))
}

/// The workloads that a Host object reports. Its status leaves out a count of zero.
pub fn workload_count(host: &DynamicObject) -> u64 {
    host.data["status"]["workloadCount"].as_u64().unwrap_or(0)
}

/// The stock runtime objects of `kind` that the release of `app` owns.
pub async fn app_objects(
    env: &Env,
    kind: &str,
    plural: &str,
    app: &str,
) -> anyhow::Result<Vec<DynamicObject>> {
    let client = &env.org.cluster.client;
    Ok(runtime(client, &env.namespace(), kind, plural)
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|object| {
            object
                .metadata
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.get("wamn.app"))
                .is_some_and(|name| name == app)
        })
        .collect())
}

/// Call the control route `operation` with the owner session, and return its value.
pub async fn control(org: &Org, operation: &str, value: Value) -> anyhow::Result<Value> {
    let mut reply = control_reply(org, operation, value).await?;
    reply
        .as_object_mut()
        .and_then(|element| element.remove("value"))
        .with_context(|| format!("{operation} refused: {reply}"))
}

/// Call the control route and keep its structured result or refusal.
pub async fn control_reply(org: &Org, operation: &str, value: Value) -> anyhow::Result<Value> {
    let response = control_response(org, operation, value).await?;
    let status = response.status();
    let body = super::response_body(response).await?;
    let text = String::from_utf8_lossy(&body);
    ensure!(
        status == hyper::StatusCode::OK,
        "{operation} answered {status}: {text}"
    );
    let [answer] = serde_json::from_slice::<[Value; 1]>(&body)?;
    Ok(answer)
}

pub fn control_route(operation: &str) -> anyhow::Result<&'static wamn_routes::HostAttachment> {
    wamn_routes::HostRouteSet::Control
        .attachments()
        .find(|(_, attachment)| attachment.route.operation.name() == operation)
        .map(|(_, attachment)| attachment)
        .with_context(|| format!("no control route {operation}"))
}

/// Call the control route and keep its HTTP status and body.
pub async fn control_response(
    org: &Org,
    operation: &str,
    value: Value,
) -> anyhow::Result<HttpResponse> {
    control_response_as(org, operation, value, &org.token().await?).await
}

pub async fn control_response_as(
    org: &Org,
    operation: &str,
    value: Value,
    token: &str,
) -> anyhow::Result<HttpResponse> {
    let attachment = control_route(operation)?;
    let path = attachment.path().context("control route path")?;
    let outputs = &org.cluster.outputs;
    let client = web()?;
    let mut url = format!("http://{}{path}", outputs.web_address);
    let method = hyper::Method::from_bytes(attachment.method().as_bytes())?;
    let request = if method == hyper::Method::GET {
        let input = value.as_object().context("control read request object")?;
        let query = wamn_routes::read_query::encode_read_query(input);
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }
        client.request(method, url)
    } else {
        client
            .request(method, url)
            .json(&json!([{"request_id": operation, "value": value}]))
    };
    Ok(request
        .header("Host", &org.management_host)
        .bearer_auth(token)
        .send()
        .await?)
}

/// Return the status of workflow.list and require a workflow list on success.
pub async fn workflow_list_status(env: &Env, token: &str) -> anyhow::Result<hyper::StatusCode> {
    let operation = "workflow.list";
    let (_, attachment) = wamn_routes::HostRouteSet::App
        .attachments()
        .find(|(_, attachment)| attachment.route.operation.name() == operation)
        .with_context(|| format!("no application route {operation}"))?;
    let path = attachment.path().context("application route path")?;
    let org = &env.org;
    let outputs = &org.cluster.outputs;
    let host = env.public_host()?;
    let mount = wamn_registry::name::app_mount(&env.triple.project, &FIXTURE.parse()?);
    let response = web()?
        .request(
            hyper::Method::from_bytes(attachment.method().as_bytes())?,
            format!("http://{}{mount}api{path}", outputs.web_address),
        )
        .header("Host", host)
        .bearer_auth(token)
        .send()
        .await?;
    let status = response.status();
    if status == hyper::StatusCode::OK {
        let [result]: [Value; 1] = serde_json::from_slice(&super::response_body(response).await?)?;
        ensure!(
            result["value"]["result"].is_array(),
            "workflow.list returned no workflow array"
        );
    }
    Ok(status)
}

fn web() -> anyhow::Result<HttpClient> {
    HttpClient::builder(Duration::from_secs(60)).build()
}

/// Invite a member without grants through control, enroll its password and open its session.
pub async fn member(
    org: &Org,
    email: &str,
) -> anyhow::Result<(wamn_identity_protocol::PrincipalId, String)> {
    let (principal, token, _) = member_with_password(org, email).await?;
    Ok((principal, token))
}

pub async fn member_with_password(
    org: &Org,
    email: &str,
) -> anyhow::Result<(
    wamn_identity_protocol::PrincipalId,
    String,
    secrecy::SecretString,
)> {
    control(
        org,
        "user.invite",
        json!({"email": email, "display_name": "Journey member"}),
    )
    .await?;
    let client = &org.cluster.client;
    let (principal, invitation) = super::invitation(client, email).await?;
    let (token, password) =
        super::session_with_password(client, &org.name, email, &principal, &invitation).await?;
    Ok((principal, token.access_token, password))
}

pub(super) async fn identity_client(
    client: &kube::Client,
    port_name: &str,
) -> anyhow::Result<(HttpsClient, String, PortForward)> {
    let (service, pods) = identity_pods(client).await?;
    let pod = pods
        .iter()
        .find(|pod| ready(pod))
        .context("no identity pod is ready")?;
    let port = identity_port(pod, port_name)?;
    let pod_name = pod.metadata.name.as_deref().context("identity pod name")?;
    let ca = Api::<ConfigMap>::namespaced(client.clone(), "hosts")
        .get("identity-ca")
        .await?
        .data
        .and_then(|mut data| data.remove("ca.crt"))
        .context("the identity CA has no ca.crt")?;
    let forward =
        PortForward::start(Api::namespaced(client.clone(), PLATFORM), pod_name, port).await?;
    // The serving certificate names the Service address.
    let host = format!(
        "{}.{PLATFORM}.svc.cluster.local",
        service.metadata.name.context("identity Service name")?
    );
    let identity = super::https_client(ca.as_bytes(), forward.address)?;
    let base = format!("https://{host}:{}", forward.address.port());
    Ok((identity, base, forward))
}

/// Post `body` to the identity route `path` with `bearer`, and return the status and body.
pub async fn identity_post(
    client: &kube::Client,
    path: &str,
    bearer: &str,
    body: &impl serde::Serialize,
) -> anyhow::Result<(hyper::StatusCode, String)> {
    let port = if path.starts_with("/password/") {
        "password"
    } else {
        "https"
    };
    let (identity, base, _forward) = identity_client(client, port).await?;
    let request = super::json_request(
        hyper::Request::post(format!("{base}{path}"))
            .header(hyper::header::AUTHORIZATION, format!("Bearer {bearer}")),
        body,
    )?;
    let response = identity.send(request).await?;
    let status = response.status;
    let body = response.body().await?;
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

/// A local port-forward to one pod port. Drop closes it.
pub struct Forward(PortForward);

impl Forward {
    pub async fn start(
        client: &kube::Client,
        namespace: &str,
        pod: &str,
        port: u16,
    ) -> anyhow::Result<Self> {
        Ok(Self(
            PortForward::start(Api::namespaced(client.clone(), namespace), pod, port).await?,
        ))
    }

    pub fn address(&self) -> SocketAddr {
        self.0.address
    }
}
