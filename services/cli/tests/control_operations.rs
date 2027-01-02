//! The CLI sends target-only requests and keeps route and Job failures fatal.

use std::io::{BufRead as _, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use anyhow::Context as _;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};

fn fixture_session(org: &str) -> String {
    let claims = json!({
        "iss": "https://identity.example.test",
        "sub": "00112233-4455-6677-8899-aabbccddeeff",
        "aud": wamn_registry::name::org_audience(&org.parse().unwrap()),
        "exp": 2,
        "iat": 1,
        "jti": "fixture",
        "client_id": wamn_identity_protocol::records::WEB_CLIENT_ID,
    });
    format!(
        "fixture.{}.signature",
        URL_SAFE_NO_PAD.encode(claims.to_string())
    )
}

struct Request {
    method: String,
    path: String,
    value: Value,
}

fn exchange(
    listener: &TcpListener,
    authorization: &str,
    status: u16,
    answer: Value,
) -> anyhow::Result<Option<Request>> {
    let (mut stream, _) = listener.accept()?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = std::io::BufReader::new(&mut stream);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().context("HTTP method")?.to_owned();
    let path = parts.next().context("HTTP path")?.to_owned();
    let mut length = 0;
    let mut authorized = false;
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').context("HTTP header")?;
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse()?;
        }
        if name.eq_ignore_ascii_case("authorization") {
            authorized = value.trim() == authorization;
        }
    }
    assert!(authorized);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let value = if method == "GET" {
        assert!(body.is_empty());
        let query = path.split_once('?').context("read query")?.1;
        Value::Object(
            url::form_urlencoded::parse(query.as_bytes())
                .map(|(name, value)| {
                    serde_json::from_str(&value).map(|value| (name.into_owned(), value))
                })
                .collect::<Result<_, _>>()?,
        )
    } else {
        let mut request: Value = serde_json::from_slice(&body)?;
        request[0]["value"].take()
    };
    let body = serde_json::to_vec(&[answer])?;
    write!(
        stream,
        "HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    Ok(Some(Request {
        method,
        path,
        value,
    }))
}

fn command(root: &Path, url: &str, arguments: &[&str]) -> anyhow::Result<Command> {
    let file = root.join("env.yaml");
    std::fs::write(
        &file,
        "org: acme
env: dev
target: cloud
revocation_seconds: 60
projects:
  - name: apps
    database: {instances: 1, storage: 2Gi, cpu: 200m, memory: 256Mi}
    apps: {a: {}}
",
    )?;
    let mut command = control_command(root, url);
    command.args(arguments).arg("--env").arg(file);
    Ok(command)
}

fn control_command(root: &Path, url: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wamn"));
    command
        .current_dir(root)
        .stdin(Stdio::null())
        .env_clear()
        .env("WAMN_CONTROL_URL", url)
        .env("WAMN_TOKEN", fixture_session("acme"));
    command
}

fn run(
    root: &Path,
    arguments: &[&str],
    session_org: &str,
    responses: Vec<(u16, Value)>,
) -> anyhow::Result<(Output, Vec<Request>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}", listener.local_addr()?);
    let mut command = if matches!(arguments.first().copied(), Some("project" | "env")) {
        let mut command = control_command(root, &url);
        command.args(arguments);
        command
    } else {
        command(root, &url, arguments)?
    };
    let token = fixture_session(session_org);
    let authorization = format!("Bearer {token}");
    command.env("WAMN_TOKEN", token);
    let server = std::thread::spawn(move || -> anyhow::Result<Vec<Request>> {
        let mut requests = Vec::new();
        for (status, answer) in responses {
            let Some(request) = exchange(&listener, &authorization, status, answer)? else {
                break;
            };
            requests.push(request);
        }
        Ok(requests)
    });
    let output = command.output()?;
    // A failed child must not leave the server waiting for an expected request.
    if server.is_finished() {
        return Ok((output, server.join().unwrap()?));
    }
    // Wake accept if the CLI stopped before sending all requests.
    let _ = TcpStream::connect(url.trim_start_matches("http://"));
    Ok((output, server.join().unwrap()?))
}

