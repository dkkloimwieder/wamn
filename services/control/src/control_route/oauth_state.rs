//! Routing coordinates and a random value for a single authorization.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use wamn_registry::{EnvName, ProjectId};

const RANDOM_BYTES: u32 = 32;

pub(super) fn issue(project: &ProjectId, env: &EnvName) -> String {
    let random = oauth2::CsrfToken::new_random_len(RANDOM_BYTES);
    format!("{project}/{env}/{}", random.secret())
}

pub(super) fn target(state: &str) -> Option<(ProjectId, EnvName)> {
    let (project, rest) = state.split_once('/')?;
    let (env, random) = rest.split_once('/')?;
    let mut bytes = [0; RANDOM_BYTES as usize];
    if URL_SAFE_NO_PAD.decode_slice(random, &mut bytes).ok()? != bytes.len() {
        return None;
    }
    Some((project.parse().ok()?, env.parse().ok()?))
}
