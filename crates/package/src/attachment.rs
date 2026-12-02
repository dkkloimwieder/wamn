//! Package attachment declarations and their authentication policy.

use crate::canonical_name::CanonicalName;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The attachment auth-policy mode that permits an unauthenticated caller.
const NO_AUTHENTICATION_MODE: &str = "none";
const SIGNATURE_AUTHENTICATION_MODE: &str = "signature";

/// The attachment auth-policy mode that requires a platform access token.
pub const PAT_AUTHENTICATION_MODE: &str = "pat";

/// The attachment auth-policy mode that permits a verified session token.
pub const SESSION_AUTHENTICATION_MODE: &str = "session";

/// The authentication mode sets allowed on authored HTTP routes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RouteAuthModes {
    Pat,
    Session,
    #[default]
    PatAndSession,
}

impl RouteAuthModes {
    fn as_slice(self) -> &'static [&'static str] {
        match self {
            Self::Pat => &[PAT_AUTHENTICATION_MODE],
            Self::Session => &[SESSION_AUTHENTICATION_MODE],
            Self::PatAndSession => &[PAT_AUTHENTICATION_MODE, SESSION_AUTHENTICATION_MODE],
        }
    }

    fn from_modes<'a>(mut modes: impl ExactSizeIterator<Item = Option<&'a str>>) -> Option<Self> {
        match (modes.len(), modes.next().flatten(), modes.next().flatten()) {
            (1, Some(PAT_AUTHENTICATION_MODE), _) => Some(Self::Pat),
            (1, Some(SESSION_AUTHENTICATION_MODE), _) => Some(Self::Session),
            (2, Some(PAT_AUTHENTICATION_MODE), Some(SESSION_AUTHENTICATION_MODE)) => {
                Some(Self::PatAndSession)
            }
            _ => None,
        }
    }
}

impl Serialize for RouteAuthModes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RouteAuthModes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let modes = Vec::<String>::deserialize(deserializer)?;
        Self::from_modes(modes.iter().map(|mode| Some(mode.as_str()))).ok_or_else(|| {
            serde::de::Error::custom(format_args!(
                "routes.auth_modes {modes:?} must be [\"pat\"], [\"session\"] or [\"pat\", \"session\"]"
            ))
        })
    }
}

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
    /// Encode this policy in the release attachment's JSON format.
    pub fn to_value(&self) -> Value {
        let modes = match self {
            Self::None => &[NO_AUTHENTICATION_MODE],
            Self::Pat => RouteAuthModes::Pat.as_slice(),
            Self::Session => RouteAuthModes::Session.as_slice(),
            Self::PatAndSession => RouteAuthModes::PatAndSession.as_slice(),
            Self::Signature { header, credential } => {
                return serde_json::json!({
                    "modes": [SIGNATURE_AUTHENTICATION_MODE],
                    "header": header,
                    "credential": credential,
                });
            }
        };
        serde_json::json!({ "modes": modes })
    }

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

impl From<RouteAuthModes> for AttachmentAuthPolicy {
    fn from(modes: RouteAuthModes) -> Self {
        match modes {
            RouteAuthModes::Pat => Self::Pat,
            RouteAuthModes::Session => Self::Session,
            RouteAuthModes::PatAndSession => Self::PatAndSession,
        }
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
    if matches!(modes.as_slice(), [mode] if mode.as_str() == Some(SIGNATURE_AUTHENTICATION_MODE)) {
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
    if matches!(modes.as_slice(), [mode] if mode.as_str() == Some(NO_AUTHENTICATION_MODE)) {
        return Some(AttachmentAuthPolicy::None);
    }
    RouteAuthModes::from_modes(modes.iter().map(Value::as_str)).map(Into::into)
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

#[cfg(test)]
mod tests {
    use super::{AttachmentAuthPolicy, parse_attachment_auth_policy};
    use serde_json::json;

    #[test]
    fn attachment_auth_policy_accepts_only_supported_shapes() {
        let accepted = [
            (json!({"modes": ["none"]}), Some(AttachmentAuthPolicy::None)),
            (json!({"modes": ["pat"]}), Some(AttachmentAuthPolicy::Pat)),
            (
                json!({"modes": ["session"]}),
                Some(AttachmentAuthPolicy::Session),
            ),
            (
                json!({"modes": ["pat", "session"]}),
                Some(AttachmentAuthPolicy::PatAndSession),
            ),
            (
                json!({"modes": ["signature"], "header": "X-Signature", "credential": "webhook"}),
                Some(AttachmentAuthPolicy::Signature {
                    header: "X-Signature".into(),
                    credential: "webhook".into(),
                }),
            ),
        ];
        let refused = [
            json!(null),
            json!([]),
            json!({}),
            json!({"mode": "pat"}),
            json!({"modes": null}),
            json!({"modes": "pat"}),
            json!({"modes": []}),
            json!({"modes": [null]}),
            json!({"modes": [1]}),
            json!({"modes": [""]}),
            json!({"modes": ["unknown"]}),
            json!({"modes": ["PAT"]}),
            json!({"modes": ["pat", "pat"]}),
            json!({"modes": ["session", "session"]}),
            json!({"modes": ["none", "none"]}),
            json!({"modes": ["none", "pat"]}),
            json!({"modes": ["session", "none"]}),
            json!({"modes": ["session", "pat"]}),
            json!({"modes": ["pat", "unknown"]}),
            json!({"modes": ["pat", "session", "session"]}),
            json!({"modes": ["pat"], "mode": "pat"}),
            json!({"modes": ["pat"], "unknown": true}),
            json!({"modes": ["signature"]}),
            json!({"modes": ["signature"], "header": "", "credential": "webhook"}),
            json!({"modes": ["signature"], "header": "X-Signature", "credential": ""}),
            json!({"modes": ["signature"], "header": null, "credential": "webhook"}),
            json!({"modes": ["signature"], "header": "X-Signature", "credential": 1}),
            json!({"modes": ["signature"], "header": "X-Signature", "credential": "webhook", "extra": true}),
            json!({"modes": ["signature", "pat"], "header": "X-Signature", "credential": "webhook"}),
            json!({"modes": ["session", "signature"], "header": "X-Signature", "credential": "webhook"}),
            json!({"modes": ["none", "signature"], "header": "X-Signature", "credential": "webhook"}),
            json!({"modes": ["signature", "signature"], "header": "X-Signature", "credential": "webhook"}),
        ];
        for (policy, expected) in accepted
            .into_iter()
            .chain(refused.map(|policy| (policy, None)))
        {
            assert_eq!(parse_attachment_auth_policy(&policy), expected, "{policy}");
        }
    }
}
