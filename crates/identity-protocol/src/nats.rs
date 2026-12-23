//! Request and response bodies and routes for NATS signing.

use serde::{Deserialize, Serialize};
use wamn_registry::{EnvName, OrgId, ProjectId};

/// Account provisioning and resolver publication route.
pub const ENSURE_ACCOUNT_PATH: &str = "/nats/accounts";
/// Control requests publication of committed NATS revocations for an environment.
pub const REFRESH_ACCOUNT_PATH: &str = "/nats/accounts/refresh";
/// Control signs or revokes a device within its own org.
pub const SIGN_DEVICE_PATH: &str = "/nats/devices/sign";
pub const REVOKE_DEVICE_PATH: &str = "/nats/devices/revoke";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignDevice {
    pub env: EnvName,
    pub project: ProjectId,
    pub device: String,
    pub public_key: String,
    /// Unix seconds, matching the service token expiry.
    pub expires_at: i64,
}

impl std::fmt::Debug for SignDevice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SignDevice").finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeDevice {
    pub env: EnvName,
    pub project: ProjectId,
    pub device: String,
}

#[derive(Serialize, Deserialize)]
pub struct SignedDevice {
    pub jwt: String,
}

impl std::fmt::Debug for SignedDevice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SignedDevice")
            .finish_non_exhaustive()
    }
}

/// User JWT signing route.
pub const SIGN_USER_PATH: &str = "/nats/users";
/// Scheduler JWT signing route for a host pod.
pub const SIGN_HOST_USER_PATH: &str = "/nats/host-user";

/// Ensure one environment account with a disk reservation for its project count.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnsureAccount {
    pub org: OrgId,
    pub env: EnvName,
    /// A zero count retains the account with no project allocation.
    pub project_count: u32,
}

/// Publish committed revocations of recorded NATS user keys for an environment and its projects.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshAccount {
    pub env: EnvName,
}

/// The environment account that the NATS resolver accepted.
#[derive(Debug, Serialize, Deserialize)]
pub struct Account {
    pub public_key: String,
}

/// Select the permissions identity grants to the user's public key.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum UserPurpose {
    Workflow,
    WorkflowNative,
    Cdc { project: ProjectId },
    Recovery { project: ProjectId },
    StreamAdmin,
    HostData,
}

/// Shared environment users and the purpose names in their Kubernetes Secret names.
pub const ENV_USERS: [(&str, UserPurpose); 3] = [
    ("data", UserPurpose::HostData),
    ("workflow", UserPurpose::Workflow),
    ("workflow-native", UserPurpose::WorkflowNative),
];

/// Sign a NATS user for the authenticated workload scope. The caller retains the seed.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignUser {
    pub org: OrgId,
    pub env: EnvName,
    pub purpose: UserPurpose,
    pub public_key: String,
}

/// The identity server refused a NATS user request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserRefusal {
    Scope,
    AccountMissing,
}

impl std::fmt::Display for UserRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Scope => "identity refused the NATS user scope",
            Self::AccountMissing => "identity has no NATS environment account",
        })
    }
}

impl std::error::Error for UserRefusal {}

/// Sign a scheduler user for the pod identified by its service account token.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignHostUser {
    pub public_key: String,
}

/// The signed user JWT and the inbox prefix the client must use.
#[derive(Serialize, Deserialize)]
pub struct SignedUser {
    pub jwt: String,
    pub inbox_prefix: String,
}

impl std::fmt::Debug for SignedUser {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SignedUser").finish_non_exhaustive()
    }
}
