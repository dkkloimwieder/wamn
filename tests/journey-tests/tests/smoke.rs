//! The web, certificate distribution, and Kubernetes authorization cases for the kind smoke run.

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead as _, BufReader, Write as _},
    os::{fd::AsRawFd as _, unix::process::CommandExt as _},
    path::Path,
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, ensure};
use common::{
    Org,
    activity::fixture_release,
    failure::{check_saved_traces, new_span, send_trace_spans},
    host::{self, FIXTURE, FIXTURE_PACKAGE},
    request::OtherEnv,
    run, service_account_can,
};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use hyper::{Request, body::Bytes, header::AUTHORIZATION};
use k8s_openapi::api::authorization::v1::{ResourceAttributes, SubjectAccessReview};
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Pod, Secret, ServiceAccount};
use k8s_openapi::api::rbac::v1::{ClusterRole, PolicyRule, Role};
use kube::{
    Api, Client,
    api::{ApiResource, DynamicObject, GroupVersionKind, ListParams, PostParams},
    discovery::{Discovery, Scope},
};
use rustix::{
    fs::{MemfdFlags, memfd_create},
    io::{FdFlags, fcntl_setfd},
};
use rustls::pki_types::{CertificateDer, pem::PemObject as _};
use secrecy::ExposeSecret as _;
use serde::Deserialize as _;
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt as _, time::timeout};
use wamn_env::app_chart::plan::workload_name;
use wamn_kubernetes::helm::org_release_namespace;
use wamn_registry::name;
use wamn_routes::HostOperation;

