mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;

use anyhow::{Context as _, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use common::{Env, Org, failure::result_path, host, secret_key};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject as _};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row as _;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use uuid::Uuid;
use wamn_http_responder::{Client, Consent, Tokens};
use wamn_registry::name;

#[derive(Deserialize)]
struct Responder {
    host: String,
    listen: SocketAddr,
    token: String,
}

common::journey! {
    "requires: cluster, bin:helm, bin:node, env:WAMN_CHROME, env:WAMN_HTTPS_RESPONDER",
    async fn console_signs_in_authorizes_and_deactivates() -> anyhow::Result<()> {
        let chrome = std::env::var_os("WAMN_CHROME").map(PathBuf::from)
            .filter(|path| path.is_file())
            .context("Set WAMN_CHROME to the path of Chrome or Chromium.")?;
        let scratch = tempfile::tempdir()?;
        let mut browser = Command::new("node")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/browser/console.mjs"))
            .env_clear().env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TMPDIR", scratch.path()).env("HOME", scratch.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .kill_on_drop(true).spawn().context("Install node on PATH.")?;
        step(&mut browser, "check Playwright", Value::Null).await?;

        let path = std::env::var_os("WAMN_HTTPS_RESPONDER")
            .context("Set WAMN_HTTPS_RESPONDER to the private responder JSON file.")?;
        let config: Responder = serde_json::from_slice(&std::fs::read(path)?)
            .map_err(|_| anyhow::anyhow!("invalid WAMN_HTTPS_RESPONDER JSON"))?;
        let listener = TcpListener::bind(config.listen).await?;
        let org = Org::create().await?;
        upload(&org).await?;
        let env = org.apply("console").await?;
        let org = &env.org;
        let ca = secret_key(&org.cluster.client, "hosts", "wamn-edge-ca", "tls.crt").await?;
        let ca_file = scratch.path().join("ca.pem");
        std::fs::write(&ca_file, &ca)?;
        let pin = public_key(org, &ca).await?;
        let origin = format!("https://{}", org.management_host);
        let consent = Consent {
            client: Client { id: Uuid::new_v4().to_string(), secret: Uuid::new_v4().to_string() },
            redirect_uri: format!("{origin}/oauth/callback"),
        };
        let first = admin(&env, "first").await?;
        let second = admin(&env, "second").await?;
        let cli_config = tempfile::tempdir()?;
        let cli = || {
            let mut command = org.cluster.command();
            command.env("SSL_CERT_FILE", &ca_file).env("WAMN_CONTROL_URL", &origin)
                .env("XDG_CONFIG_HOME", cli_config.path()).stderr(Stdio::null());
            let mut child = Command::from(command);
            child.kill_on_drop(true);
            child
        };
        let mut login = cli().args(["login", "--url", &origin, "--email", &first.email, "--password-stdin"])
            .stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
        login.stdin.take().context("CLI login input")?
            .write_all(first.password.expose_secret().as_bytes()).await?;
        ensure!(login.wait().await?.success(), "first admin CLI login failed");
        let target = |name: &str| json!({"project":env.triple.project,"env":env.triple.env,"name":name});
        let wrong = Uuid::new_v4().to_string();
        let provider = format!("https://{}", config.host);
        let cases = [
            ("cli", "finish CLI authorization after sign-in", Some(&first)),
            ("other", "refuse a different admin", Some(&second)),
            ("denied", "deny consent", None),
            ("wrong", "refuse an invalid client", None),
        ];
        let connection = "orders";
        let authorize_url = format!("{provider}/oauth/authorize");
        let token_url = format!("{provider}/oauth/token");
        for (name, _, _) in cases {
            let secret = if name == "wrong" { &wrong } else { &consent.client.secret };
            let mut input = target(name);
            input["integration_type"] = "http".into();
            input["auth_type"] = "oauth2_authorization_code".into();
            input["credential"] = json!({"client_secret":secret}).to_string().into();
            input["parameters"] = json!({
                "primary-authority":provider, "tls-verification":"verify-authority",
                "auth":{"client_id":consent.client.id, "scopes":["part"],
                    "authorize_url":authorize_url, "token_url":token_url}
            });
            control(org, &first.session, "connection.write", input).await?;
        }
        let api = "parts";
        let key = json!({"name":api, "provider":provider, "token":config.token});
        let oauth = json!({
            "name":connection, "provider":provider, "client":consent.client.id,
            "secret":consent.client.secret, "authorize":authorize_url, "tokenUrl":token_url
        });
        let serve = wamn_http_responder::serve(listener, config.token, None, None, Some(consent),
            Tokens::default(), std::io::sink());
        let journey = async {
            let mut db = env.observe().await?;
            step(&mut browser, "sign in and open connections", json!({
                "chrome":chrome, "pin":pin, "management":org.management_host, "apex":env.public_host()?,
                "home":format!("{origin}/{}", name::org_audience(&org.name)),
                "user":first.credentials(), "env":env.triple.env
            })).await?;
            step(&mut browser, "create and test API connection", key).await?;
            let created = active_connection(&mut db.connection, api).await?;
            step(&mut browser, "test unsaved API key", Value::Null).await?;
            ensure!(active_connection(&mut db.connection, api).await? == created,
                "testing changed the connection");
            step(&mut browser, "replace and test API key", Value::Null).await?;
            let replaced = active_connection(&mut db.connection, api).await?;
            ensure!(replaced.credential != created.credential, "credential was not replaced");
            let level = "info";
            step(&mut browser, "save the first edit", json!({"level":level})).await?;
            let saved = active_connection(&mut db.connection, api).await?;
            ensure!(saved.generation > replaced.generation && saved.credential != replaced.credential
                && saved.level == level && saved.level != replaced.level,
                "first edit did not change logging and credential");
            step(&mut browser, "refuse stale edit", json!({"level":level})).await?;
            ensure!(active_connection(&mut db.connection, api).await? == saved,
                "stale edit changed the connection");
            step(&mut browser, "refuse duplicate name", Value::Null).await?;
            ensure!(active_connection(&mut db.connection, api).await? == saved,
                "duplicate creation changed the connection");
            step(&mut browser, "deactivate, activate and test API connection", Value::Null).await?;
            ensure!(active_connection(&mut db.connection, api).await?.credential != saved.credential,
                "activation did not store a new credential");
            step(&mut browser, "create OAuth connection and open events", oauth).await?;
            step(&mut browser, "authorize and allow", Value::Null).await?;

            let (pending, saved): (bool, bool) = sqlx::query_as(
                "SELECT EXISTS (SELECT FROM platform.oauth_authorization WHERE connection_id=c.id),
                        EXISTS (SELECT FROM platform.oauth_token WHERE connection_id=c.id)
                 FROM platform.connection c WHERE c.name=$1"
            ).bind(connection).fetch_one(&mut db.connection).await?;
            ensure!(pending && !saved, "expected pending authorization without a token");
            step(&mut browser, "finish and verify the success event", json!({"name":connection})).await?;

            for (name, action, user) in cases {
                let request = scratch.path().join("target.json");
                std::fs::write(&request, serde_json::to_vec(&target(name))?)?;
                let output = cli().args(["connection", "authorize", "--file"])
                    .arg(&request).output().await?;
                ensure!(output.status.success(), "{action}: wamn connection authorize failed");
                let answer: Value = serde_json::from_slice(&output.stdout)
                    .map_err(|_| anyhow::anyhow!("invalid CLI authorization response"))?;
                let url = answer["authorization_url"].as_str().context("missing provider URL")?;
                step(&mut browser, action, json!({"url":url, "name":name, "user":user.map(Admin::credentials)})).await?;
                let (saved, refused): (bool, bool) = sqlx::query_as(
                    "SELECT EXISTS (SELECT FROM platform.oauth_token WHERE connection_id=c.id
                                    AND updated_at <> '-infinity'),
                            EXISTS (SELECT FROM platform.connection_event WHERE connection_id=c.id
                                    AND event_type='oauth_callback' AND outcome='refused')
                     FROM platform.connection c WHERE c.name=$1"
                ).bind(name).fetch_one(&mut db.connection).await?;
                ensure!(saved == (name == "cli"), "{action}: unexpected token storage");
                ensure!(name != "denied" || refused, "missing refused callback event");
            }
            step(&mut browser, "deactivate connection", json!({"name":connection})).await?;
            let row = control(org, &first.session, "connection.get", target(connection)).await?;
            ensure!(row["status"] == "disabled", "connection.get did not report disabled");
            anyhow::Ok(())
        };
        let result = tokio::select! {
            result = serve => match result {
                Ok(()) => Err(anyhow::anyhow!("consent responder stopped")),
                Err(error) => Err(anyhow::Error::new(error).context("serve consent page")),
            },
            result = journey => result,
        };
        if let Err(error) = result {
            let capture = capture_failure(&mut browser).await;
            let _ = step(&mut browser, "close browser", Value::Null).await;
            if let Err(cause) = capture {
                return Err(error.context(format!("failed to save browser diagnostics: {cause}")));
            }
            return Err(error);
        }
        step(&mut browser, "close browser", Value::Null).await?;
        ensure!(browser.wait().await?.success(), "browser driver failed");
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct ActiveConnection {
    generation: i64,
    credential: Uuid,
    level: String,
    log_payload: bool,
}

async fn active_connection(db: &mut sqlx::PgConnection, name: &str) -> Result<ActiveConnection> {
    let row = sqlx::query(
        "SELECT c.active_generation, g.credential_id, c.log_level, c.log_payload
         FROM platform.connection c JOIN platform.connection_generation g
           ON g.connection_id = c.id AND g.generation = c.active_generation
         WHERE c.name = $1 AND c.active",
    )
    .bind(name)
    .fetch_one(db)
    .await?;
    Ok(ActiveConnection {
        generation: row.try_get("active_generation")?,
        credential: row.try_get("credential_id")?,
        level: row.try_get("log_level")?,
        log_payload: row.try_get("log_payload")?,
    })
}

async fn capture_failure(browser: &mut Child) -> Result<()> {
    let paths = json!({
        "image": result_path("console.png")?,
        "errors": result_path("console-errors.json")?,
    });
    step(browser, "capture failure", paths).await
}

async fn step(child: &mut Child, action: &str, data: Value) -> Result<()> {
    #[derive(Serialize)]
    struct Request<'a> {
        action: &'a str,
        data: Value,
    }
    eprintln!("console: {action}");
    let mut line = serde_json::to_vec(&Request { action, data })?;
    line.push(b'\n');
    child
        .stdin
        .as_mut()
        .context("browser stdin")?
        .write_all(&line)
        .await?;
    let mut output = BufReader::new(child.stdout.as_mut().context("browser stdout")?);
    let mut answer = String::new();
    ensure!(
        output.read_line(&mut answer).await? > 0,
        "{action}: browser driver exited"
    );
    let error: Option<String> = serde_json::from_str(&answer)?;
    if let Some(error) = error {
        anyhow::bail!("{action}: {error}");
    }
    Ok(())
}

