//! The forwarder sends each stored sample to a platform route over HTTPS.
//! It authenticates with the device PAT.
//!
//! Every attempt reads its samples from the store, so a retry never comes from
//! memory, and a restart continues where the store says. The forward sends
//! one sample per request, as the request element `{"request_id": sample_key, "value":
//! body}`, and writes the sample key into the configured `key_field` too, so
//! the platform's idempotency makes a repeated forward harmless.
//!
//! - A request element with a value deletes the sample and its claim.
//! - A 5xx, 408, or 429 status counts toward the attempt limit even if reading
//!   the body fails. A 200 response without the sample's request element also
//!   counts. At the limit, the forward stores a refusal and sends the next sample.
//! - A timeout or connection error alone records the last error and schedules
//!   a retry.
//! - A 401 or 403 status signals a credential failure. The sample stays pending.
//!   The forward counts each credential failure and logs the first. After
//!   `credential_bound` failures in a row, it stops until the edge restarts.
//! - A 404 or 405 status stops the forward until the edge restarts. Credential
//!   and route failures record the last error and leave the sample's count alone.
//! - A request element error or another 4xx status refuses the sample with
//!   the platform's reason. An operator resolves the refusal.

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper::StatusCode;
use hyper::header::{AUTHORIZATION, CONTENT_TYPE};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use wamn_http_client::{self as http_transport, Protocols, Schemes};

use crate::config::ForwardConfig;
use crate::samples::{Sample, SampleStore};

/// The longest wait for one request and its answer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest buffered answer to a request for one sample.
const ANSWER_BYTES: usize = 1024 * 1024;
/// The first wait after an attempt that did not reach the platform.
const FIRST_BACKOFF: Duration = Duration::from_secs(5);
/// The longest wait between attempts.
const LAST_BACKOFF: Duration = Duration::from_mins(15);
/// The samples that one pass reads from the store.
const PASS_SIZE: u32 = 16;
/// The limit on retryable replies for a sample.
pub(super) const SAMPLE_ATTEMPT_LIMIT: u32 = 20;
/// The most bytes of a platform answer that a refusal keeps.
const REASON_BYTES: usize = 1024;

/// A running forward.
#[derive(Debug)]
pub struct Forward {
    task: JoinHandle<()>,
    credential_failures: Arc<AtomicU64>,
    sending_stopped: Arc<AtomicBool>,
}

impl Forward {
    /// The credential failure count and forwarding stop flag for the status socket.
    pub(crate) fn status_counters(&self) -> (Arc<AtomicU64>, Arc<AtomicBool>) {
        (
            Arc::clone(&self.credential_failures),
            Arc::clone(&self.sending_stopped),
        )
    }

    /// Wait for the forward to end.
    pub async fn join(self) {
        if let Err(error) = self.task.await {
            tracing::warn!(%error, "the forward failed");
        }
    }
}

/// What the platform did with one sample.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Accepted,
    Refused(String),
    RetryableResponse(String),
    Unreachable(String),
    Credential(String),
    Route(StatusCode),
}

/// How a pass over the pending samples ended.
#[derive(Debug, PartialEq, Eq)]
enum Pass {
    /// No sample is pending.
    Done,
    /// The platform or the store could not be reached.
    Unreachable,
    /// The platform did not accept the PAT.
    Credential,
    /// The platform refused the route or method.
    Route(StatusCode),
}

/// The client and the request parts of every forward.
struct Forwarder {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    url: hyper::Uri,
    authorization: String,
    key_field: Option<String>,
    credential_bound: u32,
}

/// Make sure of `config`, read the PAT, and forward the samples of `samples` until
/// `stopped` turns true.
pub fn start(
    config: &ForwardConfig,
    samples: SampleStore,
    stopped: watch::Receiver<bool>,
) -> anyhow::Result<Forward> {
    let url: hyper::Uri = config.url.parse().context("parse the forward url")?;
    anyhow::ensure!(
        url.scheme_str() == Some("https"),
        "the forward url {} is not https",
        config.url
    );
    let forwarder = Forwarder {
        client: Client::builder(TokioExecutor::new()).build(connector(config)?),
        url,
        authorization: format!("Bearer {}", read_token(&config.token_file)?),
        key_field: config.key_field.clone(),
        credential_bound: config.credential_bound.get(),
    };
    let credential_failures = Arc::new(AtomicU64::new(0));
    let sending_stopped = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn(run(
        forwarder,
        samples,
        Arc::clone(&credential_failures),
        Arc::clone(&sending_stopped),
        stopped,
    ));
    Ok(Forward {
        task,
        credential_failures,
        sending_stopped,
    })
}

