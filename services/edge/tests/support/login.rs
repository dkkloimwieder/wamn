use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use nkeys::KeyPair;
use serde_json::{Value, json};
use std::{io::Write as _, num::NonZeroU32};
use wamn_identity::nats::{Bootstrap, BootstrapKeys, Key, bootstrap, credentials};
pub const SUBJECT: &str = "edge.org-a.edge.plant.scale";

pub fn operator(file: &mut std::fs::File) -> anyhow::Result<Bootstrap> {
    let account = KeyPair::new_account();
    write_device(&account, file)?;
    start(KeyPair::new_operator(), account)
}

/// Write the login of the device in an account that has streams, as an environment account has.
/// Give the server configuration and the login of an observer in the same account.
#[allow(dead_code, reason = "only the topic test uses streams")]
pub fn environment(file: &mut std::fs::File) -> anyhow::Result<(String, String)> {
    let root = KeyPair::new_operator();
    let account = KeyPair::new_account();
    write_device(&account, file)?;
    let observer = login(
        &account,
        &KeyPair::new_user(),
        json!({
            "pub": {"allow": [SUBJECT, "$JS.API.>"]},
            "sub": {"allow": ["_INBOX.>", "topic.>"]}
        }),
    )?;
    let id = account.public_key();
    let jwt = sign(
        &root,
        &id,
        &json!({"type": "account", "version": 2, "limits": {
            "conn": -1, "subs": -1, "payload": -1, "data": -1, "leaf": 0, "imports": 0,
            "exports": 0, "consumer": -1, "streams": -1, "disk_storage": -1, "mem_storage": 0}}),
    )?;
    // The platform account of the bootstrap has no streams.
    let entry = format!("  \"{id}\": ");
    let server = start(root, account)?
        .operator_include
        .lines()
        .map(|line| {
            if line.starts_with(&entry) {
                format!("{entry}\"{jwt}\"\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    Ok((server, observer))
}

fn start(root: KeyPair, account: KeyPair) -> anyhow::Result<Bootstrap> {
    let issued_at = chrono::Utc::now().timestamp();
    let key = |pair| Key { pair, issued_at };
    let keys = BootstrapKeys {
        root: key(root),
        system: key(KeyPair::new_account()),
        platform: key(account),
        runtime_operator: key(KeyPair::new_user()),
    };
    bootstrap(keys, 1024, NonZeroU32::MIN).map_err(Into::into)
}

fn write_device(account: &KeyPair, file: &mut std::fs::File) -> anyhow::Result<()> {
    let topics = wamn_event::device_topic_filter(
        &"org-a".parse()?,
        &"plant".parse()?,
        &"edge".parse()?,
        &"scale".parse()?,
    );
    let pair = KeyPair::new_user();
    let inbox = format!(
        "{}.>",
        wamn_registry::name::nats_user_inbox(&pair.public_key())
    );
    let permissions = json!({
        "pub": {"allow": [topics]},
        "sub": {"allow": [SUBJECT, inbox]},
        "resp": {"max": 1, "ttl": 60_000_000_000_u64}
    });
    file.write_all(login(account, &pair, permissions)?.as_bytes())?;
    Ok(())
}

/// Sign a user. The public platform signer only issues STANDARD users.
fn login(account: &KeyPair, pair: &KeyPair, mut user: Value) -> anyhow::Result<String> {
    user["type"] = json!("user");
    user["version"] = json!(2);
    user["allowed_connection_types"] = json!(["WEBSOCKET"]);
    for limit in ["subs", "data", "payload"] {
        user[limit] = json!(-1);
    }
    let jwt = sign(account, &pair.public_key(), &user)?;
    Ok(credentials(&jwt, pair)?.to_string())
}

fn sign(issuer: &KeyPair, subject: &str, nats: &Value) -> anyhow::Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ed25519-nkey"}"#);
    let claims = json!({
        "iat": chrono::Utc::now().timestamp(), "iss": issuer.public_key(), "sub": subject,
        "nats": nats
    });
    let signed = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
    let signature = URL_SAFE_NO_PAD.encode(issuer.sign(signed.as_bytes())?);
    Ok(format!("{signed}.{signature}"))
}
