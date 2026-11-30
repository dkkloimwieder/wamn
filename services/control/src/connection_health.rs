//! Candidate health without changes to connection facts or credentials.

use std::sync::Arc;

use wamn_http::transport::HttpTransport;
use wamn_registry::integration_code::IntegrationCode;

/// Checks a candidate connection with the process HTTP transport.
pub struct ConnectionHealth {
    transport: Arc<HttpTransport>,
}

impl std::fmt::Debug for ConnectionHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionHealth").finish_non_exhaustive()
    }
}

impl ConnectionHealth {
    pub fn new(transport: Arc<HttpTransport>) -> Self {
        Self { transport }
    }

    /// Link candidate values and return only non-secret health diagnostics.
    pub async fn probe(
        &self,
        integration_type: &IntegrationCode,
        runtime: &str,
        parameters: &serde_json::Value,
        auth_type: &str,
        credential: Option<&str>,
    ) -> Result<(), String> {
        match runtime {
            "host" => match integration_type.as_str() {
                "http" => wamn_http::health(&self.transport, parameters, auth_type, credential)
                    .await
                    .map_err(|status| match status {
                        Some(status) => status.to_string(),
                        None => "HTTP health failed".to_owned(),
                    }),
                "gcs" | "s3" => wamn_storage::client::health(
                    integration_type,
                    parameters,
                    credential,
                    wamn_app::MAX_HOST_CALL_DURATION,
                    wamn_http::permits_cloud_address,
                )
                .await
                .map_err(|_| "storage health failed".to_owned()),
                _ => Err("integration health unavailable".into()),
            },
            _ => Err("integration health unavailable".into()),
        }
    }
}
