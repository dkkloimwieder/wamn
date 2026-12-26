//! Settlement policy for event deliveries.

use super::{
    Refusal,
    wit_run::{self, Rejection},
};
use wamn_app::{app_config::AppConfig, ingress::Header};
use wamn_event::{DEPTH_HEADER, SourceEvent, TopicSource, VerifiedSourceEventId};
use wamn_package::event_topic::{EventSource, EventTopic};
use wamn_plugin::HandlerFailureType;
use wamn_postgres::{DatabaseCause, DatabaseFault};

const MAX_DELIVERIES: u64 = 32;

// Bound each name to one NATS control line and the CDC ID to its decimal coordinates.
const MAX_NAME: usize = 4096;
const MAX_MESSAGE_ID: usize =
    3 + 6 + 2 * wamn_registry::identifiers::MAX_PROJECT_ID_LEN + 3 * 20 + 10;

/// A successful final attempt is accepted. Later deliveries never start work.
pub(super) fn start(count: u64, service: super::BoundService) -> super::BoundService<Failure> {
    let (plugin, workload) = service?;
    if count > MAX_DELIVERIES || plugin.drain.is_draining() {
        return Err(Failure::Handler(HandlerFailureType::Stopping.into()));
    }
    Ok((plugin, workload))
}

pub(super) fn verify(
    app: &AppConfig,
    body: &[u8],
    subject: &str,
    message_ids: &[String],
) -> Result<(SourceEvent, VerifiedSourceEventId), Refusal> {
    let invalid = |reason: &str| Refusal::InvalidInput(reason.into());
    let event = SourceEvent::decode(body).map_err(|_| invalid("invalid event JSON"))?;
    let SourceEvent::Cdc(envelope) = &event;
    if envelope.depth >= wamn_event::MAX_DEPTH {
        return Err(invalid("event depth limit reached"));
    }
    let [header] = message_ids else {
        return Err(invalid("expected one Nats-Msg-Id"));
    };
    let id = wamn_event::verified_source_event_id(&app.project, &app.env, envelope, &[header])
        .ok_or_else(|| invalid("invalid Nats-Msg-Id"))?;
    if wamn_event::subject(
        &app.org,
        &app.project,
        &app.env,
        &envelope.package_id,
        &envelope.entity,
        envelope.op,
    ) != subject
    {
        return Err(invalid("subject disagrees with event"));
    }
    Ok((event, id))
}

/// The headers of one handler message, with the message IDs kept apart for the delivery log.
pub(super) struct Headers {
    pub(super) message_ids: Vec<String>,
    pub(super) others: Vec<Header>,
}

impl From<Vec<wit_run::Header>> for Headers {
    fn from(headers: Vec<wit_run::Header>) -> Self {
        let mut message_ids = Vec::new();
        let mut others = Vec::with_capacity(headers.len());
        for wit_run::Header { name, value } in headers {
            if name.eq_ignore_ascii_case("Nats-Msg-Id") {
                message_ids.push(value);
            } else {
                others.push(Header { name, value });
            }
        }
        Self {
            message_ids,
            others,
        }
    }
}

/// The checked facts of one event for a handler.
pub(super) struct Event {
    pub(super) message_id: String,
    pub(super) source: Option<TopicSource>,
    /// The exact topic, without wildcards.
    pub(super) topic: EventTopic,
    pub(super) depth: u32,
}

/// Check a message against the topic that its consumer serves.
pub(super) fn verify_event(
    app: &AppConfig,
    topic: &EventTopic,
    body: &[u8],
    subject: &str,
    headers: &Headers,
) -> Result<Event, Refusal> {
    let outside = || Refusal::InvalidInput("event outside handler topic".into());
    let event = match topic.source {
        EventSource::DataChange { .. } => {
            let (SourceEvent::Cdc(event), id) = verify(app, body, subject, &headers.message_ids)?;
            Event {
                message_id: id.as_str().into(),
                source: event.app.map(TopicSource::App),
                topic: EventTopic {
                    package: event.package_id,
                    source: EventSource::DataChange {
                        model: event.entity.parse().map_err(|_| outside())?,
                        operation: Some(event.op),
                    },
                },
                depth: event.depth,
            }
        }
        EventSource::Topic(_) => verify_topic(app, subject, headers)?,
    };
    if topic.overlaps(&event.topic) {
        Ok(event)
    } else {
        Err(outside())
    }
}