#[test]
fn route_denials_and_failed_jobs_exit_nonzero() -> anyhow::Result<()> {
    let scratch = tempfile::tempdir()?;
    let digest = (format!("sha256:{}", "a".repeat(64)))
        .parse::<wamn_digest::Digest>()
        .unwrap();
    for responses in [
        vec![(403, json!({"error":{"code":"forbidden"}}))],
        vec![(200, json!({"error":{"code":"project_admin_required"}}))],
        vec![
            (200, json!({"value":{"job":"op-fixture"}})),
            (200, json!({"error":{"code":"not_found"}})),
        ],
        vec![
            (200, json!({"value":{"job":"op-fixture"}})),
            (
                200,
                json!({"value":{"job":"op-fixture", "state":"failed", "log":"SQL execution failed"}}),
            ),
        ],
    ] {
        let response_count = responses.len();
        let (output, requests) = run(
            scratch.path(),
            &["deploy", "--app", "a", "--release", &digest.to_string()],
            "acme",
            responses,
        )?;
        assert_eq!(requests.len(), response_count);
        assert!(!output.status.success());
    }
    Ok(())
}

#[test]
fn membership_posts_the_environment_from_the_file() -> anyhow::Result<()> {
    let scratch = tempfile::tempdir()?;
    let principal = "00112233-4455-6677-8899-aabbccddeeff";
    for (verb, path) in [
        ("grant-project-admin", "/wamn_control/project_admin/grant"),
        ("revoke-project-admin", "/wamn_control/project_admin/revoke"),
        ("grant-project-env-membership", "/wamn_control/member/grant"),
        (
            "revoke-project-env-membership",
            "/wamn_control/member/revoke",
        ),
    ] {
        let arguments = [verb, "--project", "apps", "--principal-id", principal];
        let (output, requests) = run(
            scratch.path(),
            &arguments,
            "acme",
            vec![(200, json!({"value": {}}))],
        )?;
        assert!(output.status.success(), "{output:?}");
        let [request] = requests.as_slice() else {
            anyhow::bail!("expected one membership request");
        };
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, path);
        assert_eq!(request.value["project"], "apps");
        assert_eq!(request.value["env"], "dev");
        assert_eq!(request.value["principal_id"], principal);
        let (output, requests) = run(
            scratch.path(),
            &arguments,
            "other",
            vec![(200, json!({"value": {}}))],
        )?;
        assert!(!output.status.success());
        assert!(requests.is_empty());
    }
    Ok(())
}

#[test]
fn role_commands_target_the_environment_from_the_file() -> anyhow::Result<()> {
    let scratch = tempfile::tempdir()?;
    let user = "00112233-4455-6677-8899-aabbccddeeff";
    let role = ["--role", "reader"];
    let assignment = ["--role", "reader", "--user-id", user];
    let permission = ["--role", "reader", "--operation", "log.read"];
    for (verb, method, path, args) in [
        ("list-roles", "GET", "role/list", &[][..]),
        ("list-role-users", "GET", "user_role/list", &[]),
        ("list-permissions", "GET", "permission/list", &role),
        ("create-role", "POST", "role/create", &role),
        ("activate-role", "POST", "role/activate", &role),
        ("deactivate-role", "POST", "role/deactivate", &role),
        ("grant-role", "POST", "user_role/grant", &assignment),
        ("revoke-role", "POST", "user_role/revoke", &assignment),
        ("grant-permission", "POST", "permission/grant", &permission),
        (
            "revoke-permission",
            "POST",
            "permission/revoke",
            &permission,
        ),
    ] {
        let mut arguments = vec![verb, "--project", "apps"];
        arguments.extend_from_slice(args);
        let (output, requests) = run(
            scratch.path(),
            &arguments,
            "acme",
            vec![(200, json!({"value": {}}))],
        )?;
        assert!(output.status.success(), "{output:?}");
        let [request] = requests.as_slice() else {
            anyhow::bail!("expected one request for {verb}");
        };
        assert_eq!(request.method, method);
        assert_eq!(
            request.path.parse::<hyper::Uri>()?.path(),
            format!("/wamn_control/{path}")
        );
        let mut expected = json!({"project": "apps", "env": "dev"});
        if !args.is_empty() {
            expected["role"] = json!("reader");
        }
        if args == assignment {
            expected["user_id"] = json!(user);
        }
        if args == permission {
            expected["operation"] = json!("log.read");
        }
        assert_eq!(request.value, expected, "{verb}");
    }
    Ok(())
}

