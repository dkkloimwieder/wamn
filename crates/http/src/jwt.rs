//! RFC 7523 client assertions for host-owned token requests.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::Deserialize;
use wamn_connection_type::http_auth::{JwtAlgorithm, JwtParameters, ScopeSeparator};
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

    let key = encoding_key(
        &parameters.algorithm,
        material.ok_or(CredentialUnavailable)?,
    )?;
    let scope = (!parameters.scopes.is_empty()).then(|| {
        parameters.scopes.join(match parameters.scope_separator {
            ScopeSeparator::Space => " ",
            ScopeSeparator::Comma => ",",
        })
    });
    let mut header = Header::new(signing_algorithm(&parameters.algorithm));
    header.kid = Some(parameters.key_id.clone());
    let random = SystemRandom::new();
    // A fresh 256-bit identifier keeps assertions distinct even within one second.
    let mut nonce = [0_u8; 32];
    random.fill(&mut nonce).map_err(|_| CredentialUnavailable)?;
    let mut claims = serde_json::json!({
        "iss": parameters.client_id, "aud": parameters.token_url,
        "iat": now, "exp": now.checked_add(300).ok_or(CredentialUnavailable)?,
        "jti": URL_SAFE_NO_PAD.encode(nonce),
    });
    if let Some(scope) = &scope {
        claims["scope"] = scope.clone().into();
    }
    let assertion =
        jsonwebtoken::encode(&header, &claims, &key).map_err(|_| CredentialUnavailable)?;
    Oauth2Request::assertion(
        &parameters.client_id,
        &parameters.token_url,
        parameters.token_authority.as_deref(),
        scope,
        assertion,
    )
    .map_err(|_| CredentialUnavailable)
}

#[cfg(test)]
pub(super) mod tests;
