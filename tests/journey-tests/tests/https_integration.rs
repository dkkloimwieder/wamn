//! Exercise a deployed HTTP connection through the public HTTPS responder.
#[expect(
    unused_imports,
    unused_macros,
    reason = "the shared journey macro saves private target URLs from host pod logs on failure"
)]
mod common;

use anyhow::{Context as _, Result, ensure};
use common::{Env, Org, Routes, host};
use k8s_openapi::{api::core::v1::ConfigMap, jiff::Timestamp};
use kube::Api;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpListener;
use uuid::Uuid;
use wamn_platform_install::install::LOGS;

const APP: &str = "https";
const CONNECTION: &str = "parts";

#[derive(Deserialize)]
struct Responder {
    host: String,
    listen: SocketAddr,
    token: String,
}

#[derive(Default)]
struct Requests(Arc<Mutex<Vec<u8>>>);

impl io::Write for Requests {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires: cluster, bin:helm, env:WAMN_HTTPS_RESPONDER"]
async fn https_integration() -> Result<()> {
    let path = std::env::var_os("WAMN_HTTPS_RESPONDER")
        .context("set WAMN_HTTPS_RESPONDER to the private responder JSON file")?;
    let input = std::fs::read(path).context("read WAMN_HTTPS_RESPONDER file")?;
    let config: Responder = serde_json::from_slice(&input)
        .map_err(|_| anyhow::anyhow!("invalid WAMN_HTTPS_RESPONDER JSON"))?;
    let listener = TcpListener::bind(config.listen)
        .await
        .context("bind HTTPS responder")?;
    let requests = Requests::default();
    let log = Requests(Arc::clone(&requests.0));
    let mut failures = Vec::new();
    let result = tokio::select! {
        result = wamn_http_responder::serve(listener, config.token.clone(), None, wamn_http_responder::Tokens::default(), log) => result.context("serve HTTPS responder"),
        result = exercise(&config, &requests, &mut failures) => result,
    };
    if failures.is_empty() {
        return result;
    }
    let report = failures.join("\n");
    match result {
        Ok(()) => anyhow::bail!(report),
        Err(error) => Err(error.context(report)),
    }
}

async fn exercise(
    config: &Responder,
    requests: &Requests,
    failures: &mut Vec<String>,
) -> Result<()> {
    use Outcome::{Disabled, Inactive, Quiet, Success, Timeout, Upstream};
    let env = Org::create().await?.apply(APP).await?;
    let org = &env.org;
    let (admin, session) = host::member(org, &format!("admin-{}@example.com", org.name)).await?;
    host::control(
        org,
        "project_admin.grant",
        json!({"project":env.triple.project,"principal_id":admin}),
    )
    .await?;
    let change = async |operation: &str,
                        credential: Option<&str>,
                        logging: Option<(&str, bool)>| {
        let mut input =
            json!({"project":env.triple.project,"env":env.triple.env,"name":CONNECTION});
        if let Some(token) = credential {
            input["credential"] = json!({"key":format!("Bearer {token}")}).to_string().into();
        }
        if let Some((level, payload)) = logging {
            input["integration_type"] = "http".into();
            input["auth_type"] = "api_key".into();
            input["parameters"] = json!({
                "primary-authority":format!("https://{}",config.host),
                "tls-verification":"verify-authority",
                "auth":{"in":"header","name":"authorization"}
            });
            input["log_level"] = level.into();
            input["log_payload"] = payload.into();
        }
        let response = host::control_response_as(org, operation, input, &session).await?;
        ensure!(
            response.status().is_success(),
            "{operation} HTTP {}",
            response.status()
        );
        let [answer]: [Value; 1] = serde_json::from_slice(&common::response_body(response).await?)?;
        ensure!(answer.get("value").is_some(), "{operation} refused");
        anyhow::Ok(())
    };
    let right = Some(config.token.as_str());
    change("connection.write", right, Some(("info", true))).await?;
    host::reapply(&env, |file| {
        file["connections"] = json!({(CONNECTION):{"version":1}});
        file["projects"][0]["apps"][APP]["connections"] = json!({"upstream":CONNECTION});
    })
    .await?;
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/integrations")
        .join(APP);
    env.deploy(&source, APP).await?;
    let (_, bearer) =
        common::prepare_caller(org, &env.triple, &env.file, &source, &env.app_api_url(APP)?)
            .await?;
    let routes = Routes::for_app(&env, APP, bearer)?;
    let (member, other) = host::member(org, &format!("member-{}@example.com", org.name)).await?;
    host::control(
        org,
        "member.grant",
        json!({"project":env.triple.project,"env":env.triple.env,"principal_id":member}),
    )
    .await?;
    let wrong = Uuid::new_v4().to_string();
    let start = Timestamp::now() - Duration::from_secs(1);
    let mut expected = Vec::new();
    // Each logged call has a distinct method and path, including credential changes.
    let mut call = async |method: &'static str, part: &'static str, outcome: Outcome| {
        let path = format!("/part/{part}");
        let answer = match send(&routes, method, &path, false).await {
            Ok(answer) => answer,
            Err(error) => {
                failures.push(format!("failed call {method} {path}: {error}"));
                return anyhow::Ok(());
            }
        };
        let error = &answer["error"];
        let ok = match outcome {
            Outcome::Success | Outcome::Disabled | Outcome::Quiet => {
                let value = &answer["value"];
                value["status"] == 200 && value["body"] == part_body(method, part)
            }
            Outcome::Upstream(status) => {
                error["code"] == "upstream_error" && error["detail"]["observed"] == status
            }
            Outcome::Timeout => error["code"] == "timeout",
            Outcome::Inactive => error["code"] == "internal_error",
        };
        // The message carries no header and no body.
        if !ok {
            failures.push(format!(
                "unexpected result for {method} {path}: status {} error {} detail {}",
                answer["value"]["status"], error["code"], error["detail"]
            ));
        }
        if !matches!(outcome, Outcome::Quiet) {
            expected.push((method, part, outcome));
        }
        anyhow::Ok(())
    };
    call("GET", "7", Success).await?;
    call("PUT", "7", Success).await?;
    change("connection.set_credential", Some(&wrong), None).await?;
    call("GET", "8", Upstream("401")).await?;
    change("connection.set_credential", right, None).await?;
    call("GET", "9", Success).await?;
    call("GET", "missing", Upstream("404")).await?;
    call("GET", "fail", Upstream("500")).await?;
    call("GET", "slow", Timeout).await?;
    change("connection.deactivate", None, None).await?;
    call("GET", "10", Inactive).await?;
    change("connection.activate", right, None).await?;
    call("GET", "11", Success).await?;
    let before = requests.0.lock().unwrap().len();
    ensure!(before > 0, "empty responder log");
    send(&Routes::for_app(&env, APP, other)?, "GET", "/part/7", true).await?;
    ensure!(
        requests.0.lock().unwrap().len() == before,
        "refused request reached responder"
    );
    change("connection.write", None, Some(("info", false))).await?;
    call("PUT", "12", Disabled).await?;
    change("connection.write", None, Some(("warn", false))).await?;
    call("GET", "13", Quiet).await?;
    let end = Timestamp::now() + Duration::from_secs(1);
    let rows = archived(&env, &session, start, end).await?;
    check_events(rows, expected, [&config.token, &wrong])
}

enum Outcome {
    Success,
    Upstream(&'static str),
    Timeout,
    Inactive,
    Disabled,
    Quiet,
}

fn part_body(method: &str, part: &str) -> Value {
    if method == "PUT" {
        json!({"number":part,"stored":false})
    } else {
        json!({"number":part,"name":format!("Part {part}")})
    }
}

fn put_body() -> Value {
    json!({"name":"x"})
}

async fn send(routes: &Routes, method: &str, path: &str, denied: bool) -> Result<Value> {
    let id = Uuid::now_v7().to_string();
    // Diagnostics see guest headers before the host replaces this value.
    let input = json!([{"request_id":id,"value":{
        "method":method,"path":path,
        "headers":[{"name":"authorization","value":"placeholder"}],
        "body":(method=="PUT").then(put_body)
    }}]);
    let response = routes
        .client
        .post(format!("{}/request/send", routes.endpoint))
        .header("Host", &routes.host)
        .bearer_auth(&routes.bearer)
        .json(&input)
        .send()
        .await?;
    let status = response.status();
    let body = common::response_body(response).await?;
    if denied {
        ensure!(
            status == hyper::StatusCode::FORBIDDEN,
            "expected permission refusal"
        );
        let refusal: Value = serde_json::from_slice(&body)?;
        ensure!(
            refusal["error"]["code"] == "permission-denied",
            "missing permission refusal"
        );
        return Ok(refusal);
    }
    ensure!(
        status == hyper::StatusCode::OK,
        "request.send HTTP {status}"
    );
    let [answer]: [Value; 1] = serde_json::from_slice(&body)?;
    ensure!(answer["request_id"] == id, "unexpected request id");
    Ok(answer)
}

async fn archived(
    env: &Env,
    session: &str,
    start: Timestamp,
    end: Timestamp,
) -> Result<Vec<Value>> {
    let settings = Api::<ConfigMap>::namespaced(env.org.cluster.client.clone(), LOGS)
        .get("wamn-logs-environment")
        .await?
        .data
        .context("collector settings")?;
    let upload = settings
        .get("UPLOAD_TIMEOUT")
        .and_then(|s| s.strip_suffix('s'))
        .context("upload timeout in seconds")?
        .parse::<u64>()?;
    // Allow the full archive interval for the last, suppressed call.
    tokio::time::sleep(Duration::from_secs(upload) * 5).await;
    let response = host::control_response_as(
        &env.org,
        "log.read",
        json!({
            "project":env.triple.project,"env":env.triple.env,"app":APP,
            "start":start.to_string(),"end":end.to_string(),"lowest":"info","row_limit":1000
        }),
        session,
    )
    .await?;
    ensure!(
        response.status().is_success(),
        "log.read HTTP {}",
        response.status()
    );
    let [mut answer]: [Value; 1] = serde_json::from_slice(&common::response_body(response).await?)?;
    ensure!(
        answer["value"].get("incomplete").is_none(),
        "incomplete log.read"
    );
    let Value::Array(rows) = answer["value"]["rows"].take() else {
        anyhow::bail!("missing log rows")
    };
    Ok(rows)
}

fn check_events(
    rows: Vec<Value>,
    mut expected: Vec<(&str, &str, Outcome)>,
    tokens: [&str; 2],
) -> Result<()> {
    for row in rows {
        let serialized = row.to_string();
        ensure!(
            tokens.iter().all(|token| !serialized.contains(token)),
            "credential in event"
        );
        if row["message"] != "connection call" {
            continue;
        }
        let fields: Value =
            serde_json::from_str(row["fields_json"].as_str().context("event fields")?)?;
        let target = fields["target"].as_str().context("missing target")?;
        let index = expected
            .iter()
            .position(|(method, part, _)| {
                fields["method"] == *method && target.ends_with(&format!("/part/{part}"))
            })
            .context("unexpected or duplicate connection call")?;
        let (method, part, outcome) = expected.swap_remove(index);
        let level = match outcome {
            Outcome::Upstream("500") | Outcome::Timeout => "error",
            Outcome::Upstream(_) => "warn",
            Outcome::Inactive => "critical",
            _ => "info",
        };
        ensure!(row["severity"] == level, "expected {level} severity");
        let mut masked = false;
        for key in ["request_headers", "response_headers"] {
            for pair in fields[key].as_array().into_iter().flatten() {
                if pair[0]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case("authorization"))
                {
                    ensure!(pair[1] == "redacted", "unmasked authorization");
                    masked |= key == "request_headers";
                }
            }
        }
        ensure!(masked, "missing masked authorization");
        if method == "PUT" {
            for (key, body) in [
                ("request_body", put_body()),
                ("response_body", part_body(method, part)),
            ] {
                let disposition = &fields[format!("{key}_disposition")];
                if matches!(outcome, Outcome::Disabled) {
                    ensure!(
                        row[key] == "__wamn_nope" && disposition == "disabled",
                        "expected disabled body"
                    );
                } else {
                    ensure!(
                        disposition == "present"
                            && row[key]
                                .as_str()
                                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                .as_ref()
                                == Some(&body),
                        "unexpected PUT body"
                    );
                }
            }
        }
    }
    ensure!(
        expected.is_empty(),
        "missing {} connection calls",
        expected.len()
    );
    Ok(())
}
