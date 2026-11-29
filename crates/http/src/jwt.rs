//! RFC 7523 client assertions for host-owned token requests.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{EncodingKey, Header};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::Deserialize;
use wamn_connection_type::http_auth::{JwtAlgorithm, JwtParameters, ScopeSeparator};
use zeroize::Zeroizing;

use super::{ConnectionError, Oauth2Request};

/// Build and sign before dispatch, with a clock supplied by the host.
pub(super) fn request<'a>(
    parameters: &'a JwtParameters,
    material: Option<&str>,
    now: i64,
) -> Result<Oauth2Request<'a>, ConnectionError> {
    use ConnectionError::CredentialUnavailable;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Credential {
        private_key: String,
    }
    let credential: Credential = serde_json::from_str(material.ok_or(CredentialUnavailable)?)
        .map_err(|_| CredentialUnavailable)?;
    let pem = Zeroizing::new(credential.private_key);
    let scope = (!parameters.scopes.is_empty()).then(|| {
        parameters.scopes.join(match parameters.scope_separator {
            ScopeSeparator::Space => " ",
            ScopeSeparator::Comma => ",",
        })
    });
    let algorithm = match parameters.algorithm {
        JwtAlgorithm::RS256 => jsonwebtoken::Algorithm::RS256,
        JwtAlgorithm::PS256 => jsonwebtoken::Algorithm::PS256,
        JwtAlgorithm::ES256 => jsonwebtoken::Algorithm::ES256,
    };
    let mut header = Header::new(algorithm);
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
    let key = match parameters.algorithm {
        JwtAlgorithm::RS256 | JwtAlgorithm::PS256 => EncodingKey::from_rsa_pem(pem.as_bytes()),
        JwtAlgorithm::ES256 => EncodingKey::from_ec_pem(pem.as_bytes()),
    }
    .map_err(|_| CredentialUnavailable)?;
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
