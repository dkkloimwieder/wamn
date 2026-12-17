//! Connection diagnostics for signed HTTP routes.
use crate::call_event::safe_headers;
use serde_json::{Map, json};
use wamn_app::ingress::{CredentialHeader, SignatureFailure};
use wamn_engine::ingress::{InboundRequest, RequestBody, RequestState};
use wamn_log_event::{Audience, Body, Connection, LogContext, Severity, emit};
use wamn_package::AttachmentAuthPolicy;

fn refusal(reason: SignatureFailure) -> (&'static str, Severity) {
    use Severity::{Critical, Warn};
    use SignatureFailure::{
        AdmissionUnavailable, CallerRefused, ConnectionUnavailable, EnvironmentInactive,
        InactiveConnection, InvalidSignature, MissingSignature, UnboundConnection,
        UnreadableSecret,
    };
    match reason {
        MissingSignature => ("missing_signature", Warn),
        InvalidSignature => ("invalid_signature", Warn),
        UnboundConnection => ("unbound_connection", Critical),
        InactiveConnection => ("inactive_connection", Critical),
        UnreadableSecret => ("unreadable_secret", Critical),
        ConnectionUnavailable => ("connection_unavailable", Critical),
        CallerRefused => ("caller_refused", Critical),
        EnvironmentInactive => ("environment_inactive", Warn),
        AdmissionUnavailable => ("admission_unavailable", Critical),
    }
}

/// Apply the connection's logging settings to the completed request.
pub fn write(request: &InboundRequest) {
    use Severity::{Critical, Error, Info, Warn};
    let observed = &request.observed;
    let connection = observed.connection.as_ref();
    let failed = observed.failure.map(refusal);
    let (outcome, status, level) = match request.state {
        RequestState::Refused(status) => (
            "unauthenticated",
            Some(status),
            failed.map_or(Critical, |(_, level)| level),
        ),
        RequestState::Responded(status) => (
            "responded",
            Some(status),
            match status {
                ..400 => Info,
                400..500 => Warn,
                _ => Error,
            },
        ),
        RequestState::Unfinished => (
            "unfinished",
            None,
            if request.operation_failure.is_some() {
                Error
            } else {
                Warn
            },
        ),
    };
    if level < connection.map_or(Warn, |c| c.log_level) {
        return;
    }
    let Some(route) = request.routes.definition(&request.attachment_id) else {
        return;
    };
    let Some(AttachmentAuthPolicy::Signature { header, .. }) = request
        .routes
        .route(&request.attachment_id)
        .map(|r| r.policy)
    else {
        return;
    };
    let mut fields = Map::new();
    fields.insert("direction".into(), json!("inbound"));
    fields.insert("method".into(), json!(route.method));
    fields.insert("route".into(), json!(route.path));
    fields.insert(
        "duration_ms".into(),
        json!(request.started.elapsed().as_millis()),
    );
    fields.insert("outcome".into(), json!(outcome));
    fields.insert(
        "policy".into(),
        json!(if connection.is_some() {
            "resolved"
        } else {
            "unresolved"
        }),
    );
    if let Some(c) = connection {
        fields.insert(
            "integration_type".into(),
            json!(c.integration_type.as_str()),
        );
    }
    if let Some(status) = status {
        fields.insert("status".into(), json!(status));
    }
    if let Some(name) = failed.map(|(name, _)| name).or(request.operation_failure) {
        fields.insert("failure".into(), json!(name));
    }
    if let Some(principal) = &request.principal {
        fields.insert("principal".into(), json!(principal));
    }
    let (credential, mask_all) = match connection.map(|c| &c.credential_header) {
        Some(CredentialHeader::Named(name)) => (Some(name.as_ref()), false),
        Some(CredentialHeader::None) => (None, false),
        Some(CredentialHeader::Unreadable) | None => (None, true),
    };
    let mut fields_cut = false;
    fields.insert(
        "request_headers".into(),
        safe_headers(
            request
                .headers
                .iter()
                .map(|h| (h.name.as_str(), h.value.as_bytes())),
            &[Some(header), credential],
            mask_all,
            &mut fields_cut,
        ),
    );
    let id = observed.connection_id.map(|id| id.to_string());
    let mut context = LogContext {
        fields_cut,
        component: Some(wamn_registry::resource_names::INGRESS_COMPONENT),
        workload: Some(&request.workload),
        operation: Some(&route.sealed_operation_id),
        connection: Some(Connection {
            connection_id: id.as_deref(),
            log_payload: connection.is_some_and(|c| c.log_payload),
            request_body: match &request.body {
                RequestBody::Unauthenticated => Body::Unauthenticated,
                RequestBody::Length(size) => Body::Length(*size),
                RequestBody::Complete(bytes) => Body::Complete(bytes),
            },
            response_body: Body::Unobserved,
        }),
        ..Default::default()
    };
    let target;
    if let Some(app) = &request.app {
        context.audience = Audience::Application;
        context.org = Some(app.org.as_str());
        context.env = Some(app.env.as_str());
        context.project = Some(app.project.as_str());
        context.app = Some(app.app.as_str());
    } else {
        target = request.routes.target().triple();
        context.org = Some(target.org.as_str());
        context.env = Some(target.env.as_str());
        context.project = Some(target.project.as_str());
    }
    emit(level, &context, "connection call", &fields);
}

#[cfg(test)]
mod tests;
