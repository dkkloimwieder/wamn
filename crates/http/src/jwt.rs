//! RFC 7523 JWT assertions for host-owned token requests.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::Deserialize;
use wamn_connection_type::http_auth::{
    JwtAlgorithm, JwtBearerParameters, JwtParameters, ScopeSeparator,
};
use zeroize::Zeroizing;

use super::{ConnectionError, Oauth2Request};

fn signing_algorithm(algorithm: &JwtAlgorithm) -> Algorithm {
    match algorithm {
        JwtAlgorithm::RS256 => Algorithm::RS256,
        JwtAlgorithm::PS256 => Algorithm::PS256,
        JwtAlgorithm::ES256 => Algorithm::ES256,
    }
}

fn encoding_key(algorithm: &JwtAlgorithm, material: &str) -> Result<EncodingKey, ConnectionError> {
    use ConnectionError::CredentialUnavailable;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Credential {
        private_key: String,
    }
    let credential: Credential = crate::authentication::parse(material)?;
    let pem = Zeroizing::new(credential.private_key);
    match algorithm {
        JwtAlgorithm::ES256 => EncodingKey::from_ec_pem(pem.as_bytes()),
        JwtAlgorithm::PS256 | JwtAlgorithm::RS256 => EncodingKey::from_rsa_pem(pem.as_bytes()),
    }
    .map_err(|_| CredentialUnavailable)
}

pub(super) fn validate_credential(
    algorithm: &JwtAlgorithm,
    material: &str,
) -> Result<(), ConnectionError> {
    let key = encoding_key(algorithm, material)?;
    // The signer can refuse a key after the PEM parser accepts it.
    jsonwebtoken::crypto::sign(b"", &key, signing_algorithm(algorithm))
        .map(drop)
        .map_err(|_| ConnectionError::CredentialUnavailable)
}

/// Build and sign before dispatch, with a clock supplied by the host.
pub(super) fn request<'a>(
    parameters: &'a JwtParameters,
    material: Option<&str>,
    now: i64,
) -> Result<Oauth2Request<'a>, ConnectionError> {
    use ConnectionError::CredentialUnavailable;

    let scope = scope(&parameters.scopes, &parameters.scope_separator);
    let assertion = sign(
        &parameters.algorithm,
        &parameters.key_id,
        material,
        Claims {
            iss: &parameters.client_id,
            aud: &parameters.token_url,
            iat: now,
            scope: scope.as_deref(),
            sub: None,
        },
    )?;
    Oauth2Request::assertion(
        &parameters.client_id,
        &parameters.token_url,
        parameters.token_authority.as_deref(),
        scope,
        assertion,
    )
    .map_err(|_| CredentialUnavailable)
}

pub(super) fn bearer<'a>(
    parameters: &'a JwtBearerParameters,
    material: Option<&str>,
    now: i64,
) -> Result<Oauth2Request<'a>, ConnectionError> {
    let assertion = sign(
        &parameters.algorithm,
        &parameters.key_id,
        material,
        Claims {
            iss: &parameters.issuer,
            aud: &parameters.token_url,
            iat: now,
            scope: scope(&parameters.scopes, &parameters.scope_separator).as_deref(),
            sub: parameters.subject.as_deref(),
        },
    )?;
    Oauth2Request::bearer(parameters, assertion)
}

fn scope(scopes: &[String], separator: &ScopeSeparator) -> Option<String> {
    (!scopes.is_empty()).then(|| {
        scopes.join(match separator {
            ScopeSeparator::Space => " ",
            ScopeSeparator::Comma => ",",
        })
    })
}

#[derive(serde::Serialize)]
struct Claims<'a> {
    iss: &'a str,
    aud: &'a str,
    iat: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sub: Option<&'a str>,
}

fn sign(
    algorithm: &JwtAlgorithm,
    key_id: &str,
    material: Option<&str>,
    claims: Claims<'_>,
) -> Result<String, ConnectionError> {
    use ConnectionError::CredentialUnavailable;
    #[derive(serde::Serialize)]
    struct Assertion<'a> {
        #[serde(flatten)]
        claims: Claims<'a>,
        exp: i64,
        jti: String,
    }
    let key = encoding_key(algorithm, material.ok_or(CredentialUnavailable)?)?;
    let mut header = Header::new(signing_algorithm(algorithm));
    header.kid = Some(key_id.to_owned());
    let mut nonce = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| CredentialUnavailable)?;
    let assertion = Assertion {
        exp: claims.iat.checked_add(300).ok_or(CredentialUnavailable)?,
        jti: URL_SAFE_NO_PAD.encode(nonce),
        claims,
    };
    jsonwebtoken::encode(&header, &assertion, &key).map_err(|_| CredentialUnavailable)
}

#[cfg(test)]
pub(super) mod tests;
