//! NATS v2 JWT and credentials encoding.

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use data_encoding::BASE32_NOPAD;
use nkeys::{KeyPair, KeyPairType};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha512_256};
use zeroize::Zeroizing;

use super::{Error, Limits};

const HEADER: &[u8] = br#"{"typ":"JWT","alg":"ed25519-nkey"}"#;
const UNLIMITED: i64 = -1;

#[derive(Serialize)]
struct Claims<'a, T> {
    #[serde(flatten)]
    common: Common<'a>,
    nats: T,
}

#[derive(Serialize)]
struct Common<'a> {
    #[serde(skip_serializing_if = "String::is_empty")]
    jti: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    exp: Option<i64>,
    iat: i64,
    iss: &'a str,
    name: &'a str,
    sub: &'a str,
}

#[derive(Serialize)]
struct Operator<'a> {
    #[serde(rename = "type")]
    claim_type: &'static str,
    version: u8,
    system_account: &'a str,
}

#[derive(Serialize)]
struct Account<'a> {
    #[serde(rename = "type")]
    claim_type: &'static str,
    version: u8,
    limits: AccountLimits,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    revocations: &'a BTreeMap<String, i64>,
}

#[derive(Serialize)]
struct AccountLimits {
    #[serde(flatten)]
    adjustable: Limits,
    data: i64,
    leaf: i64,
    imports: i64,
    exports: i64,
    disallow_bearer: bool,
    mem_storage: i64,
}

pub(super) const PLATFORM_LIMITS: Limits = Limits {
    conn: UNLIMITED,
    subs: UNLIMITED,
    payload: UNLIMITED,
    consumer: 0,
    streams: 0,
    disk_storage: 0,
};

#[derive(Deserialize)]
pub(crate) struct AccountRevision {
    pub iat: i64,
    nats: RevisionClaims,
}

impl AccountRevision {
    pub(crate) fn revocations(&self) -> &BTreeMap<String, i64> {
        &self.nats.revocations
    }

    pub(crate) fn limits(&self) -> Limits {
        self.nats.limits
    }
}

#[derive(Deserialize)]
struct RevisionClaims {
    limits: Limits,
    #[serde(default)]
    revocations: BTreeMap<String, i64>,
}

pub(crate) fn account_revision(jwt: &[u8]) -> Result<Option<AccountRevision>, Error> {
    if jwt.is_empty() {
        return Ok(None);
    }
    let mut parts = jwt.splitn(3, |&byte| byte == b'.');
    let (Some(_), Some(payload), Some(_)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(Error::new(
            "decode NATS resolver account JWT",
            std::io::Error::other("expected a compact JWT"),
        ));
    };
    // The full resolver has already validated the signature before storing the JWT.
    let decoded = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|source| Error::new("decode NATS resolver account JWT payload", source))?;
    serde_json::from_slice(&decoded)
        .map(Some)
        .map_err(|source| Error::new("decode NATS resolver account claims", source))
}

#[derive(Serialize)]
struct User<'a> {
    allowed_connection_types: [ConnectionType; 1],
    #[serde(rename = "type")]
    claim_type: &'static str,
    version: u8,
    subs: i64,
    data: i64,
    payload: i64,
    #[serde(flatten)]
    permissions: &'a Permissions,
}

/// Subjects a user may publish or subscribe to, as specified by NATS.
#[derive(Debug, Serialize)]
pub struct SubjectPermission {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
}

/// Permission to publish to a reply subject on a received request.
#[derive(Debug, Serialize)]
pub struct ResponsePermission {
    /// Maximum replies per received request.
    pub max: u32,
    /// Reply window in nanoseconds, the Go duration used by NATS.
    pub ttl: u64,
}

/// The publish, subscribe and response permissions of a NATS user.
#[derive(Debug, Serialize)]
pub struct Permissions {
    #[serde(rename = "pub")]
    pub pub_: SubjectPermission,
    pub sub: SubjectPermission,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resp: Option<ResponsePermission>,
}

pub(super) fn operator(
    root: &KeyPair,
    system_account: &str,
    issued_at: i64,
) -> Result<String, Error> {
    encode(
        root,
        &root.public_key(),
        "wamn",
        (issued_at, None),
        Operator {
            claim_type: "operator",
            version: 2,
            system_account,
        },
    )
}

pub(super) fn account(
    issuer: &KeyPair,
    subject: &str,
    name: &str,
    issued_at: i64,
    limits: Limits,
    revocations: &BTreeMap<String, i64>,
) -> Result<String, Error> {
    encode(
        issuer,
        subject,
        name,
        (issued_at, None),
        Account {
            claim_type: "account",
            version: 2,
            limits: AccountLimits {
                adjustable: limits,
                data: UNLIMITED,
                leaf: 0,
                imports: 0,
                exports: 0,
                disallow_bearer: true,
                mem_storage: 0,
            },
            revocations,
        },
    )
}

