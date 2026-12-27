//! NATS operator bootstrap and account-scoped signing in the identity authority.

mod claims;
mod monitor;

use std::{collections::BTreeMap, error, fmt, num::NonZeroU32};

use nkeys::KeyPair;
use serde::{Deserialize, Serialize};
use wamn_registry::{DeviceName, EnvName, OrgId, ProjectId, name};
use zeroize::Zeroizing;

use crate::session_token;

pub(crate) use claims::{AccountRevision, account_revision};
pub use claims::{
    ConnectionType, Permissions, ResponsePermission, SubjectPermission, credentials,
    is_user_public_key,
};
pub(crate) use monitor::check_shrink;

/// Context about a failed NATS identity operation.
#[derive(Debug)]
pub struct Error {
    context: &'static str,
    source: Option<Box<dyn error::Error + Send + Sync>>,
}

impl Error {
    pub fn new(context: &'static str, source: impl error::Error + Send + Sync + 'static) -> Self {
        Self {
            context,
            source: Some(Box::new(source)),
        }
    }

    fn invalid_user_key() -> Self {
        Self {
            context: "invalid NATS user public key",
            source: None,
        }
    }

    pub(crate) fn scope_refused() -> Self {
        Self::new("authorize NATS workload scope", ScopeRefusal)
    }

    /// Whether the authenticated workload cannot use the requested scope.
    pub fn is_scope_refused(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| source.is::<ScopeRefusal>())
    }

    pub(crate) fn limit_refused(reason: &'static str) -> Self {
        Self::new("apply NATS environment limits", LimitRefusal(reason))
    }

    /// Whether the environment limits conflict with current use or platform capacity.
    pub fn is_limit_refused(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| source.is::<LimitRefusal>())
    }

    /// Whether the client supplied an invalid NATS user public key.
    pub fn is_invalid_user_key(&self) -> bool {
        self.source.is_none()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.context)
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &dyn error::Error)
    }
}

/// Output needed to start the resolver and its platform clients.
pub struct Bootstrap {
    pub operator_include: String,
    pub runtime_operator_creds: Zeroizing<String>,
    pub system_creds: Zeroizing<String>,
    pub system_inbox: String,
    pub authority: Authority,
}

impl fmt::Debug for Bootstrap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Bootstrap").finish_non_exhaustive()
    }
}

/// The operator root signs environment accounts. The platform account signs
/// host scheduler users.
pub struct Authority {
    operator_root: KeyPair,
    platform: KeyPair,
    file_store_bytes: i64,
    nats_members: NonZeroU32,
}

/// Desired per-env limits read from the registry.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct EnvLimits {
    pub connections: i64,
    pub consumers: i64,
    pub subscriptions: i64,
    pub payload_bytes: i64,
    pub streams_per_project: i64,
    pub disk_bytes_per_project: i64,
}

/// The adjustable limits in a signed NATS account revision.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Limits {
    pub conn: i64,
    pub consumer: i64,
    pub subs: i64,
    pub payload: i64,
    pub streams: i64,
    pub disk_storage: i64,
}

impl Limits {
    pub(crate) fn max(self, other: Self) -> Self {
        Self {
            conn: self.conn.max(other.conn),
            consumer: self.consumer.max(other.consumer),
            subs: self.subs.max(other.subs),
            payload: self.payload.max(other.payload),
            streams: self.streams.max(other.streams),
            disk_storage: self.disk_storage.max(other.disk_storage),
        }
    }

    pub(crate) fn exceeds(self, other: Self) -> bool {
        self.conn > other.conn
            || self.consumer > other.consumer
            || self.subs > other.subs
            || self.payload > other.payload
            || self.streams > other.streams
            || self.disk_storage > other.disk_storage
    }
}

pub(crate) fn env_limits(
    limits: &EnvLimits,
    project_count: i32,
    nats_members: NonZeroU32,
) -> Result<Limits, Error> {
    let scale = |limit: i64| {
        limit
            .checked_mul(i64::from(project_count))
            .ok_or_else(|| Error::limit_refused("project allocations exceed the NATS claim range"))
    };
    Ok(Limits {
        conn: limits.connections,
        consumer: limits.consumers,
        subs: limits.subscriptions,
        payload: limits.payload_bytes,
        streams: scale(limits.streams_per_project)?,
        disk_storage: replicated_disk_bytes(scale(limits.disk_bytes_per_project)?, nats_members)
            .ok_or_else(|| Error::limit_refused("project allocations exceed the NATS claim range"))?,
    })
}