type ExpectedTraceAttributes = BTreeMap<String, (&'static str, &'static str, &'static str)>;

common::journey! {
    /// Serve the prod and preview app mounts and org control over trusted HTTPS.
    async fn the_owner_reaches_an_app_and_control_through_web() -> anyhow::Result<()> {
        let request_path = "/widget/list";
        let mut spans = Vec::new();
        let mut expected = BTreeMap::new();
        let at_in_path = "https://h.example/a@b";
        let url_key = "url.full";
        for (input, output) in [
            ("https://user:pass@h.example/p?key=s", "https://h.example/p"),
            ("https://user:p@ss@h.example/p", "https://h.example/p"),
            (at_in_path, at_in_path),
        ] {
            let (id, mut span) = new_span("journey span URL")?;
            span["attributes"] = json!([{"key": url_key, "value": {"stringValue": input}}]);
            spans.push(span);
            expected.insert(id, ("/attributes", url_key, output));
        }
        let event_key = "uri";
        let (id, mut span) = new_span("journey span event URI")?;
        span["events"] = json!([{
            "name": "request",
            "timeUnixNano": span["startTimeUnixNano"],
            "attributes": [{"key": event_key, "value": {"stringValue": "/a/b?token=x"}}],
        }]);
        spans.push(span);
        expected.insert(id, ("/events/0/attributes", event_key, "/a/b"));
        check_saved_traces(move |file| check_trace_queries(file, request_path, expected))?;
        let source = host::fixture();
        let (org, email, password) = Org::create_with_password().await?;
        let env = org.prepare_env(FIXTURE).await?;
        let cluster = &env.org.cluster;
        let mut invalid: Value = serde_json::from_slice(&std::fs::read(&env.file)?)?;
        invalid["env"] = name::MANAGEMENT_LABEL.into();
        let file = env.file.with_file_name("reserved.yaml");
        std::fs::write(&file, serde_json::to_vec(&invalid)?)?;
        let mut create = tokio::process::Command::from(cluster.env_create_command(&file));
        let result = timeout(common::cluster::COMMAND_DEADLINE, create.kill_on_drop(true).output()).await??;
        ensure!(!result.status.success(), "env create accepted the management label");
        let selector = format!("wamn.dev/org-name={},wamn.dev/env=true", env.org.name);
        let namespaces = Api::<Namespace>::all(cluster.client.clone());
        let created = namespaces.list(&ListParams::default().labels(&selector)).await?;
        ensure!(created.items.is_empty(), "env create left an environment namespace");
        env.org.create_env(&env.file).await?;
        env.apply().await?;
        // Kind serves the route metadata without an object store.
        let apply_client = async |web: &str| {
            host::reapply(&env, |file| {
                file["projects"][0]["apps"][FIXTURE]["client"] = json!({
                    "package": FIXTURE_PACKAGE,
                    "web": web,
                });
            }).await
        };
        let first = format!("sha256:{:064x}", 1);
        apply_client(&first).await?;
        env.deploy(&source, FIXTURE).await?;

        let org = &env.org;
        send_trace_spans(&spans).await?;
        let outputs = &org.cluster.outputs;
        let preview_app = "fixture-preview";
        let preview = OtherEnv::apply(org, "preview", preview_app).await?;
        let ca = common::secret_key(&org.cluster.client, "hosts", "wamn-edge-ca", "tls.crt").await?;
        let mut ca_file = File::from(memfd_create("wamn-edge-ca", MemfdFlags::CLOEXEC)?);
        ca_file.write_all(&ca)?;
        let ca_file = Arc::new(ca_file);
        let config = tempfile::tempdir()?;
        let control_url = format!("https://{}", org.management_host);
        let signed_in_command = || {
            let mut command = org.cluster.command();
            command.env("SSL_CERT_FILE", format!("/dev/fd/{}", ca_file.as_raw_fd()))
                .env("XDG_CONFIG_HOME", config.path())
                .env("WAMN_CONTROL_URL", &control_url);
            let certificate = Arc::clone(&ca_file);
            #[expect(unsafe_code, reason = "only this child inherits the certificate descriptor")]
            // SAFETY: The captured file stays open, and the callback only calls fcntl.
            unsafe {
                command.pre_exec(move || Ok(fcntl_setfd(&certificate, FdFlags::empty())?));
            }
            command
        };
        let mut login = tokio::process::Command::from(signed_in_command());
        let mut child = login.args(["login", "--url", &control_url, "--email", &email, "--password-stdin"])
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
            .kill_on_drop(true).spawn()?;
        let status = timeout(common::cluster::COMMAND_DEADLINE, async {
            let mut input = child.stdin.take().context("open the login input pipe")?;
            input.write_all(password.expose_secret().as_bytes()).await?;
            drop(input);
            Ok::<_, anyhow::Error>(child.wait().await?)
        }).await.context("wait for CLI sign-in through web")??;
        drop(password);
        ensure!(status.success(), "CLI sign-in through web failed with {status}");
        let mut deploy = signed_in_command();
        deploy.arg("deploy").arg(&source).args(["--app", preview_app, "--env"]).arg(&preview.file);
        run(deploy).await?;

        let prod_host = env.public_host()?;
        let preview_host = name::env_host(&org.name, &preview.triple.env, &outputs.base_domain.parse()?);
        let prod_mount = name::app_mount(&env.triple.project, &FIXTURE.parse()?);
        let preview_mount = name::app_mount(&preview.triple.project, &preview_app.parse()?);
        let mut tls_address = outputs.web_address;
        tls_address.set_port(443);
        let client = common::https_client(&ca, tls_address)?;
        let config_url = format!("https://{prod_host}{prod_mount}config.json");
        let serves_client = async |expected: &str| {
            let response = client.send(Request::get(&config_url).body(Bytes::new())?).await?;
            ensure!(response.status == hyper::StatusCode::OK, "{config_url} answered {}", response.status);
            let config: Value = serde_json::from_slice(&response.body().await?)?;
            anyhow::Ok(config["web"].as_str().context("config.json has no web digest")? == expected)
        };
        ensure!(serves_client(&first).await?, "{config_url} did not serve the initial web digest");

        let before = fixture_release(&env).await?;
        let second = format!("sha256:{:064x}", 2);
        apply_client(&second).await?;
        common::request::until(Duration::from_secs(60), "config.json serves the updated web digest", async || {
            Ok(serves_client(&second).await?.then_some(()))
        }).await?;
        let after = fixture_release(&env).await?;
        assert_eq!(
            (after.uid, after.digest, after.revision),
            (before.uid, before.digest, before.revision)
        );

        let (_, prod_token) = common::prepare_caller(org, &env.triple, &env.file, &source).await?;
        let (_, preview_token) = common::prepare_caller(
            org,
            &preview.triple,
            &preview.file,
            &source,
        ).await?;
        let widget_list = format!("{request_path}?selector=%7B%7D");
        let prod_path = format!("{prod_mount}api{widget_list}");
        let preview_path = format!("{preview_mount}api{widget_list}");
        let admin = host::control_route(HostOperation::ProjectList.name())?
            .path().context("project list path")?;
        let token = org.token().await?;
        for (host, expected) in [
            (&org.management_host, hyper::StatusCode::OK),
            (&prod_host, hyper::StatusCode::NOT_FOUND),
            (&preview_host, hyper::StatusCode::NOT_FOUND),
        ] {
            let request = Request::get(format!("https://{host}{admin}"))
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .body(Bytes::new())?;
            let answer = client.send(request).await?;
            ensure!(answer.status == expected, "{host}{admin} answered {}", answer.status);
            if expected == hyper::StatusCode::OK {
                let [result]: [Value; 1] = serde_json::from_slice(&answer.body().await?)?;
                ensure!(result["value"]["projects"].is_array(), "project list returned no projects array");
            }
        }
        let finish = host::control_route(HostOperation::ConnectionFinishAuthorization.name())?
            .path().context("finish authorization path")?;
        // 43 characters of base64url hold 32 bytes. Control never made this state.
        let state = format!("{}/{}/{}", env.triple.project, env.triple.env, "A".repeat(43));
        let callback = json!([{"request_id": "finish", "value": {"state": state, "error": "access_denied"}}]);
        let request = |host: &str| common::json_request(
            Request::post(format!("https://{host}{finish}"))
                .header(AUTHORIZATION, format!("Bearer {token}")),
            &callback,
        );
        let answer = client.send(request(&org.management_host)?).await?;
        ensure!(answer.status == hyper::StatusCode::OK, "finish answered {}", answer.status);
        let [result]: [Value; 1] = serde_json::from_slice(&answer.body().await?)?;
        ensure!(result["error"]["code"] == "authorization_unknown", "expected authorization_unknown");
        let status = client.send(request(&prod_host)?).await?.status;
        ensure!(status == hyper::StatusCode::NOT_FOUND, "finish on application host answered {status}");

        let control_path = host::control_route(HostOperation::ControlMine.name())?
            .path().context("control mine path")?;
        for (host, path, token) in [
            (&prod_host, prod_path.as_str(), &prod_token),
            (&preview_host, preview_path.as_str(), &preview_token),
            (&prod_host, control_path, &org.token().await?),
            (&preview_host, control_path, &org.token().await?),
        ] {
            let url = format!("https://{host}{path}");
            let refused = client.send(Request::get(&url).body(Bytes::new())?).await?;
            let status = refused.status;
            ensure!(
                status == hyper::StatusCode::UNAUTHORIZED,
                "{host} at {url} without a token answered {status}: {}",
                String::from_utf8_lossy(&refused.body().await?)
            );
            let request = Request::get(&url)
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .body(Bytes::new())?;
            let answered = client.send(request).await?;
            let status = answered.status;
            let body = answered.body().await?;
            let text = String::from_utf8_lossy(&body);
            ensure!(
                status == hyper::StatusCode::OK,
                "{host} at {url} with an authorized token answered {status}: {text}"
            );
            let [result]: [Value; 1] = serde_json::from_slice(&body)
                .with_context(|| format!("{host} at {url} returned an invalid result"))?;
            let field = if path == control_path { "projects" } else { "rows" };
            ensure!(result["value"][field].is_array(), "{host} at {url} returned no {field} array");
        }
        for (host, path, token) in [
            (&prod_host, &preview_path, &prod_token),
            (&preview_host, &prod_path, &preview_token),
        ] {
            let request = Request::get(format!("https://{host}{path}"))
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .body(Bytes::new())?;
            let status = client.send(request).await?.status;
            ensure!(status == hyper::StatusCode::NOT_FOUND, "{host}{path} answered {status}");
        }
        let choice = json!({"project": env.triple.project, "app": FIXTURE});
        let default_path = host::control_route(HostOperation::AppDefault.name())?
            .path().context("app default path")?;
        let request = common::json_request(
            Request::put(format!("https://{prod_host}{default_path}"))
                .header(AUTHORIZATION, format!("Bearer {}", org.token().await?)),
            &json!([{"request_id": "save-default", "value": choice}]),
        )?;
        let saved = client.send(request).await?;
        ensure!(saved.status == hyper::StatusCode::OK, "save default answered {}", saved.status);
        let [saved]: [Value; 1] = serde_json::from_slice(&saved.body().await?)?;
        ensure!(saved["value"].is_object(), "save default refused: {saved}");

        let apps_path = host::control_route(HostOperation::AppMine.name())?
            .path().context("app mine path")?;
        let request = Request::get(format!("https://{prod_host}{apps_path}"))
            .header(AUTHORIZATION, format!("Bearer {}", org.token().await?))
            .body(Bytes::new())?;
        let listed = client.send(request).await?;
        ensure!(listed.status == hyper::StatusCode::OK, "list apps answered {}", listed.status);
        let [mut listed]: [Value; 1] = serde_json::from_slice(&listed.body().await?)?;
        let listed: wamn_routes::host_wire::AppMineResult = serde_json::from_value(listed["value"].take())?;
        let default = listed.default.context("no default application")?;
        assert_eq!(default.project, env.triple.project.as_str());
        assert_eq!(default.app, FIXTURE);
        let app = listed.apps.iter()
            .find(|app| app.project == default.project && app.app == default.app && app.env == env.triple.env.as_str())
            .context("the default application is missing on prod")?;
        let mount = name::app_mount(&env.triple.project, &FIXTURE.parse()?);
        assert_eq!(app.url, format!("https://{prod_host}{mount}"));
        Ok(())
    }
}

fn check_trace_queries(
    file: &Path,
    request_path: &str,
    mut expected: ExpectedTraceAttributes,
) -> anyhow::Result<()> {
    let mut found_request = false;
    for line in BufReader::new(File::open(file)?).lines() {
        let batch: Value = serde_json::from_str(&line?).context("decode a captured trace batch")?;
        let spans = batch["resourceSpans"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|resource| resource["scopeSpans"].as_array().into_iter().flatten())
            .flat_map(|scope| scope["spans"].as_array().into_iter().flatten());
        for span in spans {
            if let Some(id) = span["traceId"].as_str()
                && let Some((path, key, output)) = expected.remove(id)
            {
                let value = span
                    .pointer(path)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .find(|attribute| attribute["key"].as_str() == Some(key))
                    .and_then(|attribute| attribute.pointer("/value/stringValue"))
                    .and_then(Value::as_str);
                ensure!(
                    value == Some(output),
                    "trace {id} must save {key} as {output}"
                );
            }
            for attribute in span["attributes"].as_array().into_iter().flatten() {
                let Some(key @ ("http.uri" | "url.full")) = attribute["key"].as_str() else {
                    continue;
                };
                let value = attribute
                    .pointer("/value/stringValue")
                    .and_then(Value::as_str)
                    .with_context(|| format!("expected a string for span attribute {key}"))?;
                ensure!(
                    !value.contains('?'),
                    "span attribute {key} contains a query"
                );
                found_request |= key == "http.uri" && value == request_path;
            }
        }
    }
    ensure!(
        found_request,
        "traces.jsonl has no span with http.uri {request_path}"
    );
    ensure!(
        expected.is_empty(),
        "traces.jsonl is missing test traces {:?}",
        expected.keys()
    );
    Ok(())
}

common::journey! {
    /// Installed Bundles distribute public certificates and Helm records contain no CA keys.
    async fn public_roots_arrive_with_their_certificates() -> anyhow::Result<()> {
        let env = Org::create().await?.apply(FIXTURE).await?;
        env.deploy(&host::fixture(), FIXTURE).await?;

        let org = &env.org;
        let client = &org.cluster.client;
        let namespaces = Api::<Namespace>::all(client.clone());
        let org_label = format!("wamn.dev/org-name={}", org.name);
        let params = ListParams::default().labels(&org_label);
        let (hosts, org_namespaces) = tokio::try_join!(namespaces.get("hosts"), namespaces.list(&params))?;
        let mut destinations = org_namespaces.items;
        destinations.push(hosts);
        let resource = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("trust.cert-manager.io", "v1alpha1", "Bundle"),
            "bundles",
        );
        let bundles = Api::<DynamicObject>::all_with(client.clone(), &resource);
        let sources = Api::<Secret>::namespaced(client.clone(), "platform");
        let records = latest_trust_release_records(&env).await?;
        for (release, record) in &records {
            ensure!(
                !record.contains("PRIVATE KEY-----"),
                "{release} contains a PEM private key"
            );
        }
        for bundle in bundles.list(&ListParams::default()).await? {
            let name = bundle.metadata.name.as_deref().context("Bundle name")?;
            let spec = &bundle.data["spec"];
            let selector = spec["target"]["namespaceSelector"]["matchLabels"]
                .as_object()
                .context("Bundle namespace selector")?;
            let key = spec["target"]["configMap"]["key"]
                .as_str()
                .context("target PEM key")?;
            let source = &spec["sources"][0]["secret"];
            let secret = sources
                .get(source["name"].as_str().context("source Secret name")?)
                .await?;
            let source_data = secret.data.context("source Secret data")?;
            let private_key =
                serde_json::to_value(source_data.get("tls.key").context("source signing key")?)?;
            let encoded_key = private_key.as_str().context("encoded source signing key")?;
            for (release, record) in &records {
                ensure!(
                    !record.contains(encoded_key),
                    "{release} contains the signing key for Bundle {name}"
                );
            }
            let pem = &source_data
                .get(source["key"].as_str().context("source PEM key")?)
                .context("source PEM")?
                .0;
            let certificate = CertificateDer::from_pem_slice(pem)?;
            for namespace in &destinations {
                if !selector.iter().all(|(key, value)| {
                    namespace
                        .metadata
                        .labels
                        .as_ref()
                        .and_then(|labels| labels.get(key))
                        .map(String::as_str)
                        == value.as_str()
                }) {
                    continue;
                }
                let ns = namespace
                    .metadata
                    .name
                    .as_deref()
                    .context("namespace name")?;
                let map = Api::<ConfigMap>::namespaced(client.clone(), ns)
                    .get(name)
                    .await?;
                let data = map.data.context("root bundle data")?;
                let pem = data.get(key).context("public PEM")?.as_bytes();
                let certificates =
                    CertificateDer::pem_slice_iter(pem).collect::<Result<Vec<_>, _>>()?;
                ensure!(
                    certificates.as_slice() == std::slice::from_ref(&certificate)
                        && !pem.windows(11).any(|bytes| bytes == b"PRIVATE KEY"),
                    "Bundle {name} in {ns} must contain only the source certificate"
                );
            }
        }
        Ok(())
    }
}

