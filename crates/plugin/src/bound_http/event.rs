//! One diagnostic for the logical call, including cancellation during an attempt.

use crate::call_event::{CallContext, Outbound, enabled};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio::time::Instant;
use wamn_authority::connection::ConnectionError;
use wamn_connection::bound_http::{Header, Observation, Request, Response};
use wamn_connection::connection_facts::{ConnectionAnswer, ConnectionDefinition};
use wamn_connection_type::http_auth::{ApiKeyLocation, AuthType};
use wamn_engine::invocation_scope::InvocationScopes;
use wamn_http::transport::{MAX_HEADER_BYTES, MAX_HEADERS};
use wamn_log_event::{Body, Severity};

#[derive(Default)]
pub(super) struct Attempts {
    pub first: Option<Response>,
    pub retry: Option<Arc<ConnectionAnswer>>,
    pub observed: Observation,
    pub failed: Option<ConnectionError>,
}

pub(super) struct CallEvent<'a> {
    pub requirement: &'a str,
    pub request: &'a Request,
    pub caller: CallContext,
    pub integration: Option<String>,
    pub connection: Option<uuid::Uuid>,
    pub answer: Option<Arc<ConnectionAnswer>>,
    pub attempts: Attempts,
    pub workload: Option<String>,
    started: Instant,
    finished: bool,
}

type ResultRef<'a> = Result<&'a Response, &'a ConnectionError>;

fn outcome(result: Option<ResultRef<'_>>) -> (&'static str, Severity) {
    use ConnectionError as E;
    use Severity::{Critical, Error, Info, Warn};
    match result {
        None => ("cancelled", Warn),
        Some(Ok(response)) => (
            "responded",
            match response.status {
                ..400 => Info,
                400..500 => Warn,
                _ => Error,
            },
        ),
        Some(Err(error)) => match error {
            E::Unbound => ("unbound", Critical),
            E::Incompatible => ("incompatible", Critical),
            E::AuthorityDenied => ("authority_denied", Critical),
            E::AttestationInvalid => ("attestation_invalid", Critical),
            E::CredentialUnavailable => ("credential_unavailable", Critical),
            E::Unauthorized => ("unauthorized", Critical),
            E::Timeout => ("timeout", Error),
            E::ClientUnavailable => ("client_unavailable", Error),
            E::ResponseLost => ("response_lost", Error),
            E::Transport(_) => ("transport", Error),
        },
    }
}

impl<'a> CallEvent<'a> {
    pub fn new(
        scopes: &InvocationScopes,
        scope: &str,
        requirement: &'a str,
        request: &'a Request,
    ) -> Self {
        let started = Instant::now();
        Self {
            started,
            caller: CallContext::new(scopes, scope),
            workload: None,
            requirement,
            request,
            integration: None,
            connection: None,
            answer: None,
            attempts: Attempts::default(),
            finished: false,
        }
    }

    pub fn finish(mut self, result: &Result<Response, ConnectionError>) {
        self.finished = true;
        self.write(Some(result.as_ref()));
    }