/// Read the PAT, and refuse a file that anyone but its owner can read.
#[expect(
    clippy::verbose_bit_mask,
    reason = "a mode reads as octal permission bits"
)]
fn read_token(path: &std::path::Path) -> anyhow::Result<String> {
    let mode = std::fs::metadata(path)
        .with_context(|| format!("read the token file {}", path.display()))?
        .permissions()
        .mode();
    anyhow::ensure!(
        mode & 0o077 == 0,
        "the token file {} has mode {:o}; only its owner may read it (mode 0600)",
        path.display(),
        mode & 0o777
    );
    let token = std::fs::read_to_string(path)
        .with_context(|| format!("read the token file {}", path.display()))?;
    let token = token.trim();
    anyhow::ensure!(
        !token.is_empty(),
        "the token file {} is empty",
        path.display()
    );
    Ok(token.to_owned())
}

/// An HTTPS-only connector that trusts the system roots and `ca_file`.
fn connector(config: &ForwardConfig) -> anyhow::Result<HttpsConnector<HttpConnector>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if let Some(ca_file) = &config.ca_file {
        for certificate in CertificateDer::pem_file_iter(ca_file)
            .with_context(|| format!("read the ca file {}", ca_file.display()))?
        {
            roots
                .add(certificate.context("parse the ca file")?)
                .context("trust the ca file")?;
        }
    }
    anyhow::ensure!(!roots.is_empty(), "the forward trusts no certificate");
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .context("select the TLS versions")?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(http_transport::tls_connector(
        tls,
        HttpConnector::new(),
        Schemes::HttpsOnly,
        Protocols::Http1,
    ))
}

async fn run(
    forwarder: Forwarder,
    samples: SampleStore,
    credential_failures: Arc<AtomicU64>,
    sending_stopped: Arc<AtomicBool>,
    mut stopped: watch::Receiver<bool>,
) {
    let mut backoff = FIRST_BACKOFF;
    let mut in_a_row = 0;
    loop {
        let pass = tokio::select! {
            pass = forward_pending(&forwarder, &samples, &credential_failures) => pass,
            _ = stopped.wait_for(|stopped| *stopped) => return,
        };
        if let Pass::Route(status) = pass {
            sending_stopped.store(true, Ordering::Relaxed);
            tracing::error!(%status, "the forward stopped because the platform refused the route or method");
            return;
        }
        if stops_at_bound(&pass, &mut in_a_row, forwarder.credential_bound) {
            sending_stopped.store(true, Ordering::Relaxed);
            tracing::error!(
                failures = in_a_row,
                "the forward stopped: the platform refused the PAT; \
                 renew the token file and restart the edge"
            );
            let _ = stopped.wait_for(|stopped| *stopped).await;
            return;
        }
        let reached = pass == Pass::Done;
        let wait = async {
            if reached {
                samples.wait_stored().await;
            } else {
                tokio::time::sleep(backoff).await;
            }
        };
        tokio::select! {
            () = wait => {}
            _ = stopped.wait_for(|stopped| *stopped) => return,
        }
        backoff = if reached {
            FIRST_BACKOFF
        } else {
            (backoff * 2).min(LAST_BACKOFF)
        };
    }
}

/// Count `pass` into `in_a_row`, the credential failures in a row, and return
/// whether the forward stops: a credential failure that reaches `bound`. A
/// pass that reached the platform ends the row, and a pass that did not reach
/// it leaves the row as it is.
fn stops_at_bound(pass: &Pass, in_a_row: &mut u32, bound: u32) -> bool {
    match pass {
        Pass::Done => *in_a_row = 0,
        Pass::Unreachable | Pass::Route(_) => {}
        Pass::Credential => *in_a_row += 1,
    }
    *pass == Pass::Credential && *in_a_row >= bound
}

