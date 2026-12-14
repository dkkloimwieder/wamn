//! Org-signed routing coordinates for the public OAuth callback.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use wamn_registry::{EnvName, ProjectId};
use zeroize::Zeroizing;

const RANDOM_BYTES: u32 = 32;

pub(crate) struct StateKey(Zeroizing<[u8; 32]>);

impl std::fmt::Debug for StateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StateKey(..)")
    }
}

pub(crate) struct VerifiedCallback {
    pub(super) payload: String,
    pub(super) project: ProjectId,
    pub(super) env: EnvName,
    pub(super) code: Option<String>,
    pub(super) error: Option<String>,
}

impl StateKey {
    pub(super) fn new(key: Zeroizing<[u8; 32]>) -> Self {
        Self(key)
    }

    fn mac(&self, payload: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::new_from_slice(self.0.as_ref()).expect("HMAC accepts any key length");
        mac.update(payload.as_bytes());
        mac
    }

    pub(crate) fn issue(&self, project: &ProjectId, env: &EnvName) -> (String, String) {
        let random = oauth2::CsrfToken::new_random_len(RANDOM_BYTES);
        let payload = format!("{project}/{env}/{}", random.secret());
        let signature = URL_SAFE_NO_PAD.encode(self.mac(&payload).finalize().into_bytes());
        let signed = format!("{payload}.{signature}");
        (payload, signed)
    }

    pub(crate) fn verify(&self, query: &str) -> Option<VerifiedCallback> {
        let callback = callback_parameters(query)?;
        let mut payload = callback.state?;
        let (message, signature) = payload.split_once('.')?;
        let mut tag = [0; 32];
        let len = URL_SAFE_NO_PAD.decode_slice(signature, &mut tag).ok()?;
        self.mac(message).verify_slice(&tag[..len]).ok()?;
        let mut parts = message.split('/');
        let project = parts.next()?.parse().ok()?;
        let env = parts.next()?.parse().ok()?;
        let mut random = [0; RANDOM_BYTES as usize];
        if URL_SAFE_NO_PAD
            .decode_slice(parts.next()?, &mut random)
            .ok()?
            != random.len()
            || parts.next().is_some()
        {
            return None;
        }
        payload.truncate(message.len());
        Some(VerifiedCallback {
            payload,
            project,
            env,
            code: callback.code,
            error: callback.error,
        })
    }
}

struct Callback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}
fn callback_parameters(query: &str) -> Option<Callback> {
    let mut callback = Callback {
        state: None,
        code: None,
        error: None,
    };
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let field = match key.as_ref() {
            "state" => &mut callback.state,
            "code" => &mut callback.code,
            "error" => &mut callback.error,
            _ => continue,
        };
        if field.replace(value.into_owned()).is_some() {
            return None;
        }
    }
    Some(callback)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_parameters_refuse_duplicates() {
        assert!(callback_parameters("state=a&state=b").is_none());
        assert!(callback_parameters("state=a%2Bb&code=c%26d").is_some());
    }
}
