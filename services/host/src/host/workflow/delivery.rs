//! Settlement policy for Data change deliveries.

use super::wit_run::Rejection;

pub(super) const MAX_DELIVERIES: u64 = 32;

// Bound each name to one NATS control line and the CDC ID to its decimal coordinates.
const MAX_NAME: usize = 4096;
const MAX_MESSAGE_ID: usize =
    3 + 6 + 2 * wamn_registry::identifiers::MAX_PROJECT_ID_LEN + 3 * 20 + 10;

pub(super) fn reject(
    count: u64,
    temporary: bool,
    target: &str,
    subject: &str,
    message_ids: &[String],
) -> Rejection {
    if temporary && count < MAX_DELIVERIES {
        let delay = 500_u64 << count.saturating_sub(1);
        return Rejection::RetryAfterMs(delay.min(60_000));
    }
    let target = target.chars().take(MAX_NAME).collect::<String>();
    let subject = subject.chars().take(MAX_NAME).collect::<String>();
    let message_id = message_ids
        .first()
        .map(|id| id.chars().take(MAX_MESSAGE_ID).collect::<String>());
    tracing::error!(?target, ?subject, ?message_id, "ended Data change delivery");
    Rejection::End
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_failures_back_off_until_the_last_delivery() {
        for (count, expected) in [(1, 500), (2, 1000), (7, 32000), (8, 60000), (31, 60000)] {
            assert!(matches!(reject(count, true, "workflow", "subject", &[]),
                Rejection::RetryAfterMs(ms) if ms == expected));
        }
        for (count, temporary) in [(1, false), (32, true), (33, true)] {
            assert!(matches!(
                reject(count, temporary, "workflow", "subject", &[]),
                Rejection::End
            ));
        }
    }
}
