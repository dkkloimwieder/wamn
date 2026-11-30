//! Package attachment declarations and their authentication policy.

use crate::canonical_name::CanonicalName;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The attachment auth-policy mode that permits an unauthenticated caller.
const NO_AUTHENTICATION_MODE: &str = "none";

/// The attachment auth-policy mode that requires a platform access token.
pub const PAT_AUTHENTICATION_MODE: &str = "pat";

/// The attachment auth-policy mode that permits a verified session token.
pub const SESSION_AUTHENTICATION_MODE: &str = "session";

/// The admitted authentication modes for one release attachment.
///
/// This parsed view is not a second wire representation. The manifest retains
/// the original JSON, including the canonical order of a combined modes list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentAuthPolicy {
    None,
    Pat,
    Session,
    PatAndSession,
    Signature {
        header: Box<str>,
        credential: Box<str>,
    },
}

impl AttachmentAuthPolicy {
    /// Whether this policy admits a request without a caller principal.
    pub fn has_no_caller(&self) -> bool {
        matches!(self, Self::None | Self::Signature { .. })
    }

    /// Whether this attachment admits a platform access token.
    pub fn allows_pat(&self) -> bool {
        matches!(self, Self::Pat | Self::PatAndSession)
    }

    /// Whether this attachment admits a verified session token.
    pub fn allows_session(&self) -> bool {
        matches!(self, Self::Session | Self::PatAndSession)
    }
}

/// Parse the exact attachment authentication policy.
///
/// The only shapes are `{"modes":["none"]}`, `{"modes":["pat"]}`,
/// `{"modes":["session"]}`, `{"modes":["pat","session"]}`, and
/// `{"modes":["signature"],"header":"…","credential":"…"}`. Unknown
/// fields, scalar modes, duplicates, and other list orders are refused.
pub fn parse_attachment_auth_policy(policy: &Value) -> Option<AttachmentAuthPolicy> {
    let object = policy.as_object()?;
    let modes = object.get("modes")?.as_array()?;
    if matches!(modes.as_slice(), [mode] if mode.as_str() == Some("signature")) {
        if object.len() != 3 {
            return None;
        }
        let header = object.get("header")?.as_str()?;
        let credential = object.get("credential")?.as_str()?;
        return (!header.is_empty() && !credential.is_empty()).then(|| {
            AttachmentAuthPolicy::Signature {
                header: header.into(),
                credential: credential.into(),
            }
        });
    }
    if object.len() != 1 {
        return None;
    }
    match modes.as_slice() {
        [mode] => match mode.as_str()? {
            NO_AUTHENTICATION_MODE => Some(AttachmentAuthPolicy::None),
            PAT_AUTHENTICATION_MODE => Some(AttachmentAuthPolicy::Pat),
            SESSION_AUTHENTICATION_MODE => Some(AttachmentAuthPolicy::Session),
            _ => None,
        },
        [pat, session]
            if pat.as_str() == Some(PAT_AUTHENTICATION_MODE)
                && session.as_str() == Some(SESSION_AUTHENTICATION_MODE) =>
        {
            Some(AttachmentAuthPolicy::PatAndSession)
        }
        _ => None,
    }
}

/// Stable refusal literal for malformed or unsupported attachment auth policy.
pub const INVALID_ATTACHMENT_AUTH_POLICY_REFUSAL: &str = "invalid-attachment-auth-policy";

/// One HTTP attachment in the package's compiled deploy section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ServingAttachment {
    pub package_id: crate::PackageName,
    pub component: CanonicalName,
    pub operation: CanonicalName,
    pub definition_hash: wamn_digest::Digest,
    pub definition: Value,
    pub auth_policy: Value,
    /// The exact authority token when the attachment calls a registered operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_operation: Option<crate::registered_operation::RegisteredOperation>,
}