async fn latest_trust_release_records(env: &common::Env) -> anyhow::Result<Vec<(String, String)>> {
    let outputs = &env.org.cluster.outputs;
    let namespace = env.namespace();
    let org_storage = org_release_namespace(env.org.name.as_str());
    let env_storage = org_release_namespace(&namespace);
    let mut releases = Vec::new();
    for storage in common::cluster_support::PLATFORM_RELEASE_NAMESPACES
        .into_iter()
        .chain([org_storage.as_str(), env_storage.as_str()])
    {
        let deployed = Api::<Secret>::namespaced(env.org.cluster.client.clone(), storage)
            .list_metadata(&ListParams::default().labels("owner=helm,status=deployed"))
            .await?;
        ensure!(
            !deployed.items.is_empty(),
            "{storage} has no deployed Helm releases"
        );
        for metadata in deployed.items {
            let release = metadata
                .metadata
                .labels
                .and_then(|mut labels| labels.remove("name"))
                .context("Helm release name label")?;
            releases.push((storage, release));
        }
    }
    let mut records = Vec::new();
    for (namespace, release) in releases {
        let mut command = tokio::process::Command::new("helm");
        command
            .args([
                "get",
                "all",
                &release,
                "-n",
                namespace,
                "--kube-context",
                &outputs.context,
            ])
            .arg("--kubeconfig")
            .arg(&outputs.kubeconfig)
            .kill_on_drop(true);
        let output = timeout(common::cluster::COMMAND_DEADLINE, command.output())
            .await
            .with_context(|| format!("timed out reading Helm release {namespace}/{release}"))??;
        ensure!(
            output.status.success(),
            "read the latest Helm release {namespace}/{release}"
        );
        records.push((release, String::from_utf8(output.stdout)?));
    }
    Ok(records)
}

