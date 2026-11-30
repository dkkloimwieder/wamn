//! Operator calls through the deployed NetSuite component.

use anyhow::{Context as _, bail, ensure};
use clap::Args as ClapArgs;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use wamn_http_client::HttpClient;

#[derive(Debug, ClapArgs)]
pub struct Args {
    credentials: PathBuf,
    project: wamn_registry::ProjectId,
    env: wamn_registry::EnvName,
    /// Application API base URL, including /<project>/<app>/api.
    host_url: String,
    record_id: String,
    query_file: PathBuf,
    /// Registered external system name for the connection.
    #[arg(long)]
    external_system: Option<String>,
}

#[derive(Deserialize)]
struct Credentials {
    account_id: String,
    client_id: String,
    certificate_id: String,
    algorithm: String,
    private_key_file: PathBuf,
}

fn write(path: &Path, value: &Value) -> anyhow::Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    serde_json::to_writer(file, value)?;
    Ok(())
}

async fn cli(program: &std::ffi::OsStr, args: &[&std::ffi::OsStr]) -> anyhow::Result<()> {
    let output = Command::new(program)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await?;
    // A failed CLI can echo request data. Do not copy its output into logs.
    ensure!(
        output.status.success(),
        "NetSuite CLI call failed: {}",
        output.status
    );
    Ok(())
}

pub async fn run(args: &Args) -> anyhow::Result<()> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = execute(args) => result,
        signal = tokio::signal::ctrl_c() => {
            signal?;
            bail!("NetSuite calls interrupted.");
        }
        _ = terminate.recv() => bail!("NetSuite calls terminated."),
    }
}

async fn execute(args: &Args) -> anyhow::Result<()> {
    let control_url = std::env::var("WAMN_CONTROL_URL").context("set WAMN_CONTROL_URL")?;
    ensure!(!control_url.is_empty(), "set WAMN_CONTROL_URL");
    let token = std::env::var("WAMN_TOKEN").context("set WAMN_TOKEN")?;
    ensure!(!token.is_empty(), "set WAMN_TOKEN");
    let credentials: Credentials = serde_json::from_slice(&std::fs::read(&args.credentials)?)
        .context("read NetSuite credentials")?;
    ensure!(
        !credentials.account_id.is_empty()
            && credentials
                .account_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && !credentials.client_id.is_empty()
            && !credentials.certificate_id.is_empty()
            && !credentials.private_key_file.as_os_str().is_empty()
            && matches!(credentials.algorithm.as_str(), "PS256" | "ES256"),
        "invalid NetSuite credentials"
    );
    // Resolve the key from the caller's directory, as the operator command does.
    let private_key = std::fs::read_to_string(&credentials.private_key_file)?;
    let query = std::fs::read_to_string(&args.query_file)?;
    let temporary = std::env::var_os("TMPDIR")
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from("/var/tmp"), PathBuf::from);
    let work = tempfile::Builder::new()
        .prefix("wamn-netsuite-live.")
        .tempdir_in(temporary)?;
    let connection = work.path().join("connection.json");
    let credential = work.path().join("credential.json");
    let origin = format!(
        "https://{}.suitetalk.api.netsuite.com",
        credentials.account_id
    );
    write(
        &connection,
        &json!({
            "project":args.project, "env":args.env, "name":"netsuite",
            "external_system":args.external_system,
            "integration_type":"http", "auth_type":"oauth2_client_credentials_jwt",
            "parameters":{
                "primary-authority":origin, "tls-verification":"verify-authority", "auth":{
                    "client_id":credentials.client_id,
                    "token_url":format!("{origin}/services/rest/auth/oauth2/v1/token"),
                    "scopes":["rest_webservices"], "key_id":credentials.certificate_id,
                    "algorithm":credentials.algorithm, "scope_separator":","
                }
            }
        }),
    )?;
    write(&credential, &json!({"private_key":private_key}))?;
    let program = std::env::var_os("WAMN_CTL")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "wamn".into());
    cli(
        &program,
        &[
            "connection".as_ref(),
            "write".as_ref(),
            "--file".as_ref(),
            connection.as_os_str(),
            "--credential-file".as_ref(),
            credential.as_os_str(),
        ],
    )
    .await?;
    let client = HttpClient::shared()?;
    let host_url = args.host_url.trim_end_matches('/');
    let call_id = work
        .path()
        .file_name()
        .context("temporary directory name")?
        .to_string_lossy();
    for (operation, path, input) in [
        (
            "record.get",
            "/record/get",
            json!({"id":args.record_id,"record_type":null}),
        ),
        ("suiteql.query", "/suiteql/query", json!({"q":query})),
    ] {
        let request_id = format!("{call_id}:{operation}");
        let body = serde_json::to_vec(&json!([{"request_id":request_id,"value":input}]))?;
        let request = hyper::Request::post(format!("{host_url}{path}"))
            .header(hyper::header::AUTHORIZATION, format!("Bearer {token}"))
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .body(body.into())
            .context("build NetSuite request")?;
        let response = client
            .send(request, Duration::from_secs(60), 16 * 1024 * 1024)
            .await
            .with_context(|| format!("call {operation}"))?;
        let status = response.status();
        ensure!(status.is_success(), "{operation} answered HTTP {status}");
        let [outcome]: [Value; 1] = serde_json::from_slice(response.body())
            .with_context(|| format!("read {operation} outcome"))?;
        ensure!(
            outcome["request_id"].as_str() == Some(&request_id),
            "{operation} returned a different request ID"
        );
        ensure!(outcome.get("error").is_none(), "{operation} refused");
        ensure!(
            outcome.get("value").is_some(),
            "{operation} returned no value"
        );
        println!("{operation} succeeded");
    }
    Ok(())
}