struct Admin {
    email: String,
    password: SecretString,
    session: String,
}

impl Admin {
    fn credentials(&self) -> Value {
        json!({"email":self.email,"password":self.password.expose_secret()})
    }
}

async fn admin(env: &Env, label: &str) -> Result<Admin> {
    let email = format!("{label}-{}@example.com", env.org.name);
    let (id, session, password) = host::member_with_password(&env.org, &email).await?;
    host::control(
        &env.org,
        "project_admin.grant",
        json!({
            "project":env.triple.project, "env":env.triple.env, "principal_id":id
        }),
    )
    .await?;
    Ok(Admin {
        email,
        password,
        session,
    })
}

async fn control(org: &Org, session: &str, operation: &str, input: Value) -> Result<Value> {
    let response = host::control_response_as(org, operation, input, session).await?;
    ensure!(response.status().is_success(), "{operation} failed");
    let [mut answer]: [Value; 1] = serde_json::from_slice(&common::response_body(response).await?)?;
    answer
        .as_object_mut()
        .and_then(|a| a.remove("value"))
        .with_context(|| format!("{operation} refused"))
}

async fn public_key(org: &Org, ca: &[u8]) -> Result<String> {
    let cert = secret_key(
        &org.cluster.client,
        "hosts",
        &name::control_resource(&org.name),
        "tls.crt",
    )
    .await?;
    let der = CertificateDer::from_pem_slice(&cert)?;
    let parsed = rustls::server::ParsedCertificate::try_from(&der)?;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from_pem_slice(ca)?)?;
    rustls::client::verify_server_cert_signed_by_trust_anchor(
        &parsed,
        &roots,
        &[],
        UnixTime::now(),
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .all,
    )?;
    rustls::client::verify_server_name(
        &parsed,
        &ServerName::try_from(org.management_host.as_str())?,
    )?;
    Ok(STANDARD.encode(wamn_digest::sha256(
        parsed.subject_public_key_info().as_ref(),
    )))
}

