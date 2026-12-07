//! Identity request and response bodies shared by native adapters.

use crate::PrincipalId;
use serde::{Deserialize, Serialize};

pub const PASSWORD_ENROLL_PATH: &str = "/password/enroll";
pub const PASSWORD_SESSION_PATH: &str = "/password/session";
pub const PASSWORD_RECOVER_PATH: &str = "/password/recover";
pub const PASSWORD_RESET_PATH: &str = "/password/reset";
pub const PASSWORD_RENEW_PATH: &str = "/password/renew";
pub const PASSWORD_LOGOUT_PATH: &str = "/password/logout";
pub const PASSWORD_LOGOUT_ALL_PATH: &str = "/password/logout-all";
pub const SESSION_COOKIE: &str = "__Host-wamn-session";
pub const RENEWAL_COOKIE: &str = "__Host-wamn-renewal";

/// The response body for a password session through web. Credentials travel in cookies.
#[derive(Debug, Deserialize, Serialize)]
pub struct BrowserSessionResponse {
    pub sub: PrincipalId,
    pub expires_at: u64,
    pub login_expires_at: u64,
}

/// The request body for renewal and logout through web.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserRenewal<'a> {
    pub aud: &'a str,
}

/// The session credentials and deadlines that identity returns on login or renewal.
#[derive(Deserialize, Serialize)]
pub struct SessionResponse<S = String> {
    pub sub: PrincipalId,
    pub access_token: S,
    pub token_type: S,
    pub expires_at: i64,
    pub renewal_token: S,
    pub login_expires_at: i64,
}

impl<S> std::fmt::Debug for SessionResponse<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionResponse").finish_non_exhaustive()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PatResponse<S = String> {
    pub token: S,
    pub token_prefix: crate::pat_prefix::PatPrefix,
    pub principal_id: PrincipalId,
    pub created_at: S,
    pub expires_at: S,
}
impl<S> std::fmt::Debug for PatResponse<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PatResponse").finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrincipalRequest {
    pub principal_id: PrincipalId,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserRequest<S = String> {
    pub email: S,
    pub display_name: S,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserResponse {
    pub principal_id: PrincipalId,
    pub enrolled: bool,
}

/// Refusal codes shared by the identity service and its clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum IdentityRefusalCode {
    #[serde(rename = "user_not_found")]
    UserNotFound,
    #[serde(rename = "user_in_another_org")]
    UserInAnotherOrg,
    #[serde(rename = "nats_limits_conflict")]
    NatsLimitsConflict,
}

/// An identity refusal. User creation returns a reason as text.
#[derive(Debug, Deserialize, Serialize)]
pub struct RefusalBody<E = IdentityRefusalCode> {
    pub error: E,
}