/// Send pending samples in order. A retry or a store error ends the pass.
async fn forward_pending(
    forwarder: &Forwarder,
    samples: &SampleStore,
    credential_failures: &AtomicU64,
) -> Pass {
    loop {
        let pending = match samples.pending(PASS_SIZE).await {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(%error, "the forward cannot read the samples");
                return Pass::Unreachable;
            }
        };
        if pending.is_empty() {
            return Pass::Done;
        }
        for sample in &pending {
            let key = sample.sample_key.as_str();
            let recorded = match forwarder.send(sample).await {
                Answer::Accepted => {
                    let recorded = samples.forwarded(key).await;
                    if recorded.is_ok() {
                        tracing::debug!(sample_key = key, "the platform accepted a sample");
                    }
                    recorded
                }
                Answer::Refused(reason) => {
                    let recorded = samples.refused(key, &reason).await;
                    if recorded.is_ok() {
                        tracing::warn!(
                            sample_key = key,
                            %reason,
                            "the platform refused a sample"
                        );
                    }
                    recorded
                }
                Answer::RetryableResponse(error) => {
                    let reason = bounded_reason(error);
                    match samples
                        .retryable_failure(key, &reason, SAMPLE_ATTEMPT_LIMIT)
                        .await
                    {
                        Ok(true) => {
                            tracing::warn!(sample_key = key, %reason, "the sample reached the attempt limit");
                            Ok(())
                        }
                        Ok(false) => {
                            tracing::warn!(sample_key = key, %reason, "the platform returned a retryable sample error");
                            return Pass::Unreachable;
                        }
                        Err(error) => Err(error),
                    }
                }
                Answer::Unreachable(error) => {
                    tracing::warn!(sample_key = key, %error, "the forward did not reach the platform");
                    if let Err(error) = samples.record_error(key, &error).await {
                        tracing::warn!(%error, "the forward cannot record the last error");
                    }
                    return Pass::Unreachable;
                }
                Answer::Credential(error) => {
                    if credential_failures.fetch_add(1, Ordering::Relaxed) == 0 {
                        tracing::warn!(sample_key = key, %error, "the platform refused the forward's PAT");
                    } else {
                        tracing::debug!(sample_key = key, %error, "the platform refused the forward's PAT");
                    }
                    if let Err(error) = samples.record_error(key, &error).await {
                        tracing::warn!(%error, "the forward cannot record the last error");
                    }
                    return Pass::Credential;
                }
                Answer::Route(status) => {
                    if let Err(error) = samples.record_error(key, &status.to_string()).await {
                        tracing::warn!(%error, "the forward cannot record the last error");
                    }
                    return Pass::Route(status);
                }
            };
            if let Err(error) = recorded {
                tracing::warn!(sample_key = key, %error, "the forward cannot record an answer");
                return Pass::Unreachable;
            }
        }
    }
}

impl Forwarder {
    /// Send one sample and read what the platform did with it.
    async fn send(&self, sample: &Sample) -> Answer {
        let key = sample.sample_key.as_str();
        let mut request_element = json!({"request_id": key, "value": sample.body});
        if let Some(field) = &self.key_field
            && let Err(reason) = write_field(&mut request_element, field, key)
        {
            return Answer::Refused(bounded_reason(reason));
        }
        let body = Value::Array(vec![request_element]).to_string();
        let request = hyper::Request::post(self.url.clone())
            .header(AUTHORIZATION, &self.authorization)
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)));
        let request = match request {
            Ok(request) => request,
            Err(error) => return Answer::Unreachable(format!("build the request: {error}")),
        };
        let mut response_status = None;
        let exchange = async {
            let response = self.client.request(request).await?;
            let status = response.status();
            if matches!(
                status,
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ) {
                return anyhow::Ok(Answer::Route(status));
            }
            response_status = Some(status);
            let body = match Limited::new(response.into_body(), ANSWER_BYTES)
                .collect()
                .await
            {
                Ok(body) => body.to_bytes(),
                Err(error) if !status.is_success() && error.is::<LengthLimitError>() => {
                    Bytes::from_static(b"answer exceeds the size limit")
                }
                Err(error) => {
                    return Err(
                        anyhow::Error::from_boxed(error).context("read the platform answer")
                    );
                }
            };
            anyhow::Ok(answer(status, &body, key))
        };
        let error = match tokio::time::timeout(REQUEST_TIMEOUT, exchange).await {
            Ok(Ok(answer)) => return answer,
            Ok(Err(error)) => format!("{error:#}"),
            Err(_) => format!(
                "request timed out after {} seconds",
                REQUEST_TIMEOUT.as_secs()
            ),
        };
        match response_status {
            Some(status) if is_credential_failure(status) => Answer::Credential(status.to_string()),
            Some(status) if is_retryable_status(status) => {
                Answer::RetryableResponse(format!("{status}: {error}"))
            }
            _ => Answer::Unreachable(error),
        }
    }
}

/// Write `key` into the request element at the dot path `field`, and create the objects
/// on the path that are missing.
fn write_field(request_element: &mut Value, field: &str, key: &str) -> Result<(), String> {
    let mut names = field.split('.').peekable();
    let mut target = request_element;
    while let Some(name) = names.next() {
        let object = target
            .as_object_mut()
            .ok_or_else(|| format!("key_field {field} crosses a value that is not an object"))?;
        if names.peek().is_none() {
            object.insert(name.to_owned(), Value::from(key));
            break;
        }
        target = object
            .entry(name)
            .or_insert_with(|| Value::Object(Map::new()));
    }
    Ok(())
}

