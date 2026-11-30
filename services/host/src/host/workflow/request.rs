//! Deliver the exact native Request path on the application workload.

use std::{sync::LazyLock, time::Duration};

use http_body_util::{BodyExt as _, LengthLimitError, Limited};
use hyper::{Method, Request, Response, StatusCode, header};
use serde_json::json;
use tokio::time::Instant;
use wamn_app::ingress::{self, Header, RoutePolicy};
use wamn_app::native_routes::PERMISSION_DENIED;
use wamn_engine::ingress::IngressRouting;
use wamn_http::native_routes::error_response as error;
use wamn_package::canonical_name::CanonicalName;
use wasmtime_wasi_http::WasiBody;

use super::{Refusal, RequestCall, Workflow};

const DEADLINE: Duration = Duration::from_secs(30);
const MAX_BODY_BYTES: usize = 1024 * 1024;
static ATTACHMENT: LazyLock<CanonicalName> = LazyLock::new(|| {
    "wamn-workflow-request-http"
        .parse()
        .expect("fixed attachment id")
});
static POLICY: LazyLock<serde_json::Value> = LazyLock::new(|| json!({"modes": ["pat", "session"]}));

impl Workflow {
    pub(in crate::host) async fn http(
        &self,
        routing: &IngressRouting,
        workload: &str,
        prefix: &str,
        request: Request<WasiBody>,
    ) -> Response<WasiBody> {
        let deadline = Instant::now() + DEADLINE;
        tokio::time::timeout_at(deadline, async {
            if request.method() != Method::POST {
                return error(
                    StatusCode::METHOD_NOT_ALLOWED.as_u16(),
                    "method-not-allowed",
                );
            }
            let Ok(state) = self.workload(workload) else {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE.as_u16(),
                    "workflow-unavailable",
                );
            };
            let (parts, body) = request.into_parts();
            let Some(path) = parts
                .uri
                .path()
                .strip_prefix(prefix)
                .filter(|path| path.starts_with('/'))
            else {
                return error(StatusCode::NOT_FOUND.as_u16(), "workflow-not-found");
            };
            let headers = parts
                .headers
                .get_all(header::AUTHORIZATION)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .map(|value| Header {
                    name: header::AUTHORIZATION.to_string(),
                    value: value.to_owned(),
                })
                .collect::<Vec<_>>();
            let caller = match routing
                .authenticate_policy(
                    &state.project_key,
                    &ATTACHMENT,
                    RoutePolicy { policy: &POLICY },
                    &headers,
                    &[],
                )
                .await
            {
                Ok(Some(caller)) => caller,
                result => {
                    let rejection = result.err().unwrap_or_else(ingress::unauthorized);
                    return error(rejection.status, &rejection.code);
                }
            };
            let bytes = match Limited::new(body, MAX_BODY_BYTES).collect().await {
                Ok(body) => body.to_bytes(),
                Err(failure) if failure.is::<LengthLimitError>() => {
                    return error(StatusCode::PAYLOAD_TOO_LARGE.as_u16(), "body-too-large");
                }
                Err(_) => return error(StatusCode::BAD_REQUEST.as_u16(), "invalid-body"),
            };
            let Ok(input) = serde_json::from_slice(&bytes) else {
                return error(StatusCode::BAD_REQUEST.as_u16(), "malformed-json");
            };
            match self
                .call(RequestCall {
                    workload,
                    path,
                    caller: &caller,
                    input,
                    deadline,
                })
                .await
            {
                Ok(Some(response))
                    if (200..=599).contains(&response.status)
                        && serde_json::from_str::<serde::de::IgnoredAny>(&response.body_json)
                            .is_ok() =>
                {
                    wamn_http::native_routes::response(response.status, response.body_json)
                }
                Ok(None) => error(StatusCode::NOT_FOUND.as_u16(), "workflow-not-found"),
                Err(Refusal::ActiveRoleRequired) => {
                    error(StatusCode::FORBIDDEN.as_u16(), "active_role_required")
                }
                Err(Refusal::PermissionDenied) => {
                    error(StatusCode::FORBIDDEN.as_u16(), PERMISSION_DENIED)
                }
                Err(Refusal::DeadlineElapsed) => {
                    error(StatusCode::GATEWAY_TIMEOUT.as_u16(), "deadline-elapsed")
                }
                Ok(Some(_)) | Err(_) => error(
                    StatusCode::SERVICE_UNAVAILABLE.as_u16(),
                    "workflow-unavailable",
                ),
            }
        })
        .await
        .unwrap_or_else(|_| error(StatusCode::GATEWAY_TIMEOUT.as_u16(), "deadline-elapsed"))
    }
}