/// The NATS listener that accepts a login.
#[derive(Debug, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ConnectionType {
    Standard,
    WebSocket,
}

pub(super) fn user(
    connection: ConnectionType,
    issuer: &KeyPair,
    subject: &str,
    name: &str,
    validity: (i64, Option<i64>),
    permissions: &Permissions,
) -> Result<String, Error> {
    if !is_user_public_key(subject) {
        return Err(Error::invalid_user_key());
    }
    encode(
        issuer,
        subject,
        name,
        validity,
        User {
            claim_type: "user",
            allowed_connection_types: [connection],
            version: 2,
            subs: UNLIMITED,
            data: UNLIMITED,
            payload: UNLIMITED,
            permissions,
        },
    )
}

/// Check that a caller provided the canonical public NKey of a NATS user.
pub fn is_user_public_key(subject: &str) -> bool {
    KeyPair::from_public_key(subject)
        .is_ok_and(|key| key.key_pair_type() == KeyPairType::User && key.public_key() == subject)
}

/// Encode a signed user JWT and its local key as a NATS credentials file.
pub fn credentials(jwt: &str, key: &KeyPair) -> Result<Zeroizing<String>, Error> {
    let seed = Zeroizing::new(
        key.seed()
            .map_err(|source| Error::new("encode NATS seed", source))?,
    );
    Ok(Zeroizing::new(format!(
        "-----BEGIN NATS USER JWT-----\n{jwt}\n------END NATS USER JWT------\n\n         ************************* IMPORTANT *************************\n         NKEY Seed printed below can be used to sign and prove identity.\n         NKEYs are sensitive and should be treated as secrets.\n\n         -----BEGIN USER NKEY SEED-----\n{}\n------END USER NKEY SEED------\n\n         *************************************************************\n",
        seed.as_str()
    )))
}

fn encode<T: Serialize>(
    key: &KeyPair,
    subject: &str,
    name: &str,
    (issued_at, exp): (i64, Option<i64>),
    nats: T,
) -> Result<String, Error> {
    let issuer = key.public_key();
    let mut common = Common {
        jti: String::new(),
        exp,
        iat: issued_at,
        iss: &issuer,
        name,
        sub: subject,
    };
    // The Go reference hashes ClaimsData, with the empty jti omitted.
    let hash_input = serde_json::to_vec(&common)
        .map_err(|source| Error::new("encode NATS common claims", source))?;
    common.jti = BASE32_NOPAD.encode(&Sha512_256::digest(hash_input));
    let claims = serde_json::to_vec(&Claims { common, nats })
        .map_err(|source| Error::new("encode NATS claims", source))?;
    let mut token = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(HEADER),
        URL_SAFE_NO_PAD.encode(claims)
    );
    let signature = key
        .sign(token.as_bytes())
        .map_err(|source| Error::new("sign NATS claims", source))?;
    token.push('.');
    URL_SAFE_NO_PAD.encode_string(signature, &mut token);
    Ok(token)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;
    use crate::nats::{EnvLimits, env_limits, per_member_disk_bytes};

    #[test]
    fn account_claim_scales_replicated_disk_without_scaling_the_per_member_reservation() {
        let op = KeyPair::new_operator();
        let account = KeyPair::new_account().public_key();
        let configured = EnvLimits {
            connections: 52,
            consumers: 1400,
            subscriptions: 8000,
            payload_bytes: 512 * 1024,
            streams_per_project: 3,
            disk_bytes_per_project: 512 * 1024 * 1024,
        };
        let project_count = 3;
        let disk_per_member = configured.disk_bytes_per_project * i64::from(project_count);
        for count in [1, 3] {
            let nats_members = NonZeroU32::new(count).unwrap();
            let limits = env_limits(&configured, project_count, nats_members).unwrap();
            let jwt = super::account(&op, &account, "env", 1, limits, &BTreeMap::new()).unwrap();
            let revision = account_revision(jwt.as_bytes()).unwrap().unwrap();
            let payload = jwt.split('.').nth(1).unwrap();
            let claims: serde_json::Value =
                serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
            assert_eq!(claims["nats"]["limits"]["data"], UNLIMITED);
            assert_eq!(
                revision.limits(),
                Limits {
                    conn: configured.connections,
                    consumer: configured.consumers,
                    subs: configured.subscriptions,
                    payload: configured.payload_bytes,
                    streams: configured.streams_per_project * i64::from(project_count),
                    disk_storage: disk_per_member * i64::from(count),
                }
            );
            assert_eq!(per_member_disk_bytes(limits.disk_storage, nats_members), disk_per_member);
        }
    }
}
