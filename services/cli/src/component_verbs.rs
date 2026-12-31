//! Integration administration through control host routes.

use std::path::PathBuf;

use crate::operation_verbs::ControlHost;
use anyhow::{Context as _, ensure};
use clap::{Args, Subcommand};
use secrecy::{ExposeSecret as _, SecretSlice};
use serde_json::Value;
use wamn_routes::{HostAttachment, HostRouteSet};

/// A route request with a separate, write-only credential file.
#[derive(Debug, Args)]
pub struct ConfigurationArgs {
    /// JSON request with project, name, environment, and route parameters.
    #[arg(long)]
    pub file: PathBuf,
    /// Credential value. Write, test, set-credential and activate accept this file.
    #[arg(long)]
    pub credential_file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum LogsCommand {
    /// Print one JSON object per event.
    Read(LogRead),
}

#[derive(Debug, Args, serde::Serialize)]
pub struct LogRead {
    #[arg(long)]
    project: wamn_registry::ProjectId,
    #[arg(long)]
    env: wamn_registry::EnvName,
    #[arg(long)]
    app: wamn_registry::AppName,
    /// Inclusive RFC 3339 UTC timestamp.
    #[arg(long)]
    start: String,
    /// Exclusive RFC 3339 UTC timestamp.
    #[arg(long)]
    end: String,
    /// Lowest severity to include.
    #[arg(long)]
    lowest: String,
    #[arg(long)]
    row_limit: u32,
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    connection_id: Option<String>,
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<String>,
    #[arg(long)]
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_id: Option<String>,
}

pub async fn logs(LogsCommand::Read(input): LogsCommand) -> anyhow::Result<()> {
    let result = ControlHost::from_env(None)?
        .call("log.read", &serde_json::to_value(input)?)
        .await?;
    for row in result["rows"].as_array().context("missing log rows")? {
        println!("{row}");
    }
    if let Some(reason) = result.get("incomplete") {
        anyhow::bail!("log.read incomplete: {reason}");
    }
    Ok(())
}

/// Environment connection administration.
#[derive(Debug, Args)]
pub struct ConnectionArgs {
    #[command(subcommand)]
    pub command: ConnectionCommand,
}

#[derive(Debug, Subcommand)]
pub enum ConnectionCommand {
    Write {
        #[command(flatten)]
        args: ConfigurationArgs,
        /// Google service account key for GCS or an HTTP JWT bearer grant.
        #[arg(long, conflicts_with = "credential_file", value_name = "PATH")]
        google_key_file: Option<PathBuf>,
    },
    Test(ConfigurationArgs),
    SetCredential(ConfigurationArgs),
    Authorize(ConfigurationArgs),
    Deactivate(ConfigurationArgs),
    Activate(ConfigurationArgs),
    Get(ConfigurationArgs),
}

/// Project external-system administration.
#[derive(Debug, Args)]
pub struct ExternalSystemArgs {
    #[command(subcommand)]
    pub command: ExternalSystemCommand,
}

#[derive(Debug, Subcommand)]
pub enum ExternalSystemCommand {
    Write(ConfigurationArgs),
    List(ConfigurationArgs),
    Delete(ConfigurationArgs),
}

/// The platform integration catalog, read through project authority.
#[derive(Debug, Args)]
pub struct IntegrationTypeArgs {
    #[command(subcommand)]
    pub command: IntegrationTypeCommand,
}

#[derive(Debug, Subcommand)]
pub enum IntegrationTypeCommand {
    List(ConfigurationArgs),
}

pub fn route(operation: &str) -> anyhow::Result<&'static HostAttachment> {
    HostRouteSet::Control
        .attachments()
        .chain(HostRouteSet::App.attachments())
        .map(|(_, attachment)| attachment)
        .find(|attachment| attachment.route.operation.name() == operation)
        .with_context(|| format!("control route {operation} is absent"))
}

fn request(args: &ConfigurationArgs, operation: &str) -> anyhow::Result<Value> {
    let mut value: Value =
        serde_json::from_slice(&std::fs::read(&args.file).context("read request file")?)
            .context("parse request file")?;
    ensure!(value.is_object(), "the request must be a JSON object");
    ensure!(
        value.get("credential").is_none(),
        "use --credential-file for the write-only value"
    );
    if let Some(path) = &args.credential_file {
        ensure!(
            matches!(
                operation,
                "connection.write"
                    | "connection.test"
                    | "connection.set_credential"
                    | "connection.activate"
            ),
            "this route does not accept a credential"
        );
        value["credential"] = std::fs::read_to_string(path)
            .context("read credential file")?
            .into();
    }
    ensure!(
        operation != "connection.set_credential" || args.credential_file.is_some(),
        "set-credential requires --credential-file"
    );
    Ok(value)
}

