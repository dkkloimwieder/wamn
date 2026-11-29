//! Validation for first-party user email addresses.

use crate::ParseIdentityError;

/// Accept the same email form as the database's principal email constraint.
/// Trim the address and fold it to lowercase, including Unicode letters.
pub fn require_email(value: &str) -> Result<String, ParseIdentityError> {
    let value = value.trim().to_lowercase();
    let Some((local, domain)) = value.split_once('@') else {
        return Err(invalid_email());
    };
    if value.len() > 254
        || local.is_empty()
        || domain.is_empty()
        || value.contains(char::is_whitespace)
        || domain.contains('@')
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return Err(invalid_email());
    }
    Ok(value)
}

fn invalid_email() -> ParseIdentityError {
    ParseIdentityError::new(
        "email",
        "email must be a local part, an @, and a dotted domain, in at most 254 bytes",
    )
}

#[cfg(test)]
mod tests {
    use super::require_email;

    #[test]
    fn a_user_email_folds_to_one_lowercase_address() {
        assert_eq!(
            require_email("  Case.User@Example.Test ").unwrap(),
            "case.user@example.test"
        );
        assert_eq!(
            require_email("CASE.USER@EXAMPLE.TEST").unwrap(),
            require_email("case.user@example.test").unwrap()
        );
        for invalid in [
            "",
            "no-at-sign",
            "no@domaindot",
            "two words@example.test",
            "@example.test",
            "user@",
            "one@two@example.test",
        ] {
            assert!(
                require_email(invalid).is_err(),
                "accepted email {invalid:?}"
            );
        }
    }
}
