//! Receive platform calls on the device login and settle every started call.
use crate::{operation::EdgeOperation, serve::EDGE_POOL_SIZE};
use async_nats::{Client, HeaderMap, Message, Subject, Subscriber};
use futures_util::StreamExt as _;
use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinSet, time::Instant};
use wamn_event::DEPTH_HEADER;
use wamn_routes::{
    edge_call::{
        CONTENT_TYPE, MAX_MESSAGE_BYTES, METHOD, PATH, REMAINING_MS, STATUS, TRACEPARENT,
        TRACESTATE, USER,
    },
    route_http::{HttpResponse, detailed_error_response, error_response},
};

pub(crate) struct Call {
    pub method: String,
    pub target: String,
    pub user: wamn_identity_protocol::PrincipalId,
    pub deadline: Instant,
    /// The depth of the operation that calls the device.
    pub depth: u32,
    pub traceparent: Option<String>,
    pub tracestate: Option<String>,
    pub body: bytes::Bytes,
}

fn parse(message: Message, received: Instant) -> Result<Call, HttpResponse> {
    let invalid = |name: &str| {
        detailed_error_response(
            400,
            "invalid-header",
            None,
            Some(serde_json::json!({"header":name})),
        )
    };
    let headers = message.headers.ok_or_else(|| invalid(METHOD))?;
    let header = |name: &'static str| {
        let mut values = headers.get_all(name);
        let value = values.next().ok_or_else(|| invalid(name))?;
        if values.next().is_some() {
            return Err(invalid(name));
        }
        Ok(value.as_str())
    };
    let ms = header(REMAINING_MS)?
        .parse::<u64>()
        .map_err(|_| invalid(REMAINING_MS))?;
    let depth = header(DEPTH_HEADER)?
        .parse()
        .map_err(|_| invalid(DEPTH_HEADER))?;
    let traceparent = headers.get(TRACEPARENT).map(ToString::to_string);
    let tracestate = traceparent
        .as_ref()
        .and_then(|_| headers.get(TRACESTATE))
        .map(ToString::to_string);
    Ok(Call {
        method: header(METHOD)?.into(),
        target: header(PATH)?.into(),
        user: header(USER)?.parse().map_err(|_| invalid(USER))?,
        deadline: received + Duration::from_millis(ms.min(wamn_app::MAX_HOST_CALL_MS)),
        depth,
        traceparent,
        tracestate,
        body: message.payload,
    })
}

async fn answer(client: &Client, reply: Subject, mut response: HttpResponse) {
    // NATS/1.0, two header lines (including a three digit status), and the final CRLF.
    const OVERHEAD: usize = b"NATS/1.0\r\n: 000\r\n: application/json\r\n\r\n".len()
        + STATUS.len()
        + CONTENT_TYPE.len();
    if response.body.len() + OVERHEAD > MAX_MESSAGE_BYTES {
        response = error_response(502, "response-too-large");
    }
    let mut headers = HeaderMap::new();
    headers.insert(STATUS, response.status.to_string());
    headers.insert(CONTENT_TYPE, "application/json");
    if client
        .publish_with_headers(reply, headers, response.body.into())
        .await
        .is_err()
    {
        tracing::warn!("could not answer platform call");
    }
}

async fn refuse_busy(client: &Client, reply: Subject) {
    answer(client, reply, error_response(503, "device-busy")).await;
}

pub(crate) const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Return the time left to flush replies and drain the platform client.
pub(crate) async fn listen(
    client: Client,
    mut subscription: Subscriber,
    operation: Arc<EdgeOperation>,
    role: String,
    mut stopped: watch::Receiver<bool>,
) -> Duration {
    let mut active = JoinSet::new();
    let mut waiting = VecDeque::<(Subject, Call)>::new();
    let role: Arc<str> = role.into();
    let limit = EDGE_POOL_SIZE.get();
    while !*stopped.borrow() {
        while active.len() < limit
            && let Some((reply, call)) = waiting.pop_front()
        {
            let operation = Arc::clone(&operation);
            let client = client.clone();
            let role = Arc::clone(&role);
            let stopped = stopped.clone();
            active.spawn(async move {
                if Instant::now() >= call.deadline {
                    return;
                }
                if *stopped.borrow() {
                    refuse_busy(&client, reply).await;
                    return;
                }
                let response = operation
                    .platform_call(&role, call)
                    .await
                    .unwrap_or_else(|error| error);
                answer(&client, reply, response).await;
            });
        }
        let mut message = tokio::select! {
            biased;
            _ = stopped.wait_for(|done| *done) => break,
            Some(_) = active.join_next(), if !active.is_empty() => continue,
            message = subscription.next() => match message {
                None => break,
                Some(message) => message,
            },
        };
        let received = Instant::now();
        let Some(reply) = message.reply.take() else {
            continue;
        };
        // async-nats includes both subjects in length.
        if message.length > MAX_MESSAGE_BYTES + message.subject.len() + reply.len() {
            answer(&client, reply, error_response(413, "request-too-large")).await;
            continue;
        }
        waiting.retain(|(_, call)| call.deadline > received);
        match parse(message, received) {
            Err(error) => answer(&client, reply, error).await,
            Ok(call) if call.deadline <= Instant::now() => {}
            Ok(_) if waiting.len() >= limit => {
                refuse_busy(&client, reply).await;
            }
            Ok(call) => waiting.push_back((reply, call)),
        }
    }
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    let _ = tokio::time::timeout_at(deadline, async {
        let _ = subscription.unsubscribe().await;
        for (reply, call) in waiting {
            if call.deadline > Instant::now() {
                refuse_busy(&client, reply).await;
            }
        }
        while let Some(message) = subscription.next().await {
            if let Some(reply) = message.reply {
                refuse_busy(&client, reply).await;
            }
        }
    })
    .await;
    let remaining = deadline.saturating_duration_since(Instant::now());
    while active.join_next().await.is_some() {}
    remaining
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_needs_one_valid_depth() {
        for (depths, expected) in [
            (&["7"][..], Some(7)),
            (&[], None),
            (&[""], None),
            (&["-1"], None),
            (&["1", "1"], None),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(METHOD, "GET");
            headers.insert(PATH, "/");
            headers.insert(USER, uuid::Uuid::nil().to_string());
            headers.insert(REMAINING_MS, "1000");
            for depth in depths {
                headers.append(DEPTH_HEADER, *depth);
            }
            let message = Message {
                subject: "edge".into(),
                reply: None,
                payload: bytes::Bytes::new(),
                headers: Some(headers),
                status: None,
                description: None,
                length: 0,
            };
            match (parse(message, Instant::now()), expected) {
                (Ok(call), Some(depth)) => assert_eq!(call.depth, depth),
                (Err(refusal), None) => {
                    let body: serde_json::Value = serde_json::from_slice(&refusal.body).unwrap();
                    assert_eq!(refusal.status, 400);
                    assert_eq!(body["error"]["code"], "invalid-header");
                    assert_eq!(body["error"]["data"]["header"], DEPTH_HEADER);
                }
                (result, _) => panic!("{depths:?} accepted: {}", result.is_ok()),
            }
        }
    }
}
