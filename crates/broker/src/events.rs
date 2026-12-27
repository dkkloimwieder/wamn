//! Native broker declarations for one event environment.

use std::{num::NonZeroU32, time::Duration};

use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, pull};
use async_nats::jetstream::stream::{self, Compression, RetentionPolicy, StorageType};
use wamn_registry::{Triple, name};

/// One event batch holds at most four MiB.
pub const EVENT_MAX_PULL_BYTES: i64 = 4 * 1024 * 1024;

/// File storage limit in bytes for each event stream of a project.
pub const EVENT_STREAM_MAX_BYTES: u32 = 256 * 1024 * 1024;
pub(crate) const EVENT_LIFETIME: Duration = Duration::from_hours(7 * 24);

/// Declare the source stream.
pub fn source_stream_config(
    target: &Triple,
    nats_members: NonZeroU32,
    age: Option<Duration>,
) -> stream::Config {
    let (org, project, env) = (&target.org, &target.project, &target.env);
    stream_config(
        name::stream_name(org, project, env),
        name::stream_subjects(org, project, env),
        nats_members,
        age,
    )
}

/// Declare the Topic stream.
pub fn topic_stream_config(
    target: &Triple,
    nats_members: NonZeroU32,
    age: Option<Duration>,
) -> stream::Config {
    let (org, project, env) = (&target.org, &target.project, &target.env);
    stream_config(
        name::topic_stream_name(org, project, env),
        name::topic_stream_subjects(org, project, env),
        nats_members,
        age,
    )
}

/// Declare one event stream with explicit broker defaults.
fn stream_config(
    name: String,
    subjects: String,
    nats_members: NonZeroU32,
    age: Option<Duration>,
) -> stream::Config {
    stream::Config {
        name,
        subjects: vec![subjects],
        storage: StorageType::File,
        num_replicas: nats_members.get() as usize,
        retention: if age.is_some() {
            RetentionPolicy::Limits
        } else {
            RetentionPolicy::Interest
        },
        duplicate_window: wamn_event::reader::CDC_DUPLICATE_WINDOW,
        max_consumers: -1,
        max_messages: -1,
        max_bytes: i64::from(EVENT_STREAM_MAX_BYTES),
        max_age: age.unwrap_or(EVENT_LIFETIME),
        discard: stream::DiscardPolicy::Old,
        max_messages_per_subject: -1,
        max_message_size: -1,
        compression: Some(Compression::None),
        ..Default::default()
    }
}

/// Declare the existing bounded event delivery policy.
pub fn event_consumer_config(
    durable: &str,
    filter_subject: &str,
    ack_wait: Duration,
    max_deliver: u32,
) -> pull::Config {
    pull::Config {
        name: Some(durable.into()),
        durable_name: Some(durable.into()),
        ack_policy: AckPolicy::Explicit,
        deliver_policy: DeliverPolicy::All,
        filter_subject: filter_subject.into(),
        ack_wait,
        max_deliver: i64::from(max_deliver),
        max_ack_pending: 64,
        max_batch: 64,
        max_bytes: EVENT_MAX_PULL_BYTES,
        max_waiting: 1,
        ..Default::default()
    }
}

