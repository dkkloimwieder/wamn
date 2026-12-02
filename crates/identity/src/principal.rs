//! First-party principal records and input validation.

use wamn_identity_protocol::PrincipalId;

use wamn_authentication::identity_error::{IdentityError, IdentityErrorType, IdentityRefusal};

/// Maximum accepted principal-subject length.
pub const MAX_SUBJECT_LEN: usize = 254;

/// Maximum accepted display-name length.
pub const MAX_DISPLAY_NAME_LEN: usize = 200;

/// The ID of a stored first-party principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal(pub(super) PrincipalId);

impl Principal {
    /// Return the opaque principal ID.
    pub fn id(&self) -> &PrincipalId {
        &self.0
    }
}

/// An authenticated principal produced only by an admitted presenter.
///
/// It has no public constructor and deliberately implements no deserialization
/// trait. Transport adapters therefore cannot turn a request field directly
/// into trusted invocation context.
///
/// ```compile_fail
/// use wamn_identity::principal::AuthenticatedPrincipal;
/// let forged = AuthenticatedPrincipal { principal: todo!() };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedPrincipal {
    principal: Principal,
}

impl AuthenticatedPrincipal {
    pub(super) fn admitted(principal: Principal) -> Self {
        Self { principal }
    }

    /// Return the verified principal record.
    pub fn principal(&self) -> &Principal {
        &self.principal
    }
}

pub fn canonical_subject(value: &str) -> Result<String, IdentityError> {
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty()
        || value.len() > MAX_SUBJECT_LEN
        || !value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || (index > 0 && matches!(byte, b'.' | b'_' | b'@' | b'+' | b'-'))
        })
    {
        return Err(IdentityError::new(
            IdentityErrorType::InvalidInput,
            "principal subject must be a lowercase identity token of at most 254 bytes",
        ));
    }
    Ok(value)
}

pub fn require_email(value: &str) -> Result<String, IdentityError> {
    wamn_principal::require_email(value).map_err(|error| {
        IdentityError::refused(
            IdentityErrorType::InvalidInput,
            IdentityRefusal::Invalid(error.field()),
            error.to_string(),
        )
    })
}

pub fn require_display_name(value: &str) -> Result<String, IdentityError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_DISPLAY_NAME_LEN {
        return Err(IdentityError::refused(
            IdentityErrorType::InvalidInput,
            IdentityRefusal::Invalid("display_name"),
            "display name must contain 1 to 200 bytes",
        ));
    }
    Ok(value.to_owned())
}

/// Refuse the email and display name of a user that the identity rules
/// refuse, before a caller asks identity to create the user.
pub fn require_user_contact(email: &str, display_name: &str) -> Result<(), IdentityError> {
    require_email(email)?;
    require_display_name(display_name)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_are_canonical_and_refuse_invalid_values() {
        assert_eq!(
            canonical_subject("  USER@example.com ").unwrap(),
            "user@example.com"
        );
        for invalid in ["", "two words", "/root", "-leading"] {
            assert!(
                canonical_subject(invalid).is_err(),
                "accepted subject {invalid:?}"
            );
        }
    }
}
