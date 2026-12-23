//! A device continues forwarding frames over HTTPS while NATS reconnects.
#[path = "support/platform.rs"]
mod https;
mod support;

use std::io::Write as _;
use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt as _;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use nkeys::KeyPair;
use serde_json::{Value, json};
use support::{Edge, ROLE, copy_bundle, pseudo_terminal, write_config};
use testcontainers::{
    ImageExt as _,
    core::{CmdWaitFor, ExecCommand},
    runners::AsyncRunner as _,
};
use wamn_identity::nats::{BootstrapKeys, Key, bootstrap, credentials};
use wamn_test_infrastructure::containers::{pinned_image, publish_on_loopback};

fn operator(file: &mut std::fs::File) -> anyhow::Result<String> {
    let issued_at = chrono::Utc::now().timestamp();
    let key = |pair| Key { pair, issued_at };
    let account = KeyPair::new_account();
    let user = KeyPair::new_user();
    // The public platform signer only issues STANDARD users.
    let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ed25519-nkey"}"#);
    let claims = URL_SAFE_NO_PAD.encode(
        json!({
            "iat": issued_at, "iss": account.public_key(), "sub": user.public_key(),
            "nats": {"type": "user", "version": 2, "allowed_connection_types": ["WEBSOCKET"],
                     "subs": -1, "data": -1, "payload": -1}
        })
        .to_string(),
    );
    let signed = format!("{header}.{claims}");
    let signature = URL_SAFE_NO_PAD.encode(account.sign(signed.as_bytes())?);
    file.write_all(credentials(&format!("{signed}.{signature}"), &user)?.as_bytes())?;
    let keys = BootstrapKeys {
        root: key(KeyPair::new_operator()),
        system: key(KeyPair::new_account()),
        platform: key(account),
        runtime_operator: key(KeyPair::new_user()),
    };
    Ok(bootstrap(keys, 1024, NonZeroU32::MIN)?.operator_include)
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn platform_reconnects_while_the_device_forwards_frames() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let private = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let mut creds = tempfile::NamedTempFile::new_in(private.path())?;
    let operator = operator(creds.as_file_mut())?;
    let (ca, server, key) = https::certificates();
    let ca_file = dir.path().join("nats-ca.pem");
    std::fs::write(&ca_file, ca.pem())?;
    let config = format!(
        r#"{operator}
resolver: MEMORY
websocket {{
    port: 8080
    tls {{ cert_file: "/tmp/server.crt", key_file: "/tmp/server.key" }}
}}
"#
    );
    let values: Value =
        serde_saphyr::from_str(include_str!("../../../deploy/charts/platform/values.yaml"))?;
    let image = pinned_image(
        values["nats"]["container"]["image"]["fullImageName"]
            .as_str()
            .unwrap(),
    )?
    .with_entrypoint("/bin/sh");
    // Keep the same published port through both server starts.
    let container = publish_on_loopback(image, 8080)
        .with_copy_to("/tmp/server.crt", server.pem().into_bytes())
        .with_copy_to("/tmp/server.key", key.serialize_pem().into_bytes())
        .with_copy_to("/tmp/server.conf", config.into_bytes())
        .with_cmd(["-ec", "while :; do while [ ! -f /tmp/start ]; do sleep 0.1; done; rm /tmp/start; nats-server -c /tmp/server.conf -P /tmp/pid || exit 1; done"])
        .start().await?;
    let port = container.get_host_port_ipv4(8080).await?;
    let (mut http, _token) = https::Platform::new(dir.path()).await;
    http.start();
    let (mut input, device) = pseudo_terminal();
    let config = format!(
        r#"{}
[platform]
url = "wss://127.0.0.1:{port}"
creds_file = "{}"
ca_file = "{}"
max_reconnect_wait_seconds = 2
"#,
        http.config,
        creds.path().display(),
        ca_file.display()
    );
    let path = write_config(dir.path(), copy_bundle(dir.path()), &device, ROLE, &config);
    let mut edge = Edge::start(&path).await;
    let mut last_success = Value::Null;
    for (label, command, up) in [
        ("away", None, false),
        ("first", Some("touch /tmp/start"), true),
        ("lost", Some("kill -TERM $(cat /tmp/pid)"), false),
        ("back", Some("touch /tmp/start"), true),
    ] {
        if let Some(command) = command {
            container
                .exec(
                    ExecCommand::new(["sh", "-ec", command])
                        .with_cmd_ready_condition(CmdWaitFor::exit_code(0)),
                )
                .await?;
        }
        let status = edge
            .wait_for(|s| {
                s["platform"]["up"] == up && s["platform"]["last_error"].is_string() != up
            })
            .await;
        let state = &status["platform"];
        if up {
            assert!(state["last_success"].is_string());
            assert_ne!(state["last_success"], last_success);
            last_success = state["last_success"].clone();
        } else {
            assert_eq!(state["last_success"], last_success);
        }
        writeln!(input, "{label}")?;
        let call = http.next().await;
        assert!(call.authorized);
        assert_eq!(call.path, "/plant/app/api/counter/create");
        assert_eq!(call.body[0]["label"], label);
        call.accept();
    }
    edge.stop().await;
    Ok(())
}