/// Compare the fields the declaration owns in the declared and observed streams.
///
/// The declaration owns every field that decides what enters the stream, how
/// long it stays, how it is stored and replicated, and how it is read. It owns
/// these fields also where the builder leaves them at their off default, so a
/// foreign source or a changed delivery policy still refuses.
///
/// The declaration does not own annotations: `metadata` (NATS 2.11 and later
/// add their own `_nats.*` keys), `description`, `template_owner`, and
/// `placement`. It does not own the NATS 2.11 and 2.12 fields either:
/// `pause_until`, `subject_delete_marker_ttl`,
/// `allow_message_schedules`, `allow_message_ttl` and
/// `allow_message_counter`. The declaration never sets them. The destructure
/// names every field, so a new upstream field needs a decision here before the
/// crate builds.
pub fn stream_config_matches(expected: &stream::Config, actual: &stream::Config) -> bool {
    let stream::Config {
        name,
        max_bytes,
        max_messages,
        max_messages_per_subject,
        discard,
        discard_new_per_subject,
        subjects,
        retention,
        max_consumers,
        max_age,
        max_message_size,
        storage,
        num_replicas,
        no_ack,
        duplicate_window,
        template_owner: _,
        sealed,
        description: _,
        allow_rollup,
        deny_delete,
        deny_purge,
        republish,
        allow_direct,
        mirror_direct,
        mirror,
        sources,
        metadata: _,
        subject_transform,
        compression,
        consumer_limits,
        first_sequence,
        placement: _,
        persist_mode,
        pause_until: _,
        allow_message_ttl: _,
        subject_delete_marker_ttl: _,
        allow_atomic_publish,
        allow_message_schedules: _,
        allow_message_counter: _,
    } = expected;
    *name == actual.name
        && *max_bytes == actual.max_bytes
        && *max_messages == actual.max_messages
        && *max_messages_per_subject == actual.max_messages_per_subject
        && *discard == actual.discard
        && *discard_new_per_subject == actual.discard_new_per_subject
        && *subjects == actual.subjects
        && *retention == actual.retention
        && *max_consumers == actual.max_consumers
        && *max_age == actual.max_age
        && *max_message_size == actual.max_message_size
        && *storage == actual.storage
        && *num_replicas == actual.num_replicas
        && *no_ack == actual.no_ack
        && *allow_atomic_publish == actual.allow_atomic_publish
        && *duplicate_window == actual.duplicate_window
        && *sealed == actual.sealed
        && *allow_rollup == actual.allow_rollup
        && *deny_delete == actual.deny_delete
        && *deny_purge == actual.deny_purge
        && *republish == actual.republish
        && *allow_direct == actual.allow_direct
        && *mirror_direct == actual.mirror_direct
        && *mirror == actual.mirror
        && *sources == actual.sources
        && *subject_transform == actual.subject_transform
        && *compression == actual.compression
        && *consumer_limits == actual.consumer_limits
        && *first_sequence == actual.first_sequence
        && *persist_mode == actual.persist_mode
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_nats::jetstream::stream::{DiscardPolicy, Republish, Source, SubjectTransform};

    #[test]
    fn source_stream_has_one_replica_per_nats_member() {
        let target = Triple::new(
            "acme".parse().unwrap(),
            "dev".parse().unwrap(),
            "widgets".parse().unwrap(),
        );
        for count in [1, 3] {
            let nats_members = NonZeroU32::new(count).unwrap();
            assert_eq!(
                source_stream_config(&target, nats_members, None).num_replicas,
                count as usize
            );
        }
    }

    #[test]
    fn source_comparison_refuses_foreign_inputs_and_changed_delivery_policy() {
        let expected = source_stream_config(
            &Triple::new(
                "acme".parse().unwrap(),
                "dev".parse().unwrap(),
                "widgets".parse().unwrap(),
            ),
            NonZeroU32::MIN,
            None,
        );
        assert!(stream_config_matches(&expected, &expected.clone()));
        let foreign = Source {
            name: "foreign".into(),
            ..Default::default()
        };
        let changed = [
            stream::Config {
                allow_atomic_publish: true,
                ..expected.clone()
            },
            stream::Config {
                sources: Some(vec![foreign.clone()]),
                ..expected.clone()
            },
            stream::Config {
                mirror: Some(foreign),
                ..expected.clone()
            },
            stream::Config {
                subjects: vec!["evt.acme.dev.*.>".into()],
                ..expected.clone()
            },
            stream::Config {
                subject_transform: Some(SubjectTransform {
                    source: ">".into(),
                    destination: "foreign.>".into(),
                }),
                ..expected.clone()
            },
            stream::Config {
                republish: Some(Republish {
                    source: ">".into(),
                    destination: "foreign.>".into(),
                    headers_only: false,
                }),
                ..expected.clone()
            },
            stream::Config {
                retention: RetentionPolicy::WorkQueue,
                ..expected.clone()
            },
            stream::Config {
                discard: DiscardPolicy::New,
                ..expected.clone()
            },
            stream::Config {
                no_ack: true,
                ..expected.clone()
            },
            stream::Config {
                max_messages: 1,
                ..expected.clone()
            },
            stream::Config {
                allow_rollup: true,
                ..expected.clone()
            },
            stream::Config {
                allow_direct: true,
                ..expected.clone()
            },
            stream::Config {
                duplicate_window: Duration::from_secs(1),
                ..expected.clone()
            },
            stream::Config {
                num_replicas: expected.num_replicas + 1,
                ..expected.clone()
            },
        ];
        for actual in changed {
            assert!(!stream_config_matches(&expected, &actual), "{actual:?}");
        }
    }
}