const UNREACHABLE_CONTROL_URL: &str = "http://127.0.0.1:0";

fn assert_refuses(command: &mut Command, expected: &str) -> anyhow::Result<()> {
    let output = command.output()?;
    let stderr = String::from_utf8(output.stderr)?;
    assert!(!output.status.success(), "{command:?} succeeded");
    assert!(stderr.contains(expected), "expected {expected:?}: {stderr}");
    Ok(())
}

#[test]
fn env_data_deletion_confirmation_without_terminal() -> anyhow::Result<()> {
    let scratch = tempfile::tempdir()?;
    for (confirmation, expected) in [
        (&[][..], "data deletion requires a terminal confirmation"),
        (
            &["--confirm", "apps"][..],
            "environment confirmation differs",
        ),
        (&["--confirm", " acme/dev/apps "][..], "call control route"),
    ] {
        assert_refuses(
            control_command(scratch.path(), UNREACHABLE_CONTROL_URL)
                .args(["env", "deactivate-project", "acme/dev/apps", "--data"])
                .args(confirmation),
            expected,
        )?;
    }
    let output = control_command(scratch.path(), UNREACHABLE_CONTROL_URL)
        .args([
            "env",
            "deactivate-project",
            "acme/dev/apps",
            "--confirm",
            "acme/dev/apps",
        ])
        .output()?;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    Ok(())
}

#[test]
fn schema_reset_confirmation_without_terminal() -> anyhow::Result<()> {
    let scratch = tempfile::tempdir()?;
    for (confirmation, expected) in [
        (&[][..], "schema reset requires a terminal confirmation"),
        (
            &["--confirm", "acme/dev/apps"][..],
            "project confirmation differs",
        ),
        (&["--confirm", " apps "][..], "call control route"),
    ] {
        let mut command = command(
            scratch.path(),
            UNREACHABLE_CONTROL_URL,
            &["schema", "reset", "--project", "apps"],
        )?;
        assert_refuses(command.args(confirmation), expected)?;
    }
    Ok(())
}

#[test]
fn activation_commands_wait_for_each_environment_and_report_failures() -> anyhow::Result<()> {
    let scratch = tempfile::tempdir()?;
    for scope in ["env", "project"] {
        for (verb, status) in [("activate", "active"), ("deactivate", "inactive")] {
            let mut jobs = vec![json!({"env":"dev","job":"op-first"})];
            let mut input = json!({"project":"apps"});
            let mut answer = json!({"project":"apps","status":status});
            let coordinate = if scope == "project" {
                jobs.push(json!({"env":"prod","job":"op-second"}));
                answer["jobs"] = json!(jobs);
                "apps"
            } else {
                input["env"] = json!("dev");
                answer["env"] = json!("dev");
                answer["job"] = json!("op-first");
                "acme/dev/apps"
            };
            let mut responses = vec![(200, json!({"value":answer}))];
            let mut expected = Vec::new();
            for (index, job) in jobs.iter().enumerate() {
                let state = if verb == "deactivate" && index == 0 {
                    "failed"
                } else {
                    "succeeded"
                };
                expected.push(json!({"env":job["env"],"job":job["job"],"state":state}));
                responses.push((
                    200,
                    json!({"value":{"job":job["job"],"state":state,"log":""}}),
                ));
            }
            let (output, requests) = run(
                scratch.path(),
                &[scope, verb, coordinate],
                "acme",
                responses,
            )?;
            assert_eq!(output.status.success(), verb == "activate");
            if !output.status.success() {
                assert!(std::str::from_utf8(&output.stderr)?.contains("dev"));
            }
            let (start, polls) = requests.split_first().context("activation request")?;
            assert_eq!(start.path, format!("/wamn_control/{scope}/{verb}"));
            assert_eq!(start.value, input);
            let states = serde_json::Deserializer::from_slice(&output.stdout)
                .into_iter::<Value>()
                .collect::<Result<Vec<_>, _>>()?;
            assert_eq!(states, expected);
            assert_eq!(polls.len(), jobs.len());
            for (poll, job) in polls.iter().zip(jobs) {
                assert_eq!(poll.method, "GET");
                assert_eq!(
                    poll.path.parse::<hyper::Uri>()?.path(),
                    "/wamn_control/env/operation_status"
                );
                assert_eq!(
                    poll.value,
                    json!({"project":"apps","env":job["env"],"job":job["job"]})
                );
            }
        }
    }
    Ok(())
}

