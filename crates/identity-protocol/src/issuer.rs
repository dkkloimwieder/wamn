//! Identity issuer paths and the system database login.

use std::{error::Error, fmt};

use wamn_role::{IDENTITY_ISSUER_LOGIN, LoginName};

/// The endpoint that serves the issuer's public keys.
pub const JWKS_PATH: &str = "/.well-known/jwks.json";

/// The issuer's CA bundle mounted in platform services.
pub const IDENTITY_CA_PATH: &str = "/etc/identity-ca/ca.crt";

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

/// Return the system database login after checking the HTTPS issuer.
///
/// # Errors
///
/// Returns an error if the issuer fails the HTTPS issuer rules.
pub fn identity_issuer_login(issuer: &str) -> Result<LoginName, InvalidIssuer> {
    validate_identity_issuer(issuer)?;
    Ok(IDENTITY_ISSUER_LOGIN
        .parse()
        .expect("the configured issuer login is valid"))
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
