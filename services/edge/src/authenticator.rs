//! Protected edge routes refuse requests pending the edge identity design.

use wamn_app::ingress::{
    AuthRejection, AuthenticatedCaller, AuthenticationRequest, RouteAuthenticator,
    signature_unauthorized, unauthorized,
};

/// The device does not admit callers to protected HTTP routes.
#[derive(Debug)]
pub struct EdgeAuthenticator;

#[async_trait::async_trait]
impl RouteAuthenticator for EdgeAuthenticator {
    async fn inactive(&self, _target: &wamn_registry::ProjectEnvKey) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn authenticate(
        &self,
        request: AuthenticationRequest<'_>,
    ) -> Result<Option<AuthenticatedCaller>, AuthRejection> {
        Err(match request.policy {
            wamn_package::AttachmentAuthPolicy::Signature { .. } => signature_unauthorized(),
            _ => unauthorized(),
        })
    }
}