#[test]
fn job_not_started_refuses_without_polling_completed_jobs() -> anyhow::Result<()> {
    let scratch = tempfile::tempdir()?;
    let refusal = json!({"error":{"code":"job_not_started","detail":{
        "env":["prod"],"completed":[{"env":"dev","job":"op-first"}]
    }}});
    let (output, requests) = run(
        scratch.path(),
        &["project", "deactivate", "apps"],
        "acme",
        vec![
            (200, refusal),
            (200, json!({"value":{"state":"succeeded","log":""}})),
        ],
    )?;
    assert!(!output.status.success());
    assert_eq!(requests.len(), 1);
    assert!(std::str::from_utf8(&output.stderr)?.contains("job_not_started"));
    Ok(())
}

#[test]
fn env_restore_sends_options_and_prints_the_job_result() -> anyhow::Result<()> {
    let scratch = tempfile::tempdir()?;
    for options in [
        &[][..],
        &["--to", "2026-01-01T04:00:00+04:00", "--confirm", "other"][..],
    ] {
        let mut arguments = vec!["env", "restore", "acme/dev", "--project", "apps"];
        arguments.extend_from_slice(options);
        let (output, requests) = run(
            scratch.path(),
            &arguments,
            "acme",
            vec![
                (200, json!({"value":{"job":"op-restore"}})),
                (
                    200,
                    json!({"value":{"job":"op-restore","state":"succeeded","log":"restored"}}),
                ),
            ],
        )?;
        assert!(output.status.success());
        let [start, poll] = requests.as_slice() else {
            anyhow::bail!("expected submission and status")
        };
        assert_eq!(start.path, "/wamn_control/project_env/restore");
        assert_eq!(
            start.value,
            json!({"project":"apps","env":"dev","to":options.get(1),"confirm":options.get(3)})
        );
        assert_eq!(
            poll.path.parse::<hyper::Uri>()?.path(),
            "/wamn_control/env/operation_status"
        );
        assert_eq!(
            poll.value,
            json!({"project":"apps","env":"dev","job":"op-restore"})
        );
        let mut lines = std::str::from_utf8(&output.stdout)?.lines();
        assert_eq!(
            serde_json::from_str::<Value>(lines.next().context("progress")?)?,
            json!({"job":"op-restore","state":"succeeded"})
        );
        assert_eq!(lines.next(), Some("restored"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod registry_access {
    use super::*;
    use base64::engine::general_purpose::STANDARD;
    use http_body_util::{BodyExt as _, Full};
    use hyper::{Response, StatusCode, header, server::conn::http1, service::service_fn};
    use hyper_util::rt::TokioIo;
    use std::cell::Cell;
    use std::fs;

    async fn exercise(root: &Path, args: &[&str], authenticated: bool) -> anyhow::Result<()> {
        // Each build must write this file again before the token request.
        let output = root.join("target/wamn/edge_device/wamn.json");
        let builds = matches!(args[0], "deploy" | "dev");
        if builds && output.exists() {
            fs::remove_file(&output)?;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let url = format!("http://{address}");
        let mut command = if builds {
            command(root, &url, args)?
        } else {
            let mut command = control_command(root, &url);
            command.args(args);
            command
        };
        for name in ["PATH", "WAMN_KCL", "HOME"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .env("WAMN_REGISTRY", "invalid origin")
            .env("WAMN_REGISTRY_AUTH_FILE", root.join("missing"))
            .stderr(Stdio::null());
        let mut child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()?;
        let watch = args.contains(&"--watch");
        let serve = async {
            for pass in 0..=usize::from(watch) {
                let issued = Cell::new(false);
                let reached = Cell::new(false);
                let password = uuid::Uuid::new_v4().to_string();
                let service = service_fn(|request: hyper::Request<hyper::body::Incoming>| async {
                    let path = request.uri().path();
                    let auth = request.headers().get(header::AUTHORIZATION);
                    let mut response = Response::builder();
                    let mut body = bytes::Bytes::new();
                    if path
                        == wamn_cli::component_verbs::route("registry_token.issue")?
                            .path()
                            .unwrap()
                    {
                        assert!(!issued.replace(true));
                        assert_eq!(request.method(), hyper::Method::POST);
                        assert!(
                            auth.is_some_and(
                                |v| v == &format!("Bearer {}", fixture_session("acme"))
                            )
                        );
                        let input: Value = serde_json::from_slice(
                            &request.into_body().collect().await?.to_bytes(),
                        )?;
                        assert_eq!(input[0]["value"], json!({}));
                        assert!(!builds || output.is_file());
                        let mut value = json!({"registry": format!("{address}/org-acme")});
                        if authenticated {
                            value["username"] = "publisher".into();
                            value["password"] = json!(password);
                            value["expires_at"] = "2099-01-01T00:00:00Z".into();
                        }
                        body = serde_json::to_vec(&json!([{"value":value}]))?.into();
                    } else {
                        assert!(issued.get());
                        if path == "/v2/" {
                            assert!(auth.is_none());
                            if authenticated {
                                response = response
                                    .status(StatusCode::UNAUTHORIZED)
                                    .header(header::WWW_AUTHENTICATE, "Basic realm=\"registry\"");
                            }
                        } else {
                            assert!(path.starts_with("/v2/org-acme/wamn/packages/manifests/"));
                            if authenticated {
                                let encoded = STANDARD.encode(format!("publisher:{password}"));
                                assert!(auth.is_some_and(|v| v == &format!("Basic {encoded}")));
                            } else {
                                assert!(auth.is_none());
                            }
                            reached.set(true);
                            response = response.status(StatusCode::FORBIDDEN);
                        }
                    }
                    Ok::<_, anyhow::Error>(response.body(Full::new(body))?)
                });
                while !reached.get() {
                    let (stream, _) = listener.accept().await?;
                    http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(stream), &service)
                        .await?;
                }
                if watch && pass == 0 {
                    fs::remove_file(&output)?;
                    let file = root.join("env.yaml");
                    fs::write(&file, fs::read(&file)?)?;
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            biased;
            result = tokio::time::timeout(Duration::from_secs(60), serve) => result??,
            status = child.wait() => anyhow::bail!("{} exited before reaching the registry ({})", args[0], status?),
        }
        if watch {
            child.kill().await?;
        } else {
            assert!(!child.wait().await?.success());
        }
        Ok(())
    }

    #[tokio::test]
    async fn reads_and_web_use_the_org_registry() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path();
        let web = wamn_release::web_artifact::artifact_output(&root.join("web_fixture"));
        fs::create_dir_all(web.join("dist"))?;
        fs::write(web.join("dist/index.html"), "index")?;
        fs::write(
            web.join("web.json"),
            include_bytes!("../../../test-support/infrastructure/publish/web.json"),
        )?;
        let digest = wamn_digest::bytes_sha256(b"web").to_string();
        exercise(root, &["inspect", "one"], true).await?;
        exercise(root, &["diff", "one", "two"], false).await?;
        exercise(root, &["web", "push", "--package", "web_fixture"], true).await?;
        exercise(
            root,
            &[
                "web",
                "upload",
                "--web",
                &digest,
                "--bucket",
                "s3://fixture",
            ],
            false,
        )
        .await
    }

    #[tokio::test]
    async fn publication_requests_access_after_each_build() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path();
        assert!(
            Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(root)
                .status()?
                .success()
        );
        // Reuse the fixture's empty SQL evidence without building a guest.
        let source = root.join("edge_device");
        let cache = ".wamn/describe/describe.json";
        fs::create_dir_all(source.join(".wamn/describe"))?;
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packages/fixtures/edge_device")
                .join(cache),
            source.join(cache),
        )?;
        fs::write(
            source.join("wamn.k"),
            r#"import manifest
manifest.Package {
    package = {id = "edge_device", version = "1.0.0"}
    custom_operations = {
        "reading.live" = manifest.ScreenTopic("reading.live") {
            topics = ["edge_device.reading.*"]
        }
    }
}
"#,
        )?;
        exercise(root, &["deploy", "edge_device", "--app", "a"], true).await?;
        exercise(root, &["publish", "target/wamn/edge_device"], false).await?;
        exercise(
            root,
            &["dev", "--overlay-root", "edge_device", "--watch"],
            true,
        )
        .await
    }
}
