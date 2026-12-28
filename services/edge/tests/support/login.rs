use nkeys::KeyPair;
use std::{collections::BTreeMap, io::Write as _, num::NonZeroU32};
use wamn_identity::nats::{
    Bootstrap, BootstrapKeys, ConnectionType, Key, Limits, Permissions, SubjectPermission, User,
    bootstrap, credentials, device_user, sign_user,
};
pub const SUBJECT: &str = "edge.org-a.edge.plant.scale";

/// Write the login of the device in the platform account. A caller can use that account too.
pub fn operator(file: &mut std::fs::File) -> anyhow::Result<Bootstrap> {
    let account = KeyPair::new_account();
    write_device(&account, file, "scale")?;
    start(account)
}

/// The environment account of the device and the server configuration that trusts it.
#[allow(dead_code, reason = "only the topic test uses streams")]
pub struct Environment {
    pub operator_include: String,
    pub account: String,
    pub account_jwt: String,
    /// The login of an observer in the same account.
    pub observer: String,
}

/// Write logins for two devices in one environment account with streams.
#[allow(dead_code, reason = "only the topic test uses streams")]
pub fn environment(
    file: &mut std::fs::File,
    other: &mut std::fs::File,
) -> anyhow::Result<Environment> {
    let key = KeyPair::new_account();
    write_device(&key, file, "scale")?;
    write_device(&key, other, "meter")?;
    let account = key.public_key();
    let issued_at = chrono::Utc::now().timestamp();
    let Bootstrap {
        operator_include,
        authority,
        ..
    } = start(KeyPair::new_account())?;
    let unlimited = Limits {
        conn: -1,
        consumer: -1,
        subs: -1,
        payload: -1,
        streams: -1,
        disk_storage: -1,
    };
    let account_jwt = authority.env_account(
        &"org-a".parse()?,
        &"edge".parse()?,
        &account,
        issued_at,
        unlimited,
        &BTreeMap::new(),
    )?;
    let pair = KeyPair::new_user();
    let allow = |subjects: [&str; 2]| SubjectPermission {
        allow: subjects.map(str::to_owned).into(),
        deny: vec![],
    };
    let observer = User {
        public_key: &pair.public_key(),
        name: "observer",
        permissions: &Permissions {
            pub_: allow([SUBJECT, "$JS.API.>"]),
            sub: allow(["_INBOX.>", "topic.>"]),
            resp: None,
        },
        expires_at: None,
    };
    let jwt = sign_user(ConnectionType::WebSocket, &key, &observer, issued_at)?;
    Ok(Environment {
        operator_include,
        account,
        account_jwt,
        observer: credentials(&jwt, &pair)?.to_string(),
    })
}

fn start(platform: KeyPair) -> anyhow::Result<Bootstrap> {
    let issued_at = chrono::Utc::now().timestamp();
    let key = |pair| Key { pair, issued_at };
    let keys = BootstrapKeys {
        root: key(KeyPair::new_operator()),
        system: key(KeyPair::new_account()),
        platform: key(platform),
        runtime_operator: key(KeyPair::new_user()),
    };
    bootstrap(keys, 1024, NonZeroU32::MIN).map_err(Into::into)
}

fn write_device(account: &KeyPair, file: &mut std::fs::File, device: &str) -> anyhow::Result<()> {
    let pair = KeyPair::new_user();
    let issued_at = chrono::Utc::now().timestamp();
    let jwt = device_user(
        account,
        (
            &"org-a".parse()?,
            &"plant".parse()?,
            &"edge".parse()?,
            &device.parse()?,
        ),
        &pair.public_key(),
        (issued_at, issued_at + 3600),
    )?;
    file.write_all(credentials(&jwt, &pair)?.as_bytes())?;
    Ok(())
}
