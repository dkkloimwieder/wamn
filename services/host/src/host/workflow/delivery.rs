//! Settlement policy for Data change deliveries.

use super::{Refusal, wit_run::Rejection};
use wamn_event::{SourceEvent, VerifiedSourceEventId};

const MAX_DELIVERIES: u64 = 32;

// Bound each name to one NATS control line and the CDC ID to its decimal coordinates.
const MAX_NAME: usize = 4096;
const MAX_MESSAGE_ID: usize =
    3 + 6 + 2 * wamn_registry::identifiers::MAX_PROJECT_ID_LEN + 3 * 20 + 10;

/// A successful final attempt is accepted. Later deliveries never start work.
pub(super) fn start(count: u64, service: super::BoundService) -> super::BoundService {
    let (plugin, workload) = service?;
    if count > MAX_DELIVERIES || plugin.drain.is_draining() {
        return Err(Refusal::Unavailable);
    }
    Ok((plugin, workload))
}

pub(super) fn verify(
    app: &wamn_app::app_config::AppConfig,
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

pub(super) fn reject(
    count: u64,
    failure: &Refusal,
    target: &str,
    subject: &str,
    message_ids: &[String],
) -> Rejection {
    let reason = match failure {
        Refusal::InvalidInput(reason) => reason.as_str(),
        Refusal::IdempotencyConflict => "idempotency conflict",
        _ if count >= MAX_DELIVERIES => "delivery limit reached",
        _ => {
            let delay = 500_u64 << count.saturating_sub(1);
            return Rejection::RetryAfterMs(delay.min(60_000));
        }
    };
    let target = target.chars().take(MAX_NAME).collect::<String>();
    let subject = subject.chars().take(MAX_NAME).collect::<String>();
    let message_id = message_ids
        .first()
        .map(|id| id.chars().take(MAX_MESSAGE_ID).collect::<String>());
    tracing::error!(
        reason,
        ?target,
        ?subject,
        ?message_id,
        "ended Data change delivery"
    );
    Rejection::End
}

#[cfg(test)]
mod tests {
    use super::*;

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
                reject(1, &failure, "workflow", "subject", &[]),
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
                matches!(reject(count, &Refusal::Unavailable, "workflow", "subject", &[]),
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
                reject(count, &failure, "workflow", "subject", &[]),
                Rejection::End
            ));
        }
    }
}
