//! Cross-environment parameter copy and session identity on pooled connections.

mod common;

use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::host::{FIXTURE, control, control_reply, fixture};
use common::request::{self, OtherEnv};
use common::{App, Org, Routes};
use k8s_openapi::api::core::v1::Secret;
use kube::Api;
use serde_json::{Value, json};
use wamn_http_client::HttpClient;
use wamn_kubernetes::helm::org_release_namespace;
use wamn_registry::Triple;

const CONNECTION: &str = "upstream";

fn connection_target(triple: &Triple, name: &str) -> Value {
    json!({"project": triple.project, "env": triple.env, "name": name})
}

fn connection_parameters(header: &str) -> Value {
    json!({
        "primary-authority": "https://api.example.invalid",
        "tls-verification": "verify-authority",
        "auth": {"in": "header", "name": header},
    })
}

async fn write_connection(org: &Org, target: Value, parameters: Value) -> anyhow::Result<()> {
    let mut input = target;
    input["integration_type"] = json!("http");
    input["auth_type"] = json!("api_key");
    input["parameters"] = parameters;
    input["credential"] = json!({"key": uuid::Uuid::new_v4()}).to_string().into();
    control(org, "connection.write", input).await?;
    Ok(())
}

common::journey! {
    /// Copy parameters through control across project environments and keep the destination credential.
    async fn connection_copy_keeps_the_destination_credential() -> anyhow::Result<()> {
        let org = Org::create().await?;
        let a = OtherEnv::apply(&org, "alpha", FIXTURE).await?;
        let b = OtherEnv::apply(&org, "beta", FIXTURE).await?;
        let alpha_target = connection_target(&a.triple, CONNECTION);
        let beta_target = connection_target(&b.triple, CONNECTION);
        write_connection(&org, alpha_target.clone(), connection_parameters("X-Alpha-Key")).await?;
        write_connection(&org, beta_target.clone(), connection_parameters("X-Beta-Key")).await?;
        let alpha = control(&org, "connection.get", alpha_target).await?;
        let beta = control(&org, "connection.get", beta_target.clone()).await?;
        let mut copy = beta_target.clone();
        copy["source_env"] = json!(a.triple.env);
        control(&org, "connection.copy", copy).await?;
        let copied = control(&org, "connection.get", beta_target).await?;

        assert!(copied["parameters"].is_object());
        assert_eq!(copied["parameters"], alpha["parameters"]);
        assert!(copied["credential_created_at"].is_string());
        assert_ne!(copied["credential_created_at"], alpha["credential_created_at"]);
        assert_eq!(copied["credential_created_at"], beta["credential_created_at"]);

        drop((b, a));
        Ok(())
    }
}

common::journey! {
    async fn deactivation_refuses_only_the_selected_connection() -> anyhow::Result<()> {
        let org = Org::create().await?;
        let project = OtherEnv::apply(&org, "credentials", FIXTURE).await?;
        let selected = connection_target(&project.triple, "retiring");
        let unrelated = connection_target(&project.triple, "unrelated");
        let parameters = connection_parameters("X-Test-Key");
        write_connection(&org, selected.clone(), parameters.clone()).await?;
        write_connection(&org, unrelated.clone(), parameters.clone()).await?;
        control(&org, "connection.deactivate", selected.clone()).await?;

        let mut candidate = selected;
        candidate["parameters"] = parameters;
        let answer = control_reply(&org, "connection.test", candidate).await?;
        assert_eq!(answer["error"]["code"], "connection_inactive");

        let answer = control(&org, "connection.get", unrelated).await?;
        assert_eq!(answer["status"], "active");
        assert!(answer["credential_created_at"].is_string());
        Ok(())
    }
}