    fn write(&self, result: Option<ResultRef<'_>>) {
        let attempts = &self.attempts;
        let observed = &attempts.observed;
        let cancelled = result.is_none() || observed.cancelled;
        let uncertain = matches!(result, Some(Err(ConnectionError::Transport(_))))
            || matches!(attempts.failed, Some(ConnectionError::Transport(_)))
            || (cancelled && (observed.dispatched || observed.partial.is_some()));
        let (name, mut level) = outcome(result);
        let failed = attempts
            .failed
            .as_ref()
            .map(|error| outcome(Some(Err(error))));
        if let Some((_, severity)) = failed {
            level = level.max(severity);
        }
        if cancelled {
            level = level.max(outcome(None).1);
        }
        if uncertain {
            level = level.max(Severity::Error);
        }
        let answer = self.answer.as_deref();
        if !enabled(answer, level) {
            return;
        }

        let returned = result.and_then(Result::ok);
        let partial = returned.is_none() && observed.partial.is_some();
        let response = returned
            .or(observed.partial.as_ref())
            .or(attempts.first.as_ref());
        let retry = attempts.retry.as_deref();
        let target = if attempts.failed.is_some() {
            answer
        } else {
            retry.or(answer)
        };
        let mut fields = Map::new();
        if let Some((failure, _)) = failed {
            let mut failed = json!({"outcome": failure});
            if let Some(head) = &observed.partial {
                failed["status"] = json!(head.status);
            }
            fields.insert("failed_attempt".into(), failed);
        }
        fields.insert(
            "target".into(),
            json!(redacted_target(target, &self.request.path_and_query)),
        );
        let custom = [answer.and_then(auth_header), retry.and_then(auth_header)];
        let unknown = answer.is_none()
            || [answer, retry].into_iter().flatten().any(|a| {
                matches!(
                    a.definition,
                    ConnectionDefinition::Http { auth: Err(_), .. }
                )
            });
        let mut fields_cut = false;
        let mut headers =
            |values: &[Header]| safe_headers(values, &custom, unknown, &mut fields_cut);
        fields.insert("request_headers".into(), headers(&self.request.headers));
        if let Some(response) = response {
            fields.insert("status".into(), json!(response.status));
            fields.insert("response_headers".into(), headers(&response.headers));
        }
        self.caller.emit(
            level,
            &Outbound {
                started: self.started,
                method: &self.request.method,
                requirement: self.requirement,
                integration: self.integration.as_deref(),
                outcome: name,
                answer,
                cancelled,
                uncertain,
                fields_cut,
                workload: self.workload.as_deref(),
                connection_id: self.connection,
                request_body: self
                    .request
                    .body
                    .as_deref()
                    .map_or(Body::None, Body::Complete),
                response_body: match response {
                    Some(r) if partial => Body::Partial(&r.body),
                    Some(r)
                        if r.status != 204
                            && r.status != 304
                            && !self.request.method.eq_ignore_ascii_case("HEAD") =>
                    {
                        Body::Complete(&r.body)
                    }
                    _ => Body::None,
                },
            },
            fields,
        );
    }
}

impl Drop for CallEvent<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.write(None);
        }
    }
}

fn redacted_target(answer: Option<&ConnectionAnswer>, path: &str) -> String {
    let mut target = String::new();
    if let Some(ConnectionDefinition::Http {
        authority: Ok(authority),
        ..
    }) = answer.map(|a| &a.definition)
    {
        target.push_str(authority.canonical_base_url().trim_end_matches('/'));
    }
    let (path, query) = path
        .split_once('?')
        .map_or((path, None), |(p, q)| (p, Some(q)));
    target.push_str(path);
    if let Some(query) = query {
        let mut separator = '?';
        for pair in query.split('&') {
            target.push(separator);
            if let Some((name, _)) = pair.split_once('=') {
                target.push_str(name);
                target.push('=');
            }
            target.push_str("redacted");
            separator = '&';
        }
    }
    target
}

fn auth_header(answer: &ConnectionAnswer) -> Option<&str> {
    match &answer.definition {
        ConnectionDefinition::Http {
            auth: Ok(AuthType::ApiKey(ApiKeyLocation::Header(header)) | AuthType::Hmac { header }),
            ..
        } => Some(header.as_header_name().as_str()),
        _ => None,
    }
}

fn safe_headers(
    headers: &[Header],
    custom: &[Option<&str>],
    unresolved: bool,
    cut: &mut bool,
) -> Value {
    // A refused guest request may exceed the transport's input limits.
    let mut remaining = MAX_HEADER_BYTES;
    let mut values = Vec::with_capacity(headers.len().min(MAX_HEADERS));
    for header in headers.iter().take(MAX_HEADERS) {
        let size = header.name.len().saturating_add(header.value.len());
        let Some(room) = remaining.checked_sub(size) else {
            break;
        };
        remaining = room;
        let name = header.name.trim().to_ascii_lowercase();
        let sensitive = unresolved
            || matches!(
                name.as_str(),
                "location" | "content-location" | "referer" | "link"
            )
            || custom.contains(&Some(name.as_str()))
            || [
                "auth",
                "cookie",
                "key",
                "token",
                "secret",
                "session",
                "credential",
                "password",
                "signature",
                "csrf",
                "xsrf",
                "bearer",
                "passwd",
            ]
            .iter()
            .any(|part| name.contains(part));
        let value = if sensitive {
            "redacted".into()
        } else {
            // Other headers can embed absolute URLs or relative URLs with queries.
            let value = String::from_utf8_lossy(&header.value);
            if value.contains('?') || value.contains("//") {
                "redacted".into()
            } else {
                value
            }
        };
        values.push(json!([header.name, value]));
    }
    *cut |= values.len() != headers.len();
    Value::Array(values)
}

#[cfg(test)]
mod tests;