fn verify_topic(app: &AppConfig, subject: &str, headers: &Headers) -> Result<Event, Refusal> {
    let invalid = |reason: &str| Refusal::InvalidInput(reason.into());
    let source = wamn_event::parse_topic_subject(&app.org, &app.project, &app.env, subject)
        .ok_or_else(|| invalid("invalid topic subject"))?;
    let message_id = match headers.message_ids.as_slice() {
        [id] if !id.is_empty() => id.clone(),
        _ => return Err(invalid("expected one Nats-Msg-Id")),
    };
    let mut depths = headers
        .others
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(DEPTH_HEADER));
    let depth = match (depths.next(), depths.next()) {
        (Some(depth), None) => depth.value.parse().ok(),
        _ => None,
    }
    .ok_or_else(|| invalid("expected one valid wamn-depth"))?;
    if depth >= wamn_event::MAX_DEPTH {
        return Err(invalid("event depth limit reached"));
    }
    Ok(Event {
        message_id,
        source: Some(source.source),
        topic: source.topic,
        depth,
    })
}

pub(super) enum Failure {
    /// A refusal, with its cause if the database caused it.
    Admission(Refusal, Option<DatabaseCause>),
    Handler(wamn_plugin::HandlerFailure),
}

impl Failure {
    pub(super) fn database(step: &'static str, error: &anyhow::Error) -> Self {
        Self::Admission(
            Refusal::Unavailable,
            Some(DatabaseCause::new(step, error.as_ref())),
        )
    }
}

impl From<Refusal> for Failure {
    fn from(value: Refusal) -> Self {
        Self::Admission(value, None)
    }
}