pub(crate) fn replicated_disk_bytes(bytes: i64, nats_members: NonZeroU32) -> Option<i64> {
    bytes.checked_mul(i64::from(nats_members.get()))
}

pub(crate) fn per_member_disk_bytes(bytes: i64, nats_members: NonZeroU32) -> i64 {
    let bytes = bytes.max(0);
    let members = i64::from(nats_members.get());
    bytes / members + i64::from(bytes % members != 0)
}

impl fmt::Debug for Authority {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Authority").finish_non_exhaustive()
    }
}

/// The subject used to push account claims to the NATS full resolver.
pub const UPDATE_SUBJECT: &str = "$SYS.REQ.CLAIMS.UPDATE";
/// Subject pattern for reading account JWTs from the full resolver.
pub const LOOKUP_SUBJECT: &str = "$SYS.REQ.ACCOUNT.*.CLAIMS.LOOKUP";
/// Read an environment's current connection and subscription counts.
pub const STATZ_SUBJECT: &str = "$SYS.REQ.ACCOUNT.*.STATZ";
/// Read an environment's current streams and their usage.
pub const JSZ_SUBJECT: &str = "$SYS.REQ.ACCOUNT.*.JSZ";

/// The NATS members that must reply to a resolver or monitoring request.
#[derive(Debug, Clone, Copy)]
pub enum Replies {
    One,
    All,
}

/// Inbox prefix for the platform runtime operator.
pub const RUNTIME_OPERATOR_INBOX: &str = "_INBOX_wasmcloud-operator";

#[derive(Debug)]
struct ScopeRefusal;

impl fmt::Display for ScopeRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("requested workload scope is inactive or does not match")
    }
}

impl error::Error for ScopeRefusal {}

#[derive(Debug)]
struct LimitRefusal(&'static str);

impl fmt::Display for LimitRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl error::Error for LimitRefusal {}

pub struct Key {
    pub pair: KeyPair,
    pub issued_at: i64,
}

impl fmt::Debug for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Key").finish_non_exhaustive()
    }
}

/// Platform keys loaded together before producing credentials.
#[derive(Debug)]
pub struct BootstrapKeys {
    pub root: Key,
    pub system: Key,
    pub platform: Key,
    pub runtime_operator: Key,
}

/// Sign the platform credentials with the keys loaded by the caller.
pub fn bootstrap(
    keys: BootstrapKeys,
    file_store_bytes: i64,
    nats_members: NonZeroU32,
) -> Result<Bootstrap, Error> {
    if file_store_bytes <= 0 {
        return Err(Error::limit_refused(
            "the NATS file store size must be positive",
        ));
    }
    let BootstrapKeys {
        root,
        system,
        platform,
        runtime_operator,
    } = keys;
    let system_id = system.pair.public_key();
    let platform_id = platform.pair.public_key();
    let operator_jwt = claims::operator(&root.pair, &system_id, root.issued_at)?;
    let system_jwt = claims::account(
        &root.pair,
        &system_id,
        "SYS",
        system.issued_at,
        claims::PLATFORM_LIMITS,
        &BTreeMap::new(),
    )?;
    let platform_jwt = claims::account(
        &root.pair,
        &platform_id,
        "PLATFORM",
        platform.issued_at,
        claims::PLATFORM_LIMITS,
        &BTreeMap::new(),
    )?;
    let operator_include = format!(
        "operator: \"{operator_jwt}\"\nsystem_account: \"{system_id}\"\nresolver_preload: {{\n  \"{system_id}\": \"{system_jwt}\"\n  \"{platform_id}\": \"{platform_jwt}\"\n}}\n"
    );

    let resolver_user = KeyPair::new_user();
    let resolver_user_id = resolver_user.public_key();
    let system_inbox = format!("_INBOX_wamn-identity-resolver.{resolver_user_id}");
    let issued_at = session_token::unix_seconds()
        .map_err(|source| Error::new("read NATS signing time", source))?;
    let jwt = claims::user(
        ConnectionType::Standard,
        &system.pair,
        &resolver_user_id,
        "wamn-identity-resolver",
        (issued_at, None),
        &permissions(
            [UPDATE_SUBJECT, LOOKUP_SUBJECT, STATZ_SUBJECT, JSZ_SUBJECT],
            [format!("{system_inbox}.>")],
        ),
    )?;
    let system_creds = claims::credentials(&jwt, &resolver_user)?;
    let jwt = claims::user(
        ConnectionType::Standard,
        &platform.pair,
        &runtime_operator.pair.public_key(),
        "wasmcloud-operator",
        (runtime_operator.issued_at, None),
        &permissions(
            ["runtime.host.>"],
            [
                "runtime.operator.heartbeat.>".to_owned(),
                format!("{RUNTIME_OPERATOR_INBOX}.>"),
            ],
        ),
    )?;
    let runtime_operator_creds = claims::credentials(&jwt, &runtime_operator.pair)?;

    Ok(Bootstrap {
        operator_include,
        runtime_operator_creds,
        system_creds,
        system_inbox,
        authority: Authority {
            operator_root: root.pair,
            platform: platform.pair,
            file_store_bytes,
            nats_members,
        },
    })
}