async fn upload(org: &Org) -> Result<()> {
    let cluster = &org.cluster;
    let values = cluster.outputs.bundle.join("platform/org/values.yaml");
    let org: Value = serde_saphyr::from_slice(&std::fs::read(values)?)
        .map_err(|_| anyhow::anyhow!("parse org chart values"))?;
    let digest = org["control"]["platformUi"]
        .as_str()
        .context("Missing control.platformUi. Run cargo xtask journey-cluster --console")?;
    let key = async |field| secret_key(&cluster.client, "hosts", "wamn-object-store", field).await;
    let (access, secret) = tokio::try_join!(key("access-key"), key("secret-key"))?;
    let mut command = cluster.operator_command();
    command.env("WAMN_REGISTRY", &cluster.outputs.registry);
    command
        .args([
            "web",
            "upload",
            "--platform-ui",
            digest,
            "--bucket",
            "s3://wamn-web",
        ])
        .env(
            "AWS_ENDPOINT",
            format!("http://{}", cluster.outputs.object_store_address),
        )
        .env("AWS_ALLOW_HTTP", "true")
        .env("AWS_ACCESS_KEY_ID", std::str::from_utf8(&access)?)
        .env("AWS_SECRET_ACCESS_KEY", std::str::from_utf8(&secret)?);
    let output = Command::from(command).kill_on_drop(true).output().await?;
    ensure!(output.status.success(), "wamn web upload failed");
    Ok(())
}
