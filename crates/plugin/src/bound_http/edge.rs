//! One request to an allowed device. No retry, including on an HTTP refusal.
use async_nats::{Client, HeaderMap, Request, RequestErrorKind, connection::State};
use tokio::time::{Instant, timeout_at};
use wamn_app::InvocationLifetime;
use wamn_authority::connection::ConnectionError;
use wamn_connection::bound_http::{Header, Response};
use wamn_routes::edge_call as wire;

use super::CallEvent;

const CALL_TOO_LARGE: &str = "the device call is larger than 1 MiB";

fn disconnected() -> ConnectionError {
    ConnectionError::Transport("the device is not connected".into())
}

pub(super) async fn send(
    client: Option<&Client>,
    execution: &dyn InvocationLifetime,
    event: &mut CallEvent<'_>,
) -> Result<Response, ConnectionError> {
    event.edge_level = Some(wamn_log_event::Severity::Info);
    if !wamn_registry::identifiers::api_service_name_is_valid(event.requirement) {
        event.reason = Some("invalid_device_name");
        return Err(ConnectionError::Unbound);
    }
    let context = event
        .caller
        .context
        .as_ref()
        .ok_or(ConnectionError::AttestationInvalid)?;
    let app = &context.release;
    let device = context
        .connections
        .edge_connection(event.requirement, &app.app)
        .await
        .map_err(|_| {
            event.reason = Some("permission_read_failed");
            ConnectionError::CredentialUnavailable
        })?
        .ok_or_else(|| {
            event.reason = Some("unknown_connection");
            ConnectionError::Unbound
        })?;
    event.connection = Some(device.id);
    event.integration = Some(device.integration);
    if event.integration.as_deref() != Some("edge") {
        event.reason = Some("wrong_type");
        return Err(ConnectionError::Unbound);
    }
    event.edge_level = Some(device.log_level);
    if !device.active {
        event.reason = Some("inactive");
        return Err(ConnectionError::Unbound);
    }
    if !device.allowed {
        event.reason = Some("app_not_allowed");
        return Err(ConnectionError::AuthorityDenied);
    }
    let Some(client) = client.filter(|c| c.connection_state() == State::Connected) else {
        event.reason = Some("not_connected");
        return Err(disconnected());
    };
    let subject = wamn_registry::name::edge_device_subject(
        &app.org,
        &app.project,
        &app.env,
        event.requirement,
    );
    let deadline = wamn_http::transport::call_deadline(Some(execution));
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.as_millis() == 0 {
        return Err(ConnectionError::Timeout);
    }
    let request = event.request;
    let mut headers = HeaderMap::new();
    for (key, value) in [
        (wire::METHOD, &request.method),
        (wire::PATH, &request.path_and_query),
    ] {
        if value.contains(['\r', '\n']) {
            event.reason = Some("invalid_header");
            return Err(ConnectionError::Incompatible);
        }
        headers.insert(key, value.as_str());
    }
    headers.insert(
        wire::USER,
        event.caller.principal.unwrap_or(device.user).to_string(),
    );
    headers.insert(wire::REMAINING_MS, remaining.as_millis().to_string());
    let mut trace = http::HeaderMap::new();
    wamn_http::inject_trace_context(&mut trace);
    for key in [wire::TRACEPARENT, wire::TRACESTATE] {
        if let Some(value) = trace.get(key).and_then(|v| v.to_str().ok()) {
            headers.insert(key, value);
        }
    }
    let body = request.body.clone().unwrap_or_default();
    // HPUB counts the NATS version line, each "name: value\r\n" and the final CRLF.
    let size = b"NATS/1.0\r\n\r\n".len()
        + body.len()
        + headers
            .iter()
            .map(|(key, values)| {
                values
                    .iter()
                    .map(|v| AsRef::<str>::as_ref(key).len() + v.as_str().len() + 4)
                    .sum::<usize>()
            })
            .sum::<usize>();
    if size > wire::MAX_MESSAGE_BYTES.min(client.max_payload()) {
        event.reason = Some("request_too_large");
        return Err(ConnectionError::Transport(CALL_TOO_LARGE.into()));
    }
    // A dedicated subscription is dropped on timeout, even without a reply.
    let request = Request::new()
        .inbox(client.new_inbox())
        .headers(headers)
        .payload(body)
        .timeout(Some(remaining));
    let reply = tokio::select! {
        biased;
        () = execution.cancelled() => return Err(ConnectionError::Timeout),
        result = timeout_at(deadline, async {
            event.attempts.observed.dispatched = true;
            client.send_request(subject, request).await
        }) => result.map_err(|_| ConnectionError::Timeout)?,
    };
    let reply = reply.map_err(|error| match error.kind() {
        RequestErrorKind::NoResponders => {
            event.attempts.observed.dispatched = false;
            event.reason = Some("no_responders");
            disconnected()
        }
        RequestErrorKind::MaxPayloadExceeded => {
            event.attempts.observed.dispatched = false;
            event.reason = Some("request_too_large");
            ConnectionError::Transport(CALL_TOO_LARGE.into())
        }
        RequestErrorKind::TimedOut => ConnectionError::Timeout,
        _ => ConnectionError::ResponseLost,
    })?;
    if reply.length
        > wire::MAX_MESSAGE_BYTES
            + reply.subject.len()
            + reply.reply.as_ref().map_or(0, |s| s.len())
    {
        event.reason = Some("answer_too_large");
        return Err(ConnectionError::Transport(
            "the device answer is larger than 1 MiB".into(),
        ));
    }
    let headers = reply.headers.ok_or(ConnectionError::ResponseLost)?;
    let status = headers
        .get(wire::STATUS)
        .and_then(|s| s.as_str().parse::<http::StatusCode>().ok())
        .ok_or(ConnectionError::ResponseLost)?;
    Ok(Response {
        external_system: None,
        status: status.as_u16(),
        headers: headers
            .get(wire::CONTENT_TYPE)
            .map(|value| Header {
                name: wire::CONTENT_TYPE.into(),
                value: value.as_str().as_bytes().to_vec(),
            })
            .into_iter()
            .collect(),
        body: reply.payload.to_vec(),
    })
}
