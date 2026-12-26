use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use nkeys::KeyPair;
use serde_json::json;
use std::{io::Write as _, num::NonZeroU32};
use wamn_identity::nats::{BootstrapKeys, Key, bootstrap, credentials};
pub const SUBJECT: &str = "edge.org-a.edge.plant.scale";
pub fn operator(file: &mut std::fs::File) -> anyhow::Result<wamn_identity::nats::Bootstrap> {
    let issued_at = chrono::Utc::now().timestamp();
    let key = |pair| Key { pair, issued_at };
    let topics = wamn_event::device_topic_filter(
        &"org-a".parse()?,
        &"plant".parse()?,
        &"edge".parse()?,
        &"scale".parse()?,
    );
    let account = KeyPair::new_account();
    let user = KeyPair::new_user();
    let inbox = format!(
        "{}.>",
        wamn_registry::name::nats_user_inbox(&user.public_key())
    );
    // The public platform signer only issues STANDARD users.
    let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ed25519-nkey"}"#);
    let claims = URL_SAFE_NO_PAD.encode(
        json!({
            "iat": issued_at, "iss": account.public_key(), "sub": user.public_key(),
            "nats": {"type": "user", "version": 2, "allowed_connection_types": ["WEBSOCKET"],
                     "pub":{"allow":[topics]},"sub":{"allow":[SUBJECT, inbox]},"resp":{"max":1,"ttl":60_000_000_000_u64},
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
    bootstrap(keys, 1024, NonZeroU32::MIN).map_err(Into::into)
}
