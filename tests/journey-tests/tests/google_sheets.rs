//! Exercise Google Sheets through the deployed HTTPS package.
#[expect(
    unused_imports,
    unused_macros,
    reason = "avoid collecting pod logs on failure"
)]
mod common;

use anyhow::{Context as _, Result, ensure};
use common::{Env, Org, Routes, host};
use k8s_openapi::{
    api::core::v1::ConfigMap,
    jiff::{SignedDuration, Timestamp},
};
use kube::Api;
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use uuid::Uuid;
use wamn_platform_install::install::LOGS;

const APP: &str = "https";
const CONNECTION: &str = "sheets";
const CREATE: &str = "/v4/spreadsheets";
const MISSING: &str = "/v4/spreadsheets/not-a-sheet/values/A1";

#[derive(Deserialize)]
struct Credential {
    private_key: SecretString,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spreadsheet {
    spreadsheet_id: String,
}

#[derive(Deserialize)]
struct Cells {
    values: Vec<Vec<String>>,
}

#[derive(Deserialize)]
struct GoogleResponse {
    error: GoogleError,
}

#[derive(Deserialize)]
struct GoogleError {
    #[serde(default)]
    details: Vec<Detail>,
    status: Option<String>,
}

#[derive(Deserialize)]
struct Detail {
    reason: Option<String>,
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires: cluster, bin:helm, env:WAMN_GOOGLE_KEY_FILE"]
async fn google_sheets() -> Result<()> {
    let path = std::env::var_os("WAMN_GOOGLE_KEY_FILE").context("locate Google key file")?;
    let bytes = zeroize::Zeroizing::new(std::fs::read(path).ok().context("read Google key file")?);
    let (auth, credential) = wamn_connection_type::google::service_account(
        &bytes,
        vec!["https://www.googleapis.com/auth/spreadsheets".into()],
    )
    .ok()
    .context("import Google key file")?;
    let key: Credential = serde_json::from_str(credential.expose_secret())
        .ok()
        .context("read credential")?;
    let (env, session, routes) = deploy(
        json!({
            "primary-authority":"https://sheets.googleapis.com",
            "tls-verification":"verify-authority", "auth":auth
        }),
        &credential,
    )
    .await
    .ok()
    .context("deploy Sheets connection")?;

    let start = Timestamp::now() - Duration::from_secs(1);
    let mut failures = Vec::new();
    let mut expected = vec![("POST", CREATE.to_owned())];
    // The spreadsheet stays in Drive until the service account is deleted after the run.
    let title = format!("wamn-journey-{}", Uuid::new_v4());
    let create = send(
        &routes,
        "POST",
        CREATE,
        json!({"properties":{"title":title}}),
    )
    .await;
    let sheet = Spreadsheet::deserialize(&create["value"]["body"]).ok();
    let refused = matches!(observed(&create), Some(401 | 403));
    if let Some(sheet) = sheet.filter(|s| success(&create) && !s.spreadsheet_id.is_empty()) {
        let path = format!("{CREATE}/{}/values/A1:B2", sheet.spreadsheet_id);
        let values = [["a", "b"], ["c", "d"]];
        let put = send(
            &routes,
            "PUT",
            &format!("{path}?valueInputOption=RAW"),
            json!({"range":"A1:B2","majorDimension":"ROWS","values":values}),
        )
        .await;
        if !success(&put) {
            failures.push(failure("write", &put));
        }
        let get = send(&routes, "GET", &path, Value::Null).await;
        if !success(&get)
            || !Cells::deserialize(&get["value"]["body"]).is_ok_and(|cells| cells.values == values)
        {
            failures.push(failure("read", &get));
        }
        expected.push(("PUT", format!("{path}?valueInputOption=redacted")));
        expected.push(("GET", path));
    } else if !refused {
        failures.push(failure("create", &create));
    }
    if !refused {
        let missing = send(&routes, "GET", MISSING, Value::Null).await;
        if missing["error"]["code"] != "upstream_error"
            || missing["error"]["detail"]["observed"] != "404"
        {
            failures.push(failure("missing sheet", &missing));
        }
        expected.push(("GET", MISSING.to_owned()));
    }
    // request.send returns only the upstream status. The create event carries Google's reason.
    let end = Timestamp::now() + Duration::from_secs(1);
    let mut reason = None;
    match archived(&env, &session, start, end).await {
        Ok(rows) => {
            for row in rows {
                let text = row.to_string();
                if text.contains(&auth.key_id)
                    || key
                        .private_key
                        .expose_secret()
                        .lines()
                        .any(|line| text.contains(line))
                {
                    failures.push("credential in event".into());
                    continue;
                }
                if row["message"] != "connection call" {
                    continue;
                }
                let Some(fields) = row["fields_json"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                else {
                    failures.push("invalid connection fields".into());
                    continue;
                };
                let Some(index) = expected.iter().position(|(method, path)| {
                    fields["method"] == *method
                        && fields["target"]
                            .as_str()
                            .is_some_and(|target| target.ends_with(path))
                }) else {
                    failures.push("unexpected or duplicate connection call".into());
                    continue;
                };
                let (method, _) = expected.swap_remove(index);
                if refused && method == "POST" {
                    reason = row["response_body"].as_str().and_then(google_reason);
                }
                if let Err(error) = check_event(&row, &fields, method) {
                    failures.push(format!("{method} {error}"));
                }
            }
            for (method, _) in expected {
                failures.push(format!("missing {method} connection call"));
            }
        }
        Err(_) => failures.push("read connection events".into()),
    }
    if refused {
        failures.push(format!(
            "{} Google service account reason {}",
            failure("create", &create),
            reason.as_deref().unwrap_or("unavailable")
        ));
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

fn google_reason(body: &str) -> Option<String> {
    let error = serde_json::from_str::<GoogleResponse>(body).ok()?.error;
    error
        .details
        .into_iter()
        .find_map(|d| d.reason)
        .or(error.status)
        .filter(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

fn success(answer: &Value) -> bool {
    answer["error"].is_null() && answer["value"]["status"] == 200
}

fn observed(answer: &Value) -> Option<u16> {
    answer["error"]["detail"]["observed"].as_str()?.parse().ok()
}

fn failure(step: &str, answer: &Value) -> String {
    let status = observed(answer)
        .map(u64::from)
        .or_else(|| answer["value"]["status"].as_u64())
        .or_else(|| answer["http_status"].as_u64());
    let code = answer["error"]["code"]
        .as_str()
        .filter(|s| s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        .unwrap_or("none");
    format!(
        "{step} HTTP {} error {code}",
        status.map_or_else(|| "unknown".into(), |s| s.to_string())
    )
}

async fn deploy(parameters: Value, credential: &SecretString) -> Result<(Env, String, Routes)> {
    let env = Org::create().await?.apply(APP).await?;
    let org = &env.org;
    let (admin, session) = host::member(org, &format!("admin-{}@example.com", org.name)).await?;
    host::control(
        org,
        "project_admin.grant",
        json!({"project":env.triple.project,"principal_id":admin}),
    )
    .await?;
    let response = host::control_response_as(
        org,
        "connection.write",
        json!({
            "project":env.triple.project,"env":env.triple.env,"name":CONNECTION,
            "integration_type":"http","auth_type":"oauth2_jwt_bearer","parameters":parameters,
            "credential":credential.expose_secret(),"log_level":"info","log_payload":true
        }),
        &session,
    )
    .await?;
    ensure!(response.status().is_success(), "connection.write HTTP");
    let [answer]: [Value; 1] = serde_json::from_slice(&common::response_body(response).await?)?;
    ensure!(answer.get("value").is_some(), "connection.write refused");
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
    Ok((env, session, routes))
}

async fn send(routes: &Routes, method: &str, path: &str, body: Value) -> Value {
    let id = Uuid::now_v7().to_string();
    let input = json!([{"request_id":id,"value":{
        "method":method,"path":path,"headers":[{"name":"authorization","value":"placeholder"}],"body":body
    }}]);
    let response = routes
        .client
        .post(format!("{}/request/send", routes.endpoint))
        .header("Host", &routes.host)
        .bearer_auth(&routes.bearer)
        .json(&input)
        .send()
        .await;
    let Ok(response) = response else {
        return json!({"error":{"code":"transport"}});
    };
    let status = response.status().as_u16();
    if status == 200
        && let Ok(bytes) = common::response_body(response).await
        && let Ok([mut answer]) = serde_json::from_slice::<[Value; 1]>(&bytes)
        && answer["request_id"] == id
    {
        answer["http_status"] = status.into();
        return answer;
    }
    json!({"value":{"status":status},"error":{"code":"invalid_response"}})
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
    let upload: Duration = settings
        .get("UPLOAD_TIMEOUT")
        .context("upload timeout")?
        .parse::<SignedDuration>()?
        .try_into()?;
    // Allow the full archive interval for the last call.
    tokio::time::sleep(upload * 5).await;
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

fn check_event(row: &Value, fields: &Value, method: &str) -> Result<()> {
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
    for body in ["request_body", "response_body"] {
        if method == "GET" && body == "request_body" {
            continue;
        }
        ensure!(
            fields[format!("{body}_disposition")] == "present"
                && row[body].as_str().is_some_and(|s| !s.is_empty()),
            "missing {body}"
        );
    }
    Ok(())
}
