//! The identity issuer's system database login.

use std::{error::Error, fmt};

use sha2::{Digest as _, Sha256};
use wamn_registry::name::{SYSTEM_DATABASE, credential_login};
use wamn_role::{IDENTITY_ISSUER_ROLE, LoginName};

/// The issuer fails the HTTPS issuer rules.
#[derive(Debug)]
pub struct InvalidIssuer {
    source: Option<url::ParseError>,
}

impl fmt::Display for InvalidIssuer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.source {
            Some(source) => fmt::Display::fmt(source, formatter),
            None => formatter.write_str("invalid HTTPS issuer"),
        }
    }
}

impl Error for InvalidIssuer {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_ref().map(|source| source as _)
    }
}

/// Derive the system database login for an HTTPS issuer.
///
/// # Errors
///
/// Returns an error if the issuer fails the HTTPS issuer rules.
pub fn identity_issuer_login(issuer: &str) -> Result<LoginName, InvalidIssuer> {
    validate_identity_issuer(issuer)?;
    let mut digest = Sha256::new();
    for field in [
        "wamn.identity-issuer.identity.v0.1",
        "issuer",
        issuer,
        "database",
        SYSTEM_DATABASE,
    ] {
        let length = u64::try_from(field.len()).expect("issuer login field length fits in u64");
        digest.update(length.to_be_bytes());
        digest.update(field.as_bytes());
    }
    Ok(credential_login(
        IDENTITY_ISSUER_ROLE,
        &hex::encode(digest.finalize())[..40],
    ))
}

fn validate_identity_issuer(issuer: &str) -> Result<(), InvalidIssuer> {
    let parsed = url::Url::parse(issuer).map_err(|source| InvalidIssuer {
        source: Some(source),
    })?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || issuer.chars().any(char::is_whitespace)
    {
        return Err(InvalidIssuer { source: None });
    }
    Ok(())
}