fn is_credential_failure(status: StatusCode) -> bool {
    matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
}

fn is_retryable_status(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        )
}

/// What the platform did with the sample `key`, read from the remaining answers.
fn answer(status: StatusCode, body: &[u8], key: &str) -> Answer {
    let text = || {
        let text = String::from_utf8_lossy(body);
        let end = text.floor_char_boundary(REASON_BYTES);
        format!("status {}: {}", status.as_u16(), &text[..end])
    };
    if is_credential_failure(status) {
        return Answer::Credential(text());
    }
    if is_retryable_status(status) {
        return Answer::RetryableResponse(text());
    }
    if !status.is_success() {
        return Answer::Refused(text());
    }
    let request_elements: Option<Vec<Value>> = serde_json::from_slice(body).ok();
    let request_element = request_elements.as_deref().and_then(|request_elements| {
        request_elements.iter().find(|request_element| {
            request_element.get("request_id").and_then(Value::as_str) == Some(key)
        })
    });
    match request_element {
        Some(request_element) if request_element.get("error").is_some() => {
            Answer::Refused(bounded_reason(request_element["error"].to_string()))
        }
        Some(request_element) if request_element.get("value").is_some() => Answer::Accepted,
        _ => {
            let error = format!("the platform answered no request element: {}", text());
            if status == StatusCode::OK {
                Answer::RetryableResponse(error)
            } else {
                Answer::Unreachable(error)
            }
        }
    }
}

fn bounded_reason(mut reason: String) -> String {
    reason.truncate(reason.floor_char_boundary(REASON_BYTES));
    reason
}

#[cfg(test)]
mod tests {
    use hyper::StatusCode;
    use serde_json::json;

    use super::{Answer, Pass, answer, stops_at_bound, write_field};

    #[test]
    fn credential_failures_in_a_row_stop_the_forward_at_the_bound() {
        let mut in_a_row = 0;
        assert!(stops_at_bound(&Pass::Credential, &mut in_a_row, 1));

        let mut in_a_row = 0;
        for pass in [
            Pass::Credential,
            Pass::Unreachable,
            Pass::Credential,
            Pass::Done,
            Pass::Credential,
            Pass::Credential,
        ] {
            assert!(!stops_at_bound(&pass, &mut in_a_row, 3), "{pass:?}");
        }
        assert!(stops_at_bound(&Pass::Credential, &mut in_a_row, 3));
    }

    #[test]
    fn the_sample_key_is_written_into_the_key_field() {
        let mut request_element = json!({"request_id": "k-1", "value": {"frame": "12.5 kg"}});
        write_field(&mut request_element, "value.idempotency_key", "k-1")
            .expect("a path of objects");
        assert_eq!(request_element["value"]["idempotency_key"], "k-1");
        write_field(&mut request_element, "idempotency_key", "k-1").expect("a top-level field");
        assert_eq!(request_element["idempotency_key"], "k-1");

        let mut scalar = json!({"request_id": "k-1", "value": 12.5});
        assert!(write_field(&mut scalar, "value.idempotency_key", "k-1").is_err());
    }

    #[test]
    fn a_refusal_is_an_outcome_and_only_the_moment_is_retried() {
        let request_element = |body: serde_json::Value| body.to_string().into_bytes();
        let accepted = request_element(json!([{"request_id": "k", "value": {"id": 1}}]));
        let refused =
            request_element(json!([{"request_id": "k", "error": {"code": "invalid_input"}}]));
        assert_eq!(answer(StatusCode::OK, &accepted, "k"), Answer::Accepted);
        assert!(matches!(
            answer(StatusCode::OK, &refused, "k"),
            Answer::Refused(_)
        ));
        assert!(matches!(
            answer(StatusCode::BAD_REQUEST, b"no", "k"),
            Answer::Refused(_)
        ));
        for status in [
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
        ] {
            assert!(matches!(
                answer(status, b"", "k"),
                Answer::RetryableResponse(_)
            ));
        }
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            assert!(matches!(
                answer(status, b"expired", "k"),
                Answer::Credential(reason) if reason.ends_with("expired")
            ));
        }
        assert!(matches!(
            answer(StatusCode::OK, b"not json", "k"),
            Answer::RetryableResponse(_)
        ));
    }
}
