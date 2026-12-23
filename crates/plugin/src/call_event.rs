//! Trusted identity and common fields for connection calls.
use crate::scope_registry::Authority;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio::time::Instant;
use wamn_connection::connection::ConnectionInvocation;
use wamn_connection::connection_facts::ConnectionAnswer;
use wamn_connection::invocation::{ReleaseContext, Scope};
use wamn_engine::invocation_scope::InvocationScopes;
use wamn_http::transport::{MAX_HEADER_BYTES, MAX_HEADERS};
use wamn_identity_protocol::PrincipalId;
use wamn_log_event::{Audience, Body, Connection, LogContext, Severity, emit};
use wamn_registry::{AppName, Triple};

pub(crate) fn enabled(answer: Option<&ConnectionAnswer>, level: Severity) -> bool {
    level >= answer.map_or(Severity::Warn, |a| a.fact.log_level)
}

#[derive(Default)]
pub(crate) struct CallContext {
    pub context: Option<Arc<ReleaseContext>>,
    pub invocation: Option<ConnectionInvocation>,
    binding: Option<crate::log::Binding>,
    application: Option<(Triple, AppName)>,
    pub(crate) principal: Option<PrincipalId>,
    run: Option<String>,
}

impl CallContext {
    pub fn new(scopes: &InvocationScopes, scope: &str) -> Self {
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
            context,
            invocation,
            binding,
            application,
            run,
            principal: principal.or(user),
        }
    }

    pub fn emit(&self, level: Severity, call: &Outbound<'_>, mut fields: Map<String, Value>) {
        fields.insert("direction".into(), json!("outbound"));
        fields.insert("requirement".into(), json!(call.requirement));
        fields.insert("method".into(), json!(call.method));
        fields.insert(
            "duration_ms".into(),
            json!(call.started.elapsed().as_millis()),
        );
        fields.insert("outcome".into(), json!(call.outcome));
        fields.insert(
            "policy".into(),
            json!(if call.answer.is_some()
                || (call.integration == Some("edge") && call.connection_id.is_some())
            {
                "resolved"
            } else {
                "unresolved"
            }),
        );
        if let Some(integration) = call.integration {
            fields.insert("integration_type".into(), json!(integration));
        }
        if let Some(user) = self.principal {
            fields.insert("principal".into(), json!(user.to_string()));
        }
        if call.cancelled {
            fields.insert("cancelled".into(), json!(true));
        }
        if call.uncertain {
            fields.insert("effect".into(), json!("uncertain"));
        }
        let id = call.connection_id.map(|id| id.to_string());
        let mut context = LogContext {
            fields_cut: call.fields_cut,
            run: self.run.as_deref(),
            workload: call.workload,
            component: self.binding.as_ref().map(|b| b.name.as_ref()),
            connection: Some(Connection {
                connection_id: id.as_deref(),
                log_payload: call.answer.is_some_and(|a| a.fact.log_payload),
                request_body: call.request_body,
                response_body: call.response_body,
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

pub(crate) struct Outbound<'a> {
    pub started: Instant,
    pub method: &'a str,
    pub requirement: &'a str,
    pub integration: Option<&'a str>,
    pub outcome: &'a str,
    pub answer: Option<&'a ConnectionAnswer>,
    pub cancelled: bool,
    pub uncertain: bool,
    pub fields_cut: bool,
    pub workload: Option<&'a str>,
    pub connection_id: Option<uuid::Uuid>,
    pub request_body: Body<'a>,
    pub response_body: Body<'a>,
}

pub(crate) fn safe_headers<'a>(
    headers: impl ExactSizeIterator<Item = (&'a str, &'a [u8])>,
    custom: &[Option<&str>],
    unresolved: bool,
    cut: &mut bool,
) -> Value {
    // A refused guest request may exceed the transport's input limits.
    let mut remaining = MAX_HEADER_BYTES;
    let mut values = Vec::with_capacity(headers.len().min(MAX_HEADERS));
    let count = headers.len();
    for (key, bytes) in headers.take(MAX_HEADERS) {
        let size = key.len().saturating_add(bytes.len());
        let Some(room) = remaining.checked_sub(size) else {
            break;
        };
        remaining = room;
        let name = key.trim().to_ascii_lowercase();
        let sensitive = unresolved
            || matches!(
                name.as_str(),
                "location" | "content-location" | "referer" | "link"
            )
            || custom
                .iter()
                .flatten()
                .any(|h| name.eq_ignore_ascii_case(h))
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
            let value = String::from_utf8_lossy(bytes);
            if value.contains('?') || value.contains("//") {
                "redacted".into()
            } else {
                value
            }
        };
        values.push(json!([key, value]));
    }
    *cut |= values.len() != count;
    Value::Array(values)
}