impl Authority {
    /// The configured number of NATS members.
    pub fn nats_members(&self) -> NonZeroU32 {
        self.nats_members
    }

    pub(crate) fn file_store_bytes(&self) -> i64 {
        self.file_store_bytes
    }

    /// Sign the current revision of an environment account.
    pub fn env_account(
        &self,
        org: &OrgId,
        env: &EnvName,
        public_key: &str,
        issued_at: i64,
        limits: Limits,
        revocations: &BTreeMap<String, i64>,
    ) -> Result<String, Error> {
        claims::account(
            &self.operator_root,
            public_key,
            &name::env_nats_account(org, env),
            issued_at,
            limits,
            revocations,
        )
    }

    /// Issue a scoped JWT for a host connection to PLATFORM.
    pub fn platform_user(&self, user: &User<'_>) -> Result<String, Error> {
        let issued_at = session_token::unix_seconds()
            .map_err(|source| Error::new("read NATS signing time", source))?;
        sign_user(ConnectionType::Standard, &self.platform, user, issued_at)
    }
}
/// A user public key and the permissions derived by identity.
#[derive(Debug)]
pub struct User<'a> {
    pub public_key: &'a str,
    pub name: &'a str,
    pub permissions: &'a Permissions,
    pub expires_at: Option<i64>,
}

/// Sign a user of an account with the permissions that the caller gives.
pub fn sign_user(
    connection: ConnectionType,
    account: &KeyPair,
    user: &User<'_>,
    issued_at: i64,
) -> Result<String, Error> {
    claims::user(
        connection,
        account,
        user.public_key,
        user.name,
        (issued_at, user.expires_at),
        user.permissions,
    )
}

/// Sign the login of an edge device in its environment account.
///
/// The device receives its calls, answers each call once and publishes topic messages under its
/// own name.
pub fn device_user(
    account: &KeyPair,
    (org, project, env, device): (&OrgId, &ProjectId, &EnvName, &DeviceName),
    public_key: &str,
    (issued_at, expires_at): (i64, i64),
) -> Result<String, Error> {
    let permissions = Permissions {
        resp: Some(ResponsePermission {
            max: 1,
            ttl: 60_000_000_000,
        }),
        ..permissions(
            [&wamn_event::device_topic_filter(org, project, env, device)],
            [
                name::edge_device_subject(org, project, env, device.as_str()),
                format!("{}.>", name::nats_user_inbox(public_key)),
            ],
        )
    };
    let user = User {
        public_key,
        name: device.as_str(),
        permissions: &permissions,
        expires_at: Some(expires_at),
    };
    sign_user(ConnectionType::WebSocket, account, &user, issued_at)
}

fn permissions<const P: usize, const S: usize>(
    publish: [&str; P],
    subscribe: [String; S],
) -> Permissions {
    Permissions {
        pub_: SubjectPermission {
            allow: publish.map(str::to_owned).into(),
            deny: Vec::new(),
        },
        sub: SubjectPermission {
            allow: subscribe.into(),
            deny: Vec::new(),
        },
        resp: None,
    }
}