fn google_request(value: &mut Value, key: &[u8]) -> anyhow::Result<()> {
    ensure!(
        value.get("auth_type").is_none(),
        "--google-key-file supplies auth_type"
    );
    let gcs = value["integration_type"] == "gcs";
    let parameters = value
        .get_mut("parameters")
        .and_then(Value::as_object_mut)
        .context("expected connection parameters")?;
    if gcs {
        ensure!(
            !parameters.contains_key("auth"),
            "GCS key files do not accept parameters.auth"
        );
        let account = wamn_connection_type::google::gcs_service_account(key)?;
        value["auth_type"] = "google_service_account".into();
        value["credential"] = account.to_secret().expose_secret().into();
        return Ok(());
    }
    let auth = parameters
        .entry("auth")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("expected parameters.auth object")?;
    for field in [
        "issuer",
        "token_url",
        "token_authority",
        "key_id",
        "algorithm",
    ] {
        ensure!(
            !auth.contains_key(field),
            "--google-key-file supplies parameters.auth.{field}"
        );
    }
    let scopes = auth
        .remove("scopes")
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    let (parameters, credential) = wamn_connection_type::google::service_account(key, scopes)?;
    let Value::Object(mut fields) = serde_json::to_value(parameters)? else {
        unreachable!()
    };
    fields.append(auth);
    *auth = fields;
    value["auth_type"] = "oauth2_jwt_bearer".into();
    value["credential"] = credential.expose_secret().into();
    Ok(())
}

/// Call one route with the caller's token and print its response.
pub async fn configuration(args: ConfigurationArgs, operation: &str) -> anyhow::Result<()> {
    let value = request(&args, operation)?;
    send_configuration(operation, &value).await
}

async fn send_configuration(operation: &str, value: &Value) -> anyhow::Result<()> {
    let result = ControlHost::from_env(None)?.call(operation, value).await?;
    println!("{result}");
    Ok(())
}

#[derive(Debug)]
pub(crate) struct StatusError {
    pub(crate) status: hyper::StatusCode,
    message: String,
}

impl StatusError {
    pub(crate) fn new(operation: &str, status: hyper::StatusCode, body: Option<&[u8]>) -> Self {
        let mut message = format!("{operation} answered HTTP {status}");
        if let Some(body) = body {
            message.push_str(": ");
            message.push_str(&String::from_utf8_lossy(body));
        }
        Self { status, message }
    }
}

impl std::fmt::Display for StatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StatusError {}

/// Read one control response.
pub(crate) fn answer(
    operation: &str,
    response: hyper::Response<bytes::Bytes>,
) -> anyhow::Result<Value> {
    let status = response.status();
    let body = response.into_body();
    ensure!(
        status.is_success(),
        StatusError::new(
            operation,
            status,
            (status != hyper::StatusCode::UNAUTHORIZED).then_some(body.as_ref())
        )
    );
    let [mut answer]: [Value; 1] =
        serde_json::from_slice(&body).context("control route answers one request element")?;
    if let Some(error) = answer.get("error") {
        if error["code"] == "job_not_started" {
            anyhow::bail!(
                "{operation} refused: {error}. {}",
                wamn_routes::host_wire::JOB_NOT_STARTED_TEXT
            );
        }
        if operation == "edge_device.create"
            && error["code"] == "not_found"
            && error["detail"]["field"] == "name"
        {
            anyhow::bail!("the device name was revoked and cannot be reused");
        }
        anyhow::bail!("{operation} refused: {error}");
    }
    answer
        .as_object_mut()
        .context("control response object")?
        .remove("value")
        .context("control response value")
}

pub async fn connection(args: ConnectionArgs) -> anyhow::Result<()> {
    let (operation, args) = match args.command {
        ConnectionCommand::Write {
            args,
            google_key_file,
        } => {
            let operation = "connection.write";
            let mut value = request(&args, operation)?;
            if let Some(path) = google_key_file {
                let key = SecretSlice::from(std::fs::read(path).context("read Google key file")?);
                google_request(&mut value, key.expose_secret())?;
            }
            return send_configuration(operation, &value).await;
        }
        ConnectionCommand::Test(args) => ("connection.test", args),
        ConnectionCommand::SetCredential(args) => ("connection.set_credential", args),
        ConnectionCommand::Authorize(args) => {
            configuration(args, "connection.authorize").await?;
            eprintln!(
                "After you give consent, finish the authorization in the console, signed in as the same user."
            );
            return Ok(());
        }
        ConnectionCommand::Deactivate(args) => ("connection.deactivate", args),
        ConnectionCommand::Activate(args) => ("connection.activate", args),
        ConnectionCommand::Get(args) => ("connection.get", args),
    };
    configuration(args, operation).await
}

pub async fn external_system(args: ExternalSystemArgs) -> anyhow::Result<()> {
    let (operation, args) = match args.command {
        ExternalSystemCommand::Write(args) => ("external_system.write", args),
        ExternalSystemCommand::List(args) => ("external_system.list", args),
        ExternalSystemCommand::Delete(args) => ("external_system.delete", args),
    };
    configuration(args, operation).await
}