pub(super) fn reject(
    count: u64,
    failure: &Failure,
    target: &str,
    subject: &str,
    message_ids: &[String],
) -> Rejection {
    use Failure::{Admission, Handler};
    use HandlerFailureType as H;
    let target = target.chars().take(MAX_NAME).collect::<String>();
    let mut node_error = None;
    let reason = match failure {
        _ if count > MAX_DELIVERIES => "delivery limit exceeded",
        Admission(refusal, _) => match refusal {
            Refusal::InvalidInput(reason) => reason.as_str(),
            Refusal::IdempotencyConflict => "idempotency conflict",
            Refusal::ActiveRoleRequired => "role not active",
            Refusal::InvalidAuthority => "invalid authority",
            Refusal::PermissionDenied => "permission denied",
            Refusal::LeaseLost => "lease lost",
            Refusal::DeadlineElapsed => "deadline elapsed",
            Refusal::Unavailable => "database unavailable",
        },
        Handler(failure) => match failure.type_ {
            H::Conflict => "idempotency conflict",
            H::Binding => "invalid authority",
            H::DeadlineElapsed => "deadline elapsed",
            H::Database => "database unavailable",
            H::Invocation => "handler invocation failed",
            H::Guest(name) => {
                node_error = Some(name);
                "handler returned an error"
            }
            H::Stopping => "host stopping",
            H::ClaimOpen => "claim still open",
            H::UnknownCommit => "commit outcome unknown",
            H::RolledBack => "commit rolled back",
        },
    };
    let (cause, rollback) = match failure {
        Admission(_, cause) => (cause, None),
        Handler(failure) => (&failure.cause, failure.rollback.as_ref()),
    };
    let step = cause.as_ref().map(|cause| cause.step);
    let fault = cause.as_ref().map(|cause| &cause.fault);
    let sqlstate = fault.and_then(DatabaseFault::sqlstate);
    let error_type = fault.and_then(DatabaseFault::error_type);
    let rollback_sqlstate = rollback.and_then(DatabaseFault::sqlstate);
    let rollback_error_type = rollback.and_then(DatabaseFault::error_type);
    if count < MAX_DELIVERIES
        && !matches!(
            failure,
            Admission(Refusal::InvalidInput(_) | Refusal::IdempotencyConflict, _)
        )
    {
        tracing::warn!(
            ?target,
            count,
            reason,
            node_error,
            step,
            sqlstate,
            error_type,
            rollback_sqlstate,
            rollback_error_type,
            "event delivery attempt failed"
        );
        let delay = 500_u64 << count.saturating_sub(1);
        return Rejection::RetryAfterMs(delay.min(60_000));
    }
    let subject = subject.chars().take(MAX_NAME).collect::<String>();
    let message_id = message_ids
        .first()
        .map(|id| id.chars().take(MAX_MESSAGE_ID).collect::<String>());
    tracing::error!(
        reason,
        node_error,
        step,
        sqlstate,
        error_type,
        rollback_sqlstate,
        rollback_error_type,
        count,
        ?target,
        ?subject,
        ?message_id,
        "ended event delivery"
    );
    Rejection::End
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The fields of one delivery log.
    #[derive(Default, Debug)]
    pub(in super::super) struct Attempt {
        pub count: u64,
        pub reason: String,
        pub node_error: String,
        fields: BTreeMap<&'static str, String>,
    }

    impl Attempt {
        /// The fields that say why the attempt failed, without the reason.
        pub(in super::super) fn cause(&self) -> BTreeMap<&str, &str> {
            self.fields
                .iter()
                .map(|(name, value)| (*name, value.as_str()))
                .filter(|(name, _)| !["message", "target", "count", "reason"].contains(name))
                .collect()
        }

        pub(in super::super) fn contains(&self, value: &str) -> bool {
            self.fields.values().any(|field| field.contains(value))
        }
    }

    impl tracing::field::Visit for Attempt {
        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            if field.name() == "count" {
                self.count = value;
            }
            self.fields.insert(field.name(), value.to_string());
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "reason" {
                self.reason = value.into();
            } else if field.name() == "node_error" {
                self.node_error = value.into();
            }
            self.fields.insert(field.name(), value.into());
        }
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.fields.insert(field.name(), format!("{value:?}"));
        }
    }

    pub(in super::super) struct Attempts(
        pub tokio::sync::mpsc::UnboundedSender<(tracing::Level, Attempt, std::time::Instant)>,
    );

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Attempts {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target().ends_with("workflow::delivery") {
                let mut attempt = Attempt::default();
                event.record(&mut attempt);
                let _ = self.0.send((
                    *event.metadata().level(),
                    attempt,
                    std::time::Instant::now(),
                ));
            }
        }
    }

    #[test]
    fn topic_message_needs_its_subject_one_id_and_one_depth() -> anyhow::Result<()> {
        const SUBJECT: &str = "topic.acme.dev.billing.shop-1.cat.order.done";
        let app = crate::host::workflow::admission::tests::event_app()?;
        let topic = "cat.order.*".parse()?;
        let verify = |subject: &str, headers: &[(&str, &str)]| {
            let headers: Vec<_> = headers
                .iter()
                .map(|(name, value)| wit_run::Header {
                    name: (*name).into(),
                    value: (*value).into(),
                })
                .collect();
            verify_event(&app, &topic, b"text", subject, &headers.into())
        };
        let id = ("Nats-Msg-Id", "id");
        let depth = ("wamn-depth", "15");
        for id in [id, ("nats-msg-id", "id")] {
            let event =
                verify(SUBJECT, &[depth, id]).map_err(|refusal| anyhow::anyhow!("{refusal:?}"))?;
            assert_eq!(event.message_id, "id");
            assert_eq!(event.source, Some(TopicSource::App("shop-1".parse()?)));
            assert_eq!(event.topic, "cat.order.done".parse()?);
            assert_eq!(event.depth, 15);
        }
        let device = TopicSource::Device("plc-1".parse()?);
        let subject = wamn_event::topic_subject(
            &app.org,
            &app.project,
            &app.env,
            &device,
            &"cat.order.done".parse()?,
        );
        let event =
            verify(&subject, &[id, depth]).map_err(|refusal| anyhow::anyhow!("{refusal:?}"))?;
        assert_eq!(event.source, Some(device));
        for subject in [
            "topic.acme.dev.other.shop-1.cat.order.done",
            "topic.acme.prod.billing.shop-1.cat.order.done",
            "topic.acme.dev.billing.Shop.cat.order.done",
            "topic.acme.dev.billing.shop-1.cat.other",
        ] {
            assert!(verify(subject, &[id, depth]).is_err(), "{subject}");
        }
        for headers in [
            &[depth][..],
            &[("Nats-Msg-Id", ""), depth],
            &[id, id, depth],
            &[id, ("NATS-MSG-ID", "id"), depth],
            &[id],
            &[id, depth, depth],
            &[id, depth, ("Wamn-Depth", "15")],
            &[id, ("wamn-depth", "deep")],
            &[id, ("wamn-depth", "16")],
        ] {
            assert!(verify(SUBJECT, headers).is_err(), "{headers:?}");
        }
        Ok(())
    }

    #[test]
    fn authority_and_lease_failures_can_recover() {
        for failure in [
            Refusal::InvalidAuthority,
            Refusal::ActiveRoleRequired,
            Refusal::PermissionDenied,
            Refusal::LeaseLost,
            Refusal::DeadlineElapsed,
        ] {
            assert!(matches!(
                reject(1, &failure.into(), "workflow", "subject", &[]),
                Rejection::RetryAfterMs(500)
            ));
        }
    }

    #[test]
    fn temporary_failures_back_off_until_the_last_delivery() {
        for (count, expected) in [
            (1, 500),
            (2, 1000),
            (3, 2000),
            (4, 4000),
            (5, 8000),
            (6, 16000),
            (7, 32000),
            (8, 60000),
            (31, 60000),
        ] {
            assert!(
                matches!(reject(count, &Refusal::Unavailable.into(), "workflow", "subject", &[]),
                Rejection::RetryAfterMs(ms) if ms == expected)
            );
        }
        for (count, failure) in [
            (1, Refusal::InvalidInput("invalid event".into())),
            (1, Refusal::IdempotencyConflict),
            (32, Refusal::Unavailable),
            (33, Refusal::Unavailable),
        ] {
            assert!(matches!(
                reject(count, &failure.into(), "workflow", "subject", &[]),
                Rejection::End
            ));
        }
    }
}
