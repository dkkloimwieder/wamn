//! The edge authenticator refuses requests to protected HTTP routes.

use wamn_app::ingress::{
    AuthRejection, AuthenticatedCaller, AuthenticationRequest, RouteAuthenticator,
    SignatureFailure, SignatureObservation, signature_unauthorized, unauthorized,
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
        observed: &mut SignatureObservation,
    ) -> Result<Option<AuthenticatedCaller>, AuthRejection> {
        Err(match request.policy {
            wamn_package::AttachmentAuthPolicy::Signature { .. } => {
                observed.failure = Some(SignatureFailure::UnboundConnection);
                signature_unauthorized()
            }
            _ => unauthorized(),
        })
    }
}