pub async fn integration_type(args: IntegrationTypeArgs) -> anyhow::Result<()> {
    match args.command {
        IntegrationTypeCommand::List(args) => configuration(args, "integration_type.list").await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route_request::request as route_request;
    use serde_json::json;

    #[test]
    fn gcs_write_supplies_the_credential_and_refuses_auth_options() {
        let key =
            rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)
                .unwrap()
                .serialize_pem();
        let bytes = serde_json::to_vec(&json!({"type":"service_account","client_email":"service@example.org","token_uri":"https://example.org/token","private_key_id":"id","private_key":key})).unwrap();
        let request = || json!({"integration_type":"gcs","parameters":{"container":"bucket"}});
        let mut value = request();
        google_request(&mut value, &bytes).unwrap();
        assert_eq!(value["auth_type"], "google_service_account");
        assert_eq!(value["parameters"], json!({"container":"bucket"}));
        let account: Value = serde_json::from_str(value["credential"].as_str().unwrap()).unwrap();
        assert!(account["private_key"].eq(&key));
        for auth in [Value::Null, json!({}), json!({"scopes":[]})] {
            let mut value = request();
            value["parameters"]["auth"] = auth;
            assert!(google_request(&mut value, &bytes).is_err());
        }
    }

    #[test]
    fn google_key_is_exclusive_to_connection_write() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            connection: ConnectionArgs,
        }
        let mut args = vec![
            "connection",
            "write",
            "--file",
            "request",
            "--google-key-file",
            "key",
        ];
        assert!(Cli::try_parse_from(&args).is_ok());
        args[1] = "set-credential";
        assert!(Cli::try_parse_from(&args).is_err());
        args[1] = "write";
        args.extend(["--credential-file", "other"]);
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test]
    fn google_write_keeps_request_options_and_refuses_overrides() {
        let key =
            rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)
                .unwrap()
                .serialize_pem();
        let bytes = serde_json::to_vec(&json!({"type":"service_account","client_email":"service@example.org","token_uri":"https://example.org:8443/token","private_key_id":"id","private_key":key})).unwrap();
        let mut value = json!({"parameters":{"auth":{"scopes":["read","write"],"subject":"user","scope_separator":","}}});
        google_request(&mut value, &bytes).unwrap();
        assert_eq!(value["auth_type"], "oauth2_jwt_bearer");
        assert_eq!(
            value["parameters"]["auth"],
            json!({"issuer":"service@example.org","token_url":"https://example.org:8443/token","key_id":"id","algorithm":"RS256","scopes":["read","write"],"subject":"user","token_authority":"example.org:8443","scope_separator":","})
        );
        let credential: Value =
            serde_json::from_str(value["credential"].as_str().unwrap()).unwrap();
        assert!(credential["private_key"].eq(&key));
        assert!(google_request(&mut json!({"auth_type":"none","parameters":{}}), &bytes).is_err());
        for field in [
            "issuer",
            "token_url",
            "token_authority",
            "key_id",
            "algorithm",
        ] {
            assert!(
                google_request(&mut json!({"parameters":{"auth":{(field):null}}}), &bytes).is_err()
            );
        }
    }

    #[test]
    fn reads_send_the_canonical_query_and_no_body() {
        let value = json!({"project":"app","env":"dev","name":"erp"});
        let request = route_request(
            "https://control.example",
            "session",
            route("connection.get").unwrap(),
            &value,
        )
        .unwrap();
        assert_eq!(request.method(), hyper::Method::GET);
        assert_eq!(request.uri().path(), "/wamn_control/connection/get");
        assert_eq!(
            hyper::body::Body::size_hint(request.body()).exact(),
            Some(0)
        );
        assert_eq!(
            Value::Object(
                url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                    .map(|(name, value)| (name.into_owned(), serde_json::from_str(&value).unwrap()))
                    .collect()
            ),
            value
        );
    }

    #[tokio::test]
    async fn writes_send_one_request_element_and_keep_credentials_out_of_the_url() {
        let value = json!({"project":"app","env":"dev","name":"erp","credential":"private-value"});
        let request = route_request(
            "https://control.example",
            "session",
            route("connection.set_credential").unwrap(),
            &value,
        )
        .unwrap();
        assert_eq!(request.method(), hyper::Method::POST);
        assert!(request.uri().query().is_none());
        let body: Value = serde_json::from_slice(
            &http_body_util::BodyExt::collect(request.into_body())
                .await
                .unwrap()
                .to_bytes(),
        )
        .unwrap();
        assert_eq!(body.as_array().unwrap().len(), 1);
        assert!(body[0]["request_id"].is_string());
        assert_eq!(body[0]["value"], value);
    }
}
