//! One diagnostic for the logical call, including cancellation during an attempt.

use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio::time::Instant;
use wamn_authority::connection::ConnectionError;
use wamn_connection::bound_http::{Header, Observation, Request, Response};
use wamn_connection::connection::ConnectionInvocation;
use wamn_connection::connection_facts::{ConnectionAnswer, ConnectionDefinition};
use wamn_connection::invocation::{ReleaseContext, Scope};
use wamn_connection_type::http_auth::{ApiKeyLocation, AuthType};
use wamn_engine::invocation_scope::InvocationScopes;
use wamn_http::transport::{MAX_HEADER_BYTES, MAX_HEADERS};
use wamn_identity_protocol::PrincipalId;
use wamn_log_event::{Audience, Body, Connection, LogContext, Severity, emit};
use wamn_registry::{AppName, Triple};

use crate::scope_registry::Authority;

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
    pub context: Option<Arc<ReleaseContext>>,
    pub invocation: Option<ConnectionInvocation>,
    pub integration: Option<String>,
    pub connection: Option<uuid::Uuid>,
    pub answer: Option<Arc<ConnectionAnswer>>,
    pub attempts: Attempts,
    pub workload: Option<String>,
    binding: Option<crate::log::Binding>,
    application: Option<(Triple, AppName)>,
    principal: Option<PrincipalId>,
    run: Option<String>,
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
        let (context, invocation, principal) = scopes
            .read::<Scope, _>(scope, |record| {
                (
                    record.context.as_ref().map(Arc::clone),
                    record.invocation.clone(),
                    record.principal,
                )
            })
            .unwrap_or_default();
        let binding = crate::log::binding(scopes, scope);
        let (application, user, run) = scopes
            .read::<Authority, _>(scope, |record| {
                let id = &record.identity;
                let app = if context.is_none() && binding.as_ref().is_none_or(|b| b.app.is_none()) {
                    id.project_env_key
                        .as_ref()
                        .zip(id.app.as_ref())
                        .map(|(key, app)| (key.triple(), app.clone()))
                } else {
                    None
                };
                (
                    app,
                    id.user_id,
                    record.causation.as_ref().map(|cause| cause.run.clone()),
                )
            })
            .unwrap_or_default();
        Self {
            started,
            binding,
            workload: None,
            requirement,
            request,
            context,
            invocation,
            application,
            run,
            principal: principal.or(user),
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
        if level < answer.map_or(Severity::Warn, |a| a.fact.log_level) {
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
        fields.insert("direction".into(), json!("outbound"));
        fields.insert("requirement".into(), json!(self.requirement));
        fields.insert("method".into(), json!(self.request.method));
        fields.insert(
            "duration_ms".into(),
            json!(self.started.elapsed().as_millis()),
        );
        fields.insert("outcome".into(), json!(name));
        fields.insert(
            "policy".into(),
            json!(if answer.is_some() {
                "resolved"
            } else {
                "unresolved"
            }),
        );
        if let Some(integration) = &self.integration {
            fields.insert("integration_type".into(), json!(integration));
        }
        if let Some(user) = self.principal {
            fields.insert("principal".into(), json!(user.to_string()));
        }
        if cancelled {
            fields.insert("cancelled".into(), json!(true));
        }
        if uncertain {
            fields.insert("effect".into(), json!("uncertain"));
        }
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
        let id = self.connection.map(|id| id.to_string());
        let mut context = LogContext {
            fields_cut,
            run: self.run.as_deref(),
            workload: self.workload.as_deref(),
            component: self.binding.as_ref().map(|b| b.name.as_ref()),
            connection: Some(Connection {
                connection_id: id.as_deref(),
                log_payload: answer.is_some_and(|a| a.fact.log_payload),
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
            }),
            ..Default::default()
        };
        if let Some(app) = self
            .context
            .as_ref()
            .map(|c| c.release.as_ref())
            .or_else(|| self.binding.as_ref()?.app.as_deref())
        {
            context.org = Some(app.org.as_str());
            context.env = Some(app.env.as_str());
            context.project = Some(app.project.as_str());
            context.app = Some(app.app.as_str());
            context.audience = Audience::Application;
        } else if let Some((target, app)) = &self.application {
            context.org = Some(target.org.as_str());
            context.env = Some(target.env.as_str());
            context.project = Some(target.project.as_str());
            context.app = Some(app.as_str());
            context.audience = Audience::Application;
        }
        let digest;
        if let Some(call) = &self.invocation {
            context.component = Some(call.component.as_str());
            context.package = Some(call.package_id.as_str());
            context.operation = Some(call.operation.as_str());
            digest = call.component_digest.to_string();
            context.digest = Some(&digest);
        }
        emit(level, &context, "connection call", &fields);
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
    if append_url(&mut target, path).is_none() {
        return "redacted".into();
    }
    target
}

// Keep relative references relative. Never copy an unkeyed query component.
fn append_url(output: &mut String, url: &str) -> Option<()> {
    if url.contains(['<', '>', '"', '\\'])
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (url, fragment) = url.split_once('#').map_or((url, false), |(u, _)| (u, true));
    let (path, query) = url
        .split_once('?')
        .map_or((url, None), |(p, q)| (p, Some(q)));
    if path.contains(",//") {
        return None;
    }
    if let Some((scheme, rest)) = path.split_once("//")
        && (scheme.is_empty() || scheme.ends_with(':'))
    {
        let (authority, suffix) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if scheme.contains([',', '/', '@']) || authority.is_empty() || suffix.contains("://") {
            return None;
        }
        output.push_str(scheme);
        output.push_str("//");
        if let Some((_, host)) = authority.rsplit_once('@') {
            output.push_str("redacted@");
            output.push_str(host);
        } else {
            output.push_str(authority);
        }
        output.push_str(suffix);
    } else {
        if path.contains('@') && path.split('/').next()?.contains(':') {
            return None;
        }
        output.push_str(path);
    }
    if let Some(query) = query {
        let mut separator = '?';
        for pair in query.split('&') {
            output.push(separator);
            if let Some((name, _)) = pair.split_once('=') {
                output.push_str(name);
                output.push('=');
            }
            output.push_str("redacted");
            separator = '&';
        }
    }
    if fragment {
        output.push_str("#redacted");
    }
    Some(())
}

fn redacted_urls(value: &[u8], link: bool) -> Option<String> {
    let mut links = std::str::from_utf8(value).ok()?.trim();
    let mut output = String::new();
    if !link {
        append_url(&mut output, links)?;
        return Some(output);
    }

    // Link parameters such as anchor and rel can themselves contain URLs.
    // Omit them, respecting quoted commas and escapes between targets.
    loop {
        let (url, params) = links.trim_start().strip_prefix('<')?.split_once('>')?;
        output.push('<');
        append_url(&mut output, url)?;
        output.push('>');
        let params = params.trim_start();
        if !params.is_empty() && !params.starts_with([';', ',']) {
            return None;
        }
        let mut quoted = false;
        let mut chars = params.chars();
        loop {
            match chars.next() {
                Some('"') => quoted = !quoted,
                Some('\\') if quoted => {
                    chars.next()?;
                }
                Some('<' | '>') if !quoted => return None,
                Some(',') if !quoted => {
                    links = chars.as_str();
                    output.push_str(", ");
                    break;
                }
                None => return (!quoted).then_some(output),
                _ => {}
            }
        }
    }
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
        } else if matches!(
            name.as_str(),
            "location" | "content-location" | "referer" | "link"
        ) {
            redacted_urls(&header.value, name == "link").map_or("redacted".into(), Into::into)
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
