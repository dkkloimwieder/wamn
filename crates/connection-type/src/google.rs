//! Google service account credentials for HTTP and GCS connections.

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

/// The Google account of a GCS connection: the host's own, or the client's with its credential.
#[derive(Clone, Copy)]
pub enum GcsLogin<T> {
    Host,
    Client(T),
}

impl<T> std::fmt::Debug for GcsLogin<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Host => "Host",
            Self::Client(_) => "Client",
        })
    }
}

impl<T> GcsLogin<T> {
    /// Select the account from the authentication type. There is no fallback to the host's account.
    pub fn parse(auth: &str, credential: Option<T>) -> Result<Self, &'static str> {
        match (auth, credential) {
            ("none", None) => Ok(Self::Host),
            ("google_service_account", Some(value)) => Ok(Self::Client(value)),
            ("none", Some(_)) => Err("unexpected GCS credential"),
            ("google_service_account", None) => Err("missing GCS credential"),
            _ => Err("unsupported GCS authentication"),
        }
    }
}

/// The only fields passed to the GCS client.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceAccountCredential {
    pub client_email: String,
    pub private_key_id: String,
    pub private_key: SecretString,
}

impl ServiceAccountCredential {
    /// Write exactly the three fields as JSON.
    pub fn to_secret(&self) -> SecretString {
        let fields = std::collections::BTreeMap::from([
            ("client_email", self.client_email.as_str()),
            ("private_key_id", self.private_key_id.as_str()),
            ("private_key", self.private_key.expose_secret()),
        ]);
        serde_json::to_string(&fields)
            .expect("string fields serialize")
            .into()
    }
}

/// Import a Google key file as the credential of a GCS connection.
pub fn gcs_service_account(bytes: &[u8]) -> Result<ServiceAccountCredential, serde_json::Error> {
    let (file, _) = read_key(bytes)?;
    Ok(ServiceAccountCredential {
        client_email: file.client_email,
        private_key_id: file.private_key_id,
        private_key: file.private_key,
    })
}

/// Read a service account key file and the authority of its token URL.
fn read_key(bytes: &[u8]) -> Result<(KeyFile, String), serde_json::Error> {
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
    Ok((file, token_authority))
}

/// Separate the public JWT parameters from the write-only credential.
pub fn service_account(
    bytes: &[u8],
    scopes: Vec<String>,
) -> Result<(JwtBearerParameters, SecretString), serde_json::Error> {
    let (file, token_authority) = read_key(bytes)?;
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
    fn only_none_permits_a_missing_gcs_credential_id() {
        assert!(matches!(
            GcsLogin::<u64>::parse("none", None),
            Ok(GcsLogin::Host)
        ));
        for auth in ["google_service_account", "custom"] {
            assert!(GcsLogin::<u64>::parse(auth, None).is_err());
        }
    }

    #[test]
    fn gcs_import_keeps_only_the_signing_fields() {
        let key =
            rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)
                .unwrap()
                .serialize_pem();
        let mut file = json!({"type":"service_account","client_email":"service@example.org","token_uri":"https://example.org/token","private_key_id":"id","private_key":key,"project_id":"extra"});
        let credential = gcs_service_account(&serde_json::to_vec(&file).unwrap()).unwrap();
        assert!(!format!("{credential:?}").contains("PRIVATE KEY"));
        let stored: Value = serde_json::from_str(credential.to_secret().expose_secret()).unwrap();
        assert!(stored.eq(
            &json!({"client_email":"service@example.org","private_key_id":"id","private_key":key})
        ));
        file = stored;
        file["extra"] = true.into();
        assert!(serde_json::from_value::<ServiceAccountCredential>(file).is_err());
    }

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