common::journey! {
    /// After the host pod restarts, the first read parses its statements cold and answers.
    /// Concurrent writes of two API services on the host's pooled connections each carry
    /// their own caller: the actor stamps, and the history operation and changer. And
    /// `number.issue` advances only this application's counters.
    async fn each_session_carries_its_own_identity() -> anyhow::Result<()> {
        let app = App::prepare(&fixture(), FIXTURE).await?;
        let client = &app.env.org.cluster.client;
        let env = &app.env;

        public_roots_arrive_with_their_certificates(env).await?;
        let old = request::delete_host(client, env, Some(0)).await?;
        request::wait_host_restarted(client, env, &old).await?;
        let (status, answer) = request::read(&app.routes, "/widget/list", &json!({})).await?;
        ensure!(
            status == 200,
            "the first read after a restart answers {status}: {answer}"
        );

        // `widget.code` is unique and takes two values, so the concurrent writes create
        // counters, which keep a history, and numbered labels, which carry actor stamps.
        let (second, bearer) = request::caller(&env.org, &env.triple, &env.file, "second", "second").await?;
        let other = Routes {
            endpoint: app.routes.endpoint.clone(),
            host: app.routes.host.clone(),
            bearer,
            client: HttpClient::builder()
                .timeout(Duration::from_secs(60))
                .build()?,
        };
        let callers = [
            (app.caller().to_string(), &app.routes),
            (second.to_string(), &other),
        ];
        let calls = callers.iter().flat_map(|(caller, routes)| {
            (0..20).map(move |index| async move {
                let key = format!("{caller}-{index}");
                let (path, element) = if index % 2 == 0 {
                    (
                        "/counter/create",
                        json!({"request_id": key, "idempotency_key": key, "label": key}),
                    )
                } else {
                    let id = uuid::Uuid::now_v7().to_string();
                    (
                        "/numbered_label/create",
                        json!({"request_id": key, "idempotency_key": key, "id": id, "stock_id": "s"}),
                    )
                };
                let answer = routes.post(path, element).await?;
                let id = &answer["value"]["id"];
                let id = id
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| id.as_i64().map(|id| id.to_string()))
                    .with_context(|| format!("{path} answers an id: {answer}"))?;
                anyhow::Ok((path, id, caller))
            })
        });
        let written = futures_util::future::try_join_all(calls).await?;

        let mut database = env.observe().await?;
        for (path, id, caller) in &written {
            if *path == "/counter/create" {
                let (operation, changed_by): (String, String) = sqlx::query_as(
                    "SELECT operation, changed_by::text FROM inventory.counter_history \
                     WHERE type = 'insert' AND row_key = jsonb_build_object('id', $1::bigint)",
                )
                .bind(id.parse::<i64>()?)
                .fetch_one(&mut database.connection)
                .await?;
                ensure!(
                    operation.starts_with("platform-fixture:counter/create") && changed_by == **caller,
                    "counter {id} of {caller} logs {operation} by {changed_by}"
                );
            } else {
                let (created_by, updated_by): (String, String) = sqlx::query_as(
                    "SELECT created_by::text, updated_by::text FROM inventory.numbered_label \
                     WHERE id = $1::uuid",
                )
                .bind(id)
                .fetch_one(&mut database.connection)
                .await?;
                ensure!(
                    created_by == **caller && updated_by == **caller,
                    "numbered label {id} of {caller} is stamped {created_by} and {updated_by}"
                );
            }
        }

        let counters = "SELECT s.app, c.sequence_id::text, c.counter, c.key_value, c.value \
                        FROM platform.number_counter c \
                        JOIN platform.number_sequence s ON s.id = c.sequence_id";
        let before: Vec<(String, String, String, String, i64)> = sqlx::query_as(counters)
            .fetch_all(&mut database.connection)
            .await?;
        app
            .routes
            .post(
                "/number/issue",
                json!({"request_id": "issue", "value": {"idempotency_key": "issue", "batch_id": "a"}}),
            )
            .await?;
        let after: Vec<(String, String, String, String, i64)> = sqlx::query_as(counters)
            .fetch_all(&mut database.connection)
            .await?;
        let advanced: Vec<_> = after.iter().filter(|row| !before.contains(row)).collect();
        ensure!(
            !advanced.is_empty() && advanced.iter().all(|row| row.0 == FIXTURE),
            "number.issue advances only this application's counters: {advanced:?}"
        );
        Ok(())
    }
}

/// Check the controller-produced targets of the installed Bundles, using their
/// source certificate Secrets and the cluster's actual namespace labels.
async fn public_roots_arrive_with_their_certificates(env: &common::Env) -> anyhow::Result<()> {
    use k8s_openapi::api::core::v1::{ConfigMap, Namespace};
    use kube::api::{ApiResource, DynamicObject, GroupVersionKind, ListParams};
    use rustls::pki_types::{CertificateDer, pem::PemObject as _};

    let org = &env.org;
    let client = &org.cluster.client;
    let namespaces = Api::<Namespace>::all(client.clone());
    let tenant = format!("wamn.dev/org-name={}", org.name);
    let params = ListParams::default().labels(&tenant);
    let (hosts, tenant) = tokio::try_join!(namespaces.get("hosts"), namespaces.list(&params))?;
    let mut destinations = tenant.items;
    destinations.push(hosts);
    let resource = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("trust.cert-manager.io", "v1alpha1", "Bundle"),
        "bundles",
    );
    let bundles = Api::<DynamicObject>::all_with(client.clone(), &resource);
    let sources = Api::<Secret>::namespaced(client.clone(), "platform");
    let records = latest_trust_release_records(env).await?;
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

async fn latest_trust_release_records(env: &common::Env) -> anyhow::Result<Vec<(String, String)>> {
    use kube::api::ListParams;

    let outputs = &env.org.cluster.outputs;
    let namespace = env.namespace();
    let org_storage = org_release_namespace(env.org.name.as_str());
    let env_storage = org_release_namespace(&namespace);
    let mut releases = Vec::new();
    for storage in ["platform", org_storage.as_ref(), env_storage.as_ref()] {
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
        let output = tokio::process::Command::new("helm")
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
            .output()
            .await?;
        ensure!(
            output.status.success(),
            "read the latest Helm release {namespace}/{release}"
        );
        records.push((release, String::from_utf8(output.stdout)?));
    }
    Ok(records)
}
