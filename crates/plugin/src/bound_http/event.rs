//! One diagnostic for the logical call, including cancellation during an attempt.

use crate::call_event::{CallContext, Outbound, enabled, safe_headers};
use serde_json::{Map, json};
use std::sync::Arc;
use tokio::time::Instant;
use wamn_authority::connection::ConnectionError;
use wamn_connection::bound_http::{Header, Observation, Request, Response};
use wamn_connection::connection_facts::{ConnectionAnswer, ConnectionDefinition};
use wamn_engine::invocation_scope::InvocationScopes;
use wamn_log_event::{Body, Severity};

#[derive(Default)]
pub(super) struct Attempts {
    pub first: Option<Response>,
    pub retry: Option<Arc<ConnectionAnswer>>,
    pub observed: Observation,
    pub failed: Option<ConnectionError>,
}

pub(super) struct CallEvent<'a> {
    scopes: &'a InvocationScopes,
    scope: &'a str,
    pub requirement: &'a str,
    pub request: &'a Request,
    pub caller: CallContext,
    pub integration: Option<String>,
    pub connection: Option<uuid::Uuid>,
    pub answer: Option<Arc<ConnectionAnswer>>,
    pub edge_level: Option<Severity>,
    pub reason: Option<&'static str>,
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
        scopes: &'a InvocationScopes,
        scope: &'a str,
        requirement: &'a str,
        request: &'a Request,
    ) -> Self {
        let started = Instant::now();
        Self {
            scopes,
            scope,
            started,
            caller: CallContext::new(scopes, scope),
            workload: None,
            requirement,
            request,
            integration: None,
            connection: None,
            answer: None,
            edge_level: None,
            reason: None,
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
        let error = attempts
            .failed
            .as_ref()
            .or_else(|| result.and_then(Result::err));
        let transport = matches!(error, Some(ConnectionError::Transport(_)));
        let timeout = matches!(error, Some(ConnectionError::Timeout));
        let unanswered = observed.dispatched
            && (result.is_none()
                || transport
                || timeout
                || matches!(error, Some(ConnectionError::ResponseLost)));
        let method = &self.request.method;
        let unknown = unanswered
            && if self.edge_level.is_some() {
                // Device calls never forward the guest's idempotency key.
                !["GET", "HEAD", "OPTIONS"]
                    .iter()
                    .any(|safe| method.eq_ignore_ascii_case(safe))
            } else {
                self.request.idempotency_key.is_none()
                    && (method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("PATCH"))
            };
        if unknown {
            self.scopes
                .update_existing::<crate::scope_registry::Authority, _>(self.scope, |record| {
                    record.http_outcome_unknown = true;
                });
        }
        let uncertain = if self.edge_level.is_some() {
            unknown
        } else {
            transport
                || ((cancelled || timeout) && (observed.dispatched || observed.partial.is_some()))
        };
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
        if self
            .edge_level
            .map_or_else(|| !enabled(answer, level), |threshold| level < threshold)
        {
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
        if let Some(reason) = self.reason {
            fields.insert("reason".into(), json!(reason));
        }
        let mut target = redacted_target(target, &self.request.path_and_query);
        if self.edge_level.is_some() {
            target.insert_str(0, self.requirement);
        }
        fields.insert("target".into(), target.into());
        let mut fields_cut = false;
        if self.edge_level.is_none() {
            let headers =
                [answer, retry].map(|a| a.map_or(Ok(None), ConnectionAnswer::credential_header));
            let unknown = answer.is_none() || headers.iter().any(Result::is_err);
            let custom = headers.map(Result::unwrap_or_default);
            let mut headers = |values: &[Header]| {
                safe_headers(
                    values.iter().map(|h| (h.name.as_str(), h.value.as_slice())),
                    &custom,
                    unknown,
                    &mut fields_cut,
                )
            };
            fields.insert("request_headers".into(), headers(&self.request.headers));
            if let Some(response) = response {
                fields.insert("response_headers".into(), headers(&response.headers));
            }
        }
        if let Some(response) = response {
            fields.insert("status".into(), json!(response.status));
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
                request_body: if self.edge_level.is_some() {
                    Body::None
                } else {
                    self.request
                        .body
                        .as_deref()
                        .map_or(Body::None, Body::Complete)
                },
                response_body: match response {
                    _ if self.edge_level.is_some() => Body::None,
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

#[cfg(test)]
mod tests;