common::journey! {
    async fn org_service_accounts_cannot_act_in_another_org() -> anyhow::Result<()> {
        let a = Org::create().await?.apply(FIXTURE).await?;
        let b = Org::create().await?.apply(FIXTURE).await?;
        let client = &a.org.cluster.client;
        let namespaces = |env: &common::Env| {
            let namespace = env.namespace();
            [
                env.org.name.to_string(),
                org_release_namespace(env.org.name.as_str()),
                org_release_namespace(&namespace),
                namespace,
            ]
        };
        let source = namespaces(&a);
        let target = namespaces(&b);
        timeout(Duration::from_mins(5), check_authorization(client, &source, &target))
            .await
            .context("review the org service-account permissions")?
    }
}

async fn check_authorization(
    client: &Client,
    source: &[String; 4],
    target: &[String; 4],
) -> anyhow::Result<()> {
    let mut accounts = Vec::new();
    for namespace in source {
        let items = Api::<ServiceAccount>::namespaced(client.clone(), namespace)
            .list(&ListParams::default())
            .await
            .with_context(|| format!("list service accounts in {namespace}"))?
            .items;
        ensure!(!items.is_empty(), "no service accounts in {namespace}");
        for item in items {
            let name = item
                .metadata
                .name
                .context("service account without a name")?;
            accounts.push((namespace.as_str(), name));
        }
    }

    let reviews = Api::<SubjectAccessReview>::all(client.clone());
    // The env worker watches env pods and lists the env's Helm records.
    for (namespace, resource) in [
        (source[3].as_str(), "pods"),
        (source[2].as_str(), "secrets"),
    ] {
        let mut allowed = false;
        for (account_namespace, account) in &accounts {
            let attributes = ResourceAttributes {
                namespace: Some(namespace.to_owned()),
                resource: Some(resource.to_owned()),
                verb: Some("list".to_owned()),
                ..ResourceAttributes::default()
            };
            allowed = service_account_can(&reviews, account_namespace, account, attributes)
                .await
                .with_context(|| {
                    format!("{account_namespace}/{account} list {resource} in {namespace}")
                })?;
            if allowed {
                break;
            }
        }
        ensure!(
            allowed,
            "no source account can list {resource} in {namespace}"
        );
    }

    let resources = discover_resources(client).await?;
    ensure!(
        !resources.is_empty(),
        "discovery returned no namespaced resources"
    );
    let mut policies = Vec::new();
    for namespace in source.iter().chain(target) {
        let roles = Api::<Role>::namespaced(client.clone(), namespace)
            .list(&ListParams::default())
            .await
            .with_context(|| format!("list roles in {namespace}"))?;
        policies.extend(
            roles
                .items
                .into_iter()
                .flat_map(|role| role.rules.into_iter().flatten()),
        );
    }
    let roles = Api::<ClusterRole>::all(client.clone())
        .list(&ListParams::default())
        .await?;
    policies.extend(
        roles
            .items
            .into_iter()
            .flat_map(|role| role.rules.into_iter().flatten()),
    );
    let mut checks = Vec::new();
    for (resource, discovered_verbs) in &resources {
        let matching = policies.iter().filter(|rule| resource.matches(rule));
        // Discovery omits authorization verbs such as impersonate.
        let verbs: BTreeSet<_> = discovered_verbs
            .iter()
            .map(String::as_str)
            .chain(
                matching
                    .clone()
                    .flat_map(|rule| rule.verbs.iter().map(String::as_str))
                    .filter(|verb| *verb != "*"),
            )
            .collect();
        for verb in verbs {
            let names: BTreeSet<_> = matching
                .clone()
                .filter(|rule| rule.verbs.iter().any(|entry| entry == verb || entry == "*"))
                .flat_map(|rule| rule.resource_names.iter().flatten().map(String::as_str))
                .collect();
            // An unnamed review misses grants scoped to resourceNames.
            checks.push((resource, verb, None));
            checks.extend(names.into_iter().map(|name| (resource, verb, Some(name))));
        }
    }

    for namespace in target {
        let requests = accounts
            .iter()
            .flat_map(|account| checks.iter().map(move |check| (account, check)));
        stream::iter(requests)
            .map(|((account_namespace, account), &(resource, verb, name))| {
                let reviews = &reviews;
                async move {
                    let attributes = resource.attributes(namespace, verb, name);
                    let description = || {
                        format!("{account_namespace}/{account} {verb} {resource:?} {name:?} in {namespace}")
                    };
                    let allowed =
                        service_account_can(reviews, account_namespace, account, attributes)
                            .await
                            .with_context(description)?;
                    ensure!(!allowed, "unexpected access for {}", description());
                    Ok(())
                }
            })
            .buffer_unordered(16)
            .try_for_each(|()| async { Ok(()) })
            .await?;
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Resource {
    group: String,
    resource: String,
}

impl Resource {
    fn matches(&self, rule: &PolicyRule) -> bool {
        let subresource = self.resource.split_once('/').map(|(_, part)| part);
        rule.api_groups
            .iter()
            .flatten()
            .any(|group| group == &self.group || group == "*")
            && rule.resources.iter().flatten().any(|resource| {
                resource == &self.resource
                    || resource == "*"
                    || resource
                        .strip_prefix("*/")
                        .is_some_and(|part| Some(part) == subresource)
            })
    }

    fn attributes(&self, namespace: &str, verb: &str, name: Option<&str>) -> ResourceAttributes {
        let (resource, subresource) = self.resource.split_once('/').unzip();
        ResourceAttributes {
            namespace: Some(namespace.to_owned()),
            group: Some(self.group.clone()),
            resource: Some(resource.unwrap_or(&self.resource).to_owned()),
            subresource: subresource.map(str::to_owned),
            verb: Some(verb.to_owned()),
            name: name.map(str::to_owned),
            ..ResourceAttributes::default()
        }
    }
}

async fn discover_resources(
    client: &Client,
) -> anyhow::Result<BTreeMap<Resource, BTreeSet<String>>> {
    let discovery = Discovery::new(client.clone()).run().await?;
    let mut resources = BTreeMap::<_, BTreeSet<_>>::new();
    for group in discovery.groups() {
        for version in group.versions() {
            for (resource, caps) in group.versioned_resources(version) {
                if caps.scope != Scope::Namespaced {
                    continue;
                }
                for (subresource, caps) in caps.subresources {
                    resources
                        .entry(Resource {
                            group: group.name().to_owned(),
                            resource: format!("{}/{}", resource.plural, subresource.plural),
                        })
                        .or_default()
                        .extend(caps.operations);
                }
                resources
                    .entry(Resource {
                        group: group.name().to_owned(),
                        resource: resource.plural,
                    })
                    .or_default()
                    .extend(caps.operations);
            }
        }
    }
    Ok(resources)
}

common::journey! {
    /// The org admits a compliant Pod and refuses the same Pod with privilege enabled.
    async fn an_org_refuses_a_privileged_pod() -> anyhow::Result<()> {
        let org = Org::create().await?;
        let pods = Api::<Pod>::namespaced(org.cluster.client.clone(), org.name.as_str());
        let params = PostParams { dry_run: true, ..Default::default() };
        let mut pod = json!({
            "metadata": {"generateName": "pod-security-"},
            "spec": {
                "securityContext": {
                    "runAsNonRoot": true,
                    "runAsUser": 65532,
                    "runAsGroup": 65532,
                    "fsGroup": 65532,
                    "seccompProfile": {"type": "RuntimeDefault"},
                },
                "containers": [{
                    "name": "probe",
                    "image": "registry.k8s.io/pause:3.10",
                    "securityContext": {
                        "allowPrivilegeEscalation": false,
                        "capabilities": {"drop": ["ALL"]},
                        "privileged": false,
                    },
                }],
            },
        });
        pods.create(&params, &Pod::deserialize(&pod)?)
            .await
            .context("the compliant pod must be admitted")?;
        let security_context = pod["spec"]["containers"][0]["securityContext"]
            .as_object_mut()
            .expect("the probe container security context is an object");
        security_context.insert("privileged".into(), true.into());
        security_context.remove("allowPrivilegeEscalation");
        let result = pods.create(&params, &serde_json::from_value(pod)?).await;
        ensure!(
            matches!(&result, Err(kube::Error::Api(status))
                if status.code == 403
                    && status.reason == "Forbidden"
                    && status.message.contains(r#"violates PodSecurity "restricted"#)),
            "the privileged pod must be forbidden in {}: {:?}",
            org.name,
            result.map(|_| ()),
        );
        Ok(())
    }
}

common::journey! {
    /// Deny admits the rendered workload and refuses a Secret reference as the deploy account.
    async fn project_admission_refuses_workload_secret_references() -> anyhow::Result<()> {
        let env = Org::create().await?.apply(FIXTURE).await?;
        let source = common::host::fixture();
        env.deploy(&source, FIXTURE).await?;
        let triple = &env.triple;
        let namespace = env.namespace();
        let resource = kube::api::ApiResource::from_gvk_with_plural(
            &kube::api::GroupVersionKind::gvk("runtime.wasmcloud.dev", "v1alpha1", "WorkloadDaemonSet"),
            "workloaddaemonsets",
        );
        let workloads = Api::<kube::api::DynamicObject>::namespaced_with(
            env.org.cluster.client.clone(), &namespace, &resource,
        );
        let release = wamn_registry::resource_names::app_release_name(
            &triple.org, &triple.project, &triple.env, &FIXTURE.parse()?,
        );
        let mut installed = workloads.get(&workload_name(&release)).await?;
        let outputs = &env.org.cluster.outputs;
        let mut config = kube::Config::from_custom_kubeconfig(
            kube::config::Kubeconfig::read_from(&outputs.kubeconfig)?,
            &kube::config::KubeConfigOptions {
                context: Some(outputs.context.clone()),
                ..Default::default()
            },
        ).await?;
        let account = wamn_registry::name::project_operation_account(
            &triple.org, &triple.project, &triple.env,
        );
        config.auth_info.impersonate = Some(format!("system:serviceaccount:{namespace}:{account}"));
        let project = Api::<kube::api::DynamicObject>::namespaced_with(
            Client::try_from(config)?, &namespace, &resource,
        );
        let name = "admission-probe-http";
        let mut candidate = kube::api::DynamicObject::new(name, &resource).within(&namespace);
        candidate.data = json!({"spec": installed.data["spec"].take()});
        let workload = &mut candidate.data["spec"]["template"]["spec"];
        workload["kubernetes"]["service"]["name"] = name.into();
        let params = PostParams { dry_run: true, ..Default::default() };
        project.create(&params, &candidate).await.context("admit the compliant workload as the project account")?;
        candidate.data["spec"]["template"]["spec"]["hostInterfaces"][0]["secretFrom"] =
            json!([{"name":"admission-probe"}]);
        let result = project.create(&params, &candidate).await;
        ensure!(
            matches!(&result, Err(kube::Error::Api(status))
                if status.code == 403 && status.message.contains("wamn-project-operation")),
            "expected denial by the project admission policy, got {:?}",
            result.map(|_| ()),
        );
        Ok(())
    }
}
