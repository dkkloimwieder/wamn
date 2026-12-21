//! Google service account credentials for HTTP connections.

use crate::http_auth::{JwtAlgorithm, JwtBearerParameters, ScopeSeparator};
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct KeyFile {
    #[serde(rename = "type")]
    account_type: String,
    client_email: String,
    token_uri: String,
    private_key_id: String,
    private_key: SecretString,
}

#[derive(Serialize)]
struct Credential<'a> {
    private_key: &'a str,
}

/// Separate the public JWT parameters from the write-only credential.
pub fn service_account(
    bytes: &[u8],
    scopes: Vec<String>,
) -> Result<(JwtBearerParameters, SecretString), serde_json::Error> {
    use serde::de::Error as _;
    let file: KeyFile = serde_json::from_slice(bytes)
        .map_err(|_| serde_json::Error::custom("invalid Google service account key file"))?;
    if file.account_type != "service_account" {
        return Err(serde_json::Error::custom(
            "expected a Google service account",
        ));
    }
    let token_authority = url::Url::parse(&file.token_uri)
        .ok()
        .filter(|url| url.scheme() == "https")
        .and_then(|url| {
            Some(format!(
                "{}:{}",
                url.host_str()?,
                url.port_or_known_default()?
            ))
        })
        .ok_or_else(|| serde_json::Error::custom("expected an HTTPS token_uri with a host"))?;
    let credential = serde_json::to_string(&Credential {
        private_key: file.private_key.expose_secret(),
    })?;
    Ok((
        JwtBearerParameters {
            issuer: file.client_email,
            token_url: file.token_uri,
            key_id: file.private_key_id,
            algorithm: JwtAlgorithm::RS256,
            scopes,
            subject: None,
            token_authority: Some(token_authority),
            scope_separator: ScopeSeparator::default(),
        },
        credential.into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn imports_only_service_accounts_and_redacts_key() {
        let key =
            rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)
                .unwrap()
                .serialize_pem();
        let mut file = json!({"type":"service_account","client_email":"service@example.org","token_uri":"https://example.org/token","private_key_id":"id","private_key":key,"project_id":"extra"});
        let result =
            service_account(&serde_json::to_vec(&file).unwrap(), vec!["read".into()]).unwrap();
        assert!(!format!("{result:?}").contains("PRIVATE KEY"));
        let (parameters, credential) = result;
        assert_eq!(
            parameters.token_authority.as_deref(),
            Some("example.org:443")
        );
        assert_eq!(parameters.scopes, ["read"]);
        let value: Value = serde_json::from_str(credential.expose_secret()).unwrap();
        assert!(value["private_key"].eq(&key));
        for uri in ["http://example.org/token", "https://"] {
            file["token_uri"] = uri.into();
            assert!(service_account(&serde_json::to_vec(&file).unwrap(), vec![]).is_err());
        }
        file["token_uri"] = parameters.token_url.into();
        file["type"] = "authorized_user".into();
        assert!(service_account(&serde_json::to_vec(&file).unwrap(), vec![]).is_err());
        file["type"] = "service_account".into();
        file.as_object_mut().unwrap().remove("private_key");
        assert!(service_account(&serde_json::to_vec(&file).unwrap(), vec![]).is_err());
        assert!(service_account(b"{", vec![]).is_err());
    }
}
