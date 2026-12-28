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
use rcgen::{KeyPair, PKCS_RSA_SHA256};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    time::{Instant, sleep, sleep_until, timeout},
};
use uuid::Uuid;
use wamn_http_responder::{Client, JwtBearer, Tokens};
use wamn_platform_install::install::LOGS;

const APP: &str = "https";
const OAUTH: &str = "parts-oauth";
const JWT: &str = "parts-jwt";
const ISSUER: &str = "integration@example.com";
const CONNECTION: &str = "parts";

#[derive(Deserialize)]
struct Responder {
    host: String,
    listen: SocketAddr,
    token: String,
}

impl Responder {
    fn token_url(&self) -> String {
        format!("https://{}/oauth/token", self.host)
    }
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
    let client = Client {
        id: Uuid::new_v4().to_string(),
        secret: Uuid::new_v4().to_string(),
    };
    let responder = Client {
        id: client.id.clone(),
        secret: client.secret.clone(),
    };
    let tokens = Tokens::default();
    let pair = KeyPair::generate_for(&PKCS_RSA_SHA256)?;
    let key = pair.serialize_pem();
    let jwt = JwtBearer::rs256(&pair.public_key_pem(), ISSUER, &config.token_url(), "part")?;
    let result = tokio::select! {
        result = wamn_http_responder::serve(listener, config.token.clone(), Some(responder), Some(jwt), tokens.clone(), log) => result.context("serve HTTPS responder"),
        result = exercise(&config, &requests, &client, &key, &tokens, &mut failures) => result,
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
    client: &Client,
    key: &str,
    tokens: &Tokens,
    failures: &mut Vec<String>,
) -> Result<()> {
    use Outcome::{Disabled, HttpError, Inactive, Quiet, Success, Timeout, Unknown};
    let env = Org::create().await?.apply(APP).await?;
    let org = &env.org;
    let (admin, session) = host::member(org, &format!("admin-{}@example.com", org.name)).await?;
    host::control(
        org,
        "project_admin.grant",
        json!({"project":env.triple.project,"env":env.triple.env,"principal_id":admin}),
    )
    .await?;
    let change = async |name: &str,
                        operation: &str,
                        credential: Option<&str>,
                        logging: Option<(&str, bool)>| {
        let mut input = json!({"project":env.triple.project,"env":env.triple.env,"name":name});
        if let Some(token) = credential {
            let material = if name == OAUTH {
                json!({"client_secret":token})
            } else if name == JWT {
                json!({"private_key":token})
            } else {
                json!({"key":format!("Bearer {token}")})
            };
            input["credential"] = material.to_string().into();
        }
        if let Some((level, payload)) = logging {
            input["integration_type"] = "http".into();
            let (auth_type, auth) = if name == OAUTH {
                (
                    "oauth2_client_credentials",
                    json!({
                        "client_id":client.id, "token_url":config.token_url(),
                        "scopes":["part"]
                    }),
                )
            } else if name == JWT {
                (
                    "oauth2_jwt_bearer",
                    json!({
                        "issuer":ISSUER, "token_url":config.token_url(), "scopes":["part"],
                        "key_id":"test-key", "algorithm":"RS256"
                    }),
                )
            } else {
                ("api_key", json!({"in":"header","name":"authorization"}))
            };
            input["auth_type"] = auth_type.into();
            input["parameters"] = json!({
                "primary-authority":format!("https://{}",config.host),
                "tls-verification":"verify-authority",
                "auth":auth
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
    change(CONNECTION, "connection.write", right, Some(("info", true))).await?;
    host::reapply(&env, |file| {
        file["connections"] = json!({(CONNECTION):{"version":1}});
        file["projects"][0]["apps"][APP]["connections"] = json!({"server":CONNECTION});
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
    let bad_secret = Uuid::new_v4().to_string();
    let bad_key = KeyPair::generate_for(&PKCS_RSA_SHA256)?.serialize_pem();
    let secrets = [&config.token, &wrong, &client.secret, &bad_secret];
    let clean = |text: &str, issued: &HashSet<String>, assertions: &HashSet<String>| {
        issued
            .iter()
            .chain(assertions)
            .chain(secrets)
            .all(|secret| !text.contains(secret))
            && key
                .lines()
                .chain(bad_key.lines())
                .all(|line| !text.contains(line))
    };
    let start = Timestamp::now() - Duration::from_secs(1);
    let mut expected = Vec::new();
    let mut retry_codes = BTreeMap::new();
    let mut jwt_start = 0;
    let mut call = async |method: &'static str, part: &'static str, outcome: Outcome| {
        let path = format!("/part/{part}");
        let idempotency_key = outcome.keyed(method).then(|| Uuid::new_v4().to_string());
        let send_part = || send(&routes, method, &path, false, idempotency_key.as_deref());
        let before =
            matches!(outcome, Outcome::Retry).then(|| (tokens.requests(), tokens.issued()));
        if part == "31" {
            jwt_start = tokens.requests();
        }
        let result = if matches!(part, "21" | "31") {
            timeout(Duration::from_secs(180), async {
                loop {
                    let result = send_part().await;
                    if (part == "21" && tokens.requests() > 0)
                        || (part == "31" && !tokens.assertions().is_empty())
                    {
                        break result;
                    }
                    sleep(Duration::from_secs(1)).await;
                }
            })
            .await
            .with_context(|| format!("connection not bound for {path}"))?
        } else {
            send_part().await
        };
        if let Some((requests, issued)) = before {
            if tokens.requests() <= requests {
                failures.push(format!("{path} missing token request"));
            }
            if tokens.issued() != issued {
                failures.push(format!("{path} issued tokens changed"));
            }
        }
        if let Some(key) = idempotency_key
            && !matches!(tokens.take_part_keys().as_slice(), [seen] if seen == key.as_str())
        {
            failures.push(format!("{path} expected the supplied Idempotency-Key once"));
        }
        let count = match part {
            "21" | "22" => Some(1),
            "23" => Some(2),
            "31" | "32" => Some(jwt_start + 1),
            "33" => Some(jwt_start + 2),
            _ => None,
        };
        if let Some(count) = count {
            let actual = tokens.requests();
            if actual != count {
                failures.push(format!(
                    "{path} expected {count} token requests, got {actual}"
                ));
            }
        }
        let oauth = tokens.requests() > 0;
        let answer = match result {
            Ok(answer) => answer,
            Err(error) => {
                if oauth {
                    let class = error_class(&error);
                    failures.push(format!("failed call {method} {path}: {class}"));
                    expected.push((method, part, outcome));
                } else {
                    failures.push(format!("failed call {method} {path}: {error}"));
                }
                return anyhow::Ok(());
            }
        };
        let error = &answer["error"];
        let ok = match outcome {
            Outcome::Success | Outcome::Disabled | Outcome::Quiet => {
                let value = &answer["value"];
                value["status"] == 200 && value["body"] == part_body(method, part)
            }
            Outcome::HttpError(status) => {
                error["code"] == "http_error" && error["detail"]["observed"] == status
            }
            Outcome::Unknown => error["code"] == "outcome-unknown",
            Outcome::Timeout => error["code"] == "timeout",
            Outcome::Retry => {
                retry_codes.insert(part, error["code"].as_str().unwrap_or("missing").to_owned());
                error["code"] == "retry"
            }
            Outcome::Inactive => error["code"] == "internal_error",
        };
        // The message carries no header and no body.
        if !ok && oauth {
            let message = format!(
                "unexpected result for {method} {path}: status {} error {}",
                answer["value"]["status"], error["code"]
            );
            if clean(&message, &tokens.issued(), &tokens.assertions()) {
                failures.push(message);
            } else {
                failures.push(format!("credential in result for {method} {path}"));
            }
        } else if !ok {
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
    change(CONNECTION, "connection.set_credential", Some(&wrong), None).await?;
    call("GET", "8", HttpError("401")).await?;
    change(CONNECTION, "connection.set_credential", right, None).await?;
    call("GET", "9", Success).await?;
    call("GET", "missing", HttpError("404")).await?;
    call("GET", "fail", HttpError("500")).await?;
    call("GET", "slow", Timeout).await?;
    call("POST", "14", Success).await?;
    call("POST", "slow", Unknown).await?;
    call("POST", "slow", Timeout).await?;
    change(CONNECTION, "connection.deactivate", None, None).await?;
    call("GET", "10", Inactive).await?;
    change(CONNECTION, "connection.activate", right, None).await?;
    call("GET", "11", Success).await?;
    let before = requests.0.lock().unwrap().len();
    ensure!(before > 0, "empty responder log");
    send(
        &Routes::for_app(&env, APP, other)?,
        "GET",
        "/part/7",
        true,
        None,
    )
    .await?;
    ensure!(
        requests.0.lock().unwrap().len() == before,
        "refused request reached responder"
    );
    change(CONNECTION, "connection.write", None, Some(("info", false))).await?;
    call("PUT", "12", Disabled).await?;
    change(CONNECTION, "connection.write", None, Some(("warn", false))).await?;
    call("GET", "13", Quiet).await?;
    let oauth_start = Timestamp::now();
    let secret = Some(client.secret.as_str());
    let bind = async |name: &str, credential: &str| {
        change(
            name,
            "connection.write",
            Some(credential),
            Some(("info", true)),
        )
        .await?;
        host::reapply(&env, |file| {
            file["connections"][name] = json!({"version":1});
            file["projects"][0]["apps"][APP]["connections"]["server"] = name.into();
        })
        .await?;
        // Deployment resolves the alias to a connection id (crates/env/src/env/operation.rs).
        env.deploy(&source, APP).await?;
        anyhow::Ok(())
    };
    bind(OAUTH, &client.secret).await?;
    let oauth_bound = call("GET", "21", Success).await;
    if oauth_bound.is_ok() {
        let refresh = Instant::now() + Duration::from_secs(12);
        call("GET", "22", Success).await?;
        sleep_until(refresh).await;
        call("GET", "23", Success).await?;
        let refresh = Instant::now() + Duration::from_secs(12);
        change(OAUTH, "connection.set_credential", Some(&bad_secret), None).await?;
        sleep_until(refresh).await;
        call("GET", "24", Outcome::Retry).await?;
        change(OAUTH, "connection.set_credential", secret, None).await?;
        call("GET", "25", Success).await?;
        change(OAUTH, "connection.deactivate", None, None).await?;
        call("GET", "26", Inactive).await?;
        change(OAUTH, "connection.activate", secret, None).await?;
        call("GET", "27", Success).await?;
    }
    bind(JWT, key).await?;
    if let Err(error) = call("GET", "31", Success).await {
        failures.push(error.to_string());
    } else {
        let refresh = Instant::now() + Duration::from_secs(12);
        call("GET", "32", Success).await?;
        sleep_until(refresh).await;
        call("GET", "33", Success).await?;
        change(
            JWT,
            "connection.write",
            Some(&bad_key),
            Some(("info", true)),
        )
        .await?;
        call("GET", "34", Outcome::Retry).await?;
        change(JWT, "connection.write", Some(key), Some(("info", true))).await?;
        call("GET", "35", Success).await?;
    }
    if let Err(error) = oauth_bound {
        failures.push(error.to_string());
    }
    let end = Timestamp::now() + Duration::from_secs(1);
    let rows = archived(&env, &session, start, end).await?;
    let issued = tokens.issued();
    let assertions = tokens.assertions();
    let clean = |text: &str| clean(text, &issued, &assertions);
    for row in &rows {
        ensure!(clean(&row.to_string()), "credential in event");
    }
    for part in ["24", "34"] {
        let code = retry_codes.get(part).map_or("missing", String::as_str);
        ensure!(clean(code), "credential in error code");
        println!("/part/{part} case d error code {code}");
    }
    check_events(rows, expected, oauth_start, failures)
}

enum Outcome {
    Retry,
    Success,
    HttpError(&'static str),
    Timeout,
    Unknown,
    Inactive,
    Disabled,
    Quiet,
}

fn part_body(method: &str, part: &str) -> Value {
    if matches!(method, "PUT" | "POST") {
        json!({"number":part,"stored":false})
    } else {
        json!({"number":part,"name":format!("Part {part}")})
    }
}

impl Outcome {
    fn keyed(&self, method: &str) -> bool {
        method == "POST" && !matches!(self, Self::Unknown)
    }
}

fn write_body(keyed: bool) -> Value {
    json!({"name":if keyed { "y" } else { "x" }})
}

/// The type of a failed `request.send` call, without the request or response text.
fn error_class(error: &anyhow::Error) -> String {
    // serde_json can quote part of the answer in its message.
    if error.downcast_ref::<serde_json::Error>().is_some() {
        return "invalid JSON answer".into();
    }
    // HttpError names only its failure type, and `send` names only the HTTP status.
    error.to_string()
}

async fn send(
    routes: &Routes,
    method: &str,
    path: &str,
    denied: bool,
    idempotency_key: Option<&str>,
) -> Result<Value> {
    let id = Uuid::now_v7().to_string();
    // Diagnostics see guest headers before the host replaces this value.
    let mut headers = vec![json!({"name":"authorization","value":"placeholder"})];
    if let Some(key) = idempotency_key {
        headers.push(json!({"name":"Idempotency-Key","value":key}));
    }
    let input = json!([{"request_id":id,"value":{
        "method":method,"path":path,
        "headers":headers,
        "body":matches!(method,"PUT" | "POST").then(|| write_body(idempotency_key.is_some()))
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
    // Allow the full archive interval for the last call.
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
    oauth_start: Timestamp,
    failures: &mut Vec<String>,
) -> Result<()> {
    let mut report = BTreeSet::new();
    let mut retry_severity = BTreeMap::new();
    for row in rows {
        let connection = row["message"] == "connection call";
        if !connection
            && row["time"]
                .as_str()
                .context("event time")?
                .parse::<Timestamp>()?
                < oauth_start
        {
            continue;
        }
        let fields = row["fields_json"]
            .as_str()
            .map(serde_json::from_str::<Value>)
            .transpose()?
            .unwrap_or_default();
        if !connection
            || fields["target"]
                .as_str()
                .is_some_and(|target| target.ends_with("/oauth/token"))
        {
            let names: BTreeSet<_> = fields
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys())
                .collect();
            let line = format!("{} {} {names:?}", row["message"], row["severity"]);
            if connection {
                println!("{line}");
            } else {
                report.insert(line);
            }
            continue;
        }
        let target = fields["target"].as_str().context("missing target")?;
        // The two slow POSTs differ only in their bodies once the guest extracts the key.
        let Some(index) = expected.iter().position(|(method, part, outcome)| {
            fields["method"] == *method
                && target.ends_with(&format!("/part/{part}"))
                && !(*method == "POST"
                    && *part == "slow"
                    && body_json(&row["request_body"]) != Some(write_body(outcome.keyed(method))))
        }) else {
            failures.push("unexpected or duplicate connection call".into());
            continue;
        };
        let (method, part, outcome) = expected.swap_remove(index);
        if matches!(outcome, Outcome::Retry) {
            retry_severity.insert(
                part,
                row["severity"].as_str().unwrap_or("missing").to_owned(),
            );
        }
        if let Err(error) = check_call(&row, &fields, method, part, &outcome) {
            failures.push(format!("{method} /part/{part} {error}"));
        }
    }
    for line in report {
        println!("{line}");
    }
    for part in ["24", "34"] {
        let severity = retry_severity.get(part).map_or("missing", String::as_str);
        println!("/part/{part} case d event severity {severity}");
    }
    for (method, part, _) in expected {
        failures.push(format!("missing connection call {method} /part/{part}"));
    }
    Ok(())
}

fn body_json(body: &Value) -> Option<Value> {
    serde_json::from_str(body.as_str()?).ok()
}

fn check_call(
    row: &Value,
    fields: &Value,
    method: &str,
    part: &str,
    outcome: &Outcome,
) -> Result<()> {
    let level = match outcome {
        Outcome::HttpError("500") | Outcome::Timeout | Outcome::Unknown => "error",
        Outcome::HttpError(_) => "warn",
        Outcome::Inactive => "critical",
        _ => "info",
    };
    ensure!(
        matches!(outcome, Outcome::Retry) || row["severity"] == level,
        "expected {level} severity"
    );
    let slow_post = method == "POST" && part == "slow";
    if slow_post {
        ensure!(fields["effect"] == "uncertain", "expected uncertain effect");
    }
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
    if matches!(method, "PUT" | "POST") {
        for (key, body) in [
            ("request_body", write_body(outcome.keyed(method))),
            ("response_body", part_body(method, part)),
        ] {
            let disposition = &fields[format!("{key}_disposition")];
            if slow_post && key == "response_body" {
                ensure!(disposition == "none", "unexpected response body");
            } else if matches!(outcome, Outcome::Disabled) {
                ensure!(
                    row[key] == "__wamn_nope" && disposition == "disabled",
                    "expected disabled body"
                );
            } else {
                ensure!(
                    disposition == "present" && body_json(&row[key]) == Some(body),
                    "unexpected {method} body"
                );
            }
        }
    }
    Ok(())
}
