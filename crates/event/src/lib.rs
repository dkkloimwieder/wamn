//! Event records and source identity.

pub mod reader;

use serde::{Deserialize, Serialize};

pub use wamn_package::RowOperation as Op;
#[doc(inline)]
pub use wamn_package::event_topic::valid_subject_token;
use wamn_package::event_topic::{EventSource, EventTopic};
use wamn_principal::PrincipalId;

/// The column value was not sent. This implies neither NULL nor a change.
/// Real text with this spelling is indistinguishable from an omitted value.
pub const UNSENT_VALUE: &str = "__wamn_nope";
/// Prefix of the host's transactional message.
pub const TRANSACTION_MESSAGE: &str = "wamn.transaction";
/// An event at this depth starts no workflow run or handler.
pub const MAX_DEPTH: u32 = 16;
/// The header with the depth of the operation that published a topic message.
pub const DEPTH_HEADER: &str = "wamn-depth";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransactionMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<PrincipalId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<wamn_registry::AppName>,
    pub depth: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub traceparent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracestate: Option<String>,
}

/// The stable coordinate of a row within a committed transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CdcIdentity {
    pub system_id: u64,
    pub timeline: u32,
    pub commit_lsn: u64,
    /// Zero-based position among all row changes, before relation filtering.
    pub row_ordinal: u64,
}

/// One captured row. SQL NULL stays null in an image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub op: Op,
    /// Primary key after insertion or before an update or deletion.
    pub key: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<serde_json::Map<String, serde_json::Value>>,
    pub package_id: wamn_package::PackageName,
    #[serde(deserialize_with = "source_name")]
    pub entity: String,
    pub table: String,
    pub identity: CdcIdentity,
    pub txid: u32,
    pub commit_ts: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<PrincipalId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<wamn_registry::AppName>,
    pub depth: u32,
}

/// The broker identity of a captured row in one project environment.
pub fn msg_id(
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
    identity: &CdcIdentity,
) -> String {
    format!(
        "cdc:{project}:{env}:{}:{}:{}:{}",
        identity.system_id, identity.timeline, identity.commit_lsn, identity.row_ordinal
    )
}

/// The subject of one event in its project deployment.
pub fn subject(
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
    package: &wamn_package::PackageName,
    entity: &str,
    op: Op,
) -> String {
    subject_token(org.as_str());
    subject_token(env.as_str());
    subject_token(project.as_str());
    wamn_registry::name::event_subject(
        org,
        project,
        env,
        &format!(
            "{}.{}.{}",
            subject_token(package.as_str()),
            subject_token(entity),
            subject_token(op.as_str())
        ),
    )
}

/// Read the package and model from a row event under a project event prefix.
pub fn parse_subject<'a>(prefix: &str, subject: &'a str) -> Option<(&'a str, &'a str)> {
    let (package, tail) = subject.strip_prefix(prefix)?.split_once('.')?;
    let (model, operation) = tail.split_once('.')?;
    (valid_subject_token(package)
        && valid_subject_token(model)
        && [Op::Insert, Op::Update, Op::Delete]
            .iter()
            .any(|op| op.as_str() == operation))
    .then_some((package, model))
}

/// Return a validated subject token. Callers validate external names at admission.
pub fn subject_token(raw: &str) -> &str {
    assert!(valid_subject_token(raw), "invalid event subject token");
    raw
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn subject_includes_package_before_model() {
        let event = admission_envelope();
        assert_eq!(
            subject(
                &"acme".parse().unwrap(),
                &"app".parse().unwrap(),
                &"dev".parse().unwrap(),
                &event.package_id,
                &event.entity,
                event.op
            ),
            "evt.acme.dev.app.cat.orders.insert"
        );
    }

    #[test]
    fn handler_filters_cover_both_topic_types() {
        for (topic, filter) in [
            (
                "cat.wamn.cdc.orders.insert",
                "evt.acme.dev.app.cat.orders.insert",
            ),
            ("cat.wamn.cdc.orders.*", "evt.acme.dev.app.cat.orders.*"),
            ("cat.order.*.>", "topic.acme.dev.app.*.cat.order.*.>"),
        ] {
            assert_eq!(
                filter_subject(
                    &"acme".parse().unwrap(),
                    &"app".parse().unwrap(),
                    &"dev".parse().unwrap(),
                    &topic.parse().unwrap()
                ),
                filter
            );
        }
    }

    #[test]
    fn topic_subjects_round_trip_and_refuse_other_text() {
        let (org, project, env) = (
            "acme".parse().unwrap(),
            "app".parse().unwrap(),
            "dev".parse().unwrap(),
        );
        for (source, expected_subject) in [
            (
                TopicSource::App("shop-1".parse().unwrap()),
                "topic.acme.dev.app.shop-1.cat.order.done",
            ),
            (
                TopicSource::Device("plc-1".parse().unwrap()),
                "topic.acme.dev.app.edge_plc-1.cat.order.done",
            ),
        ] {
            let expected = TopicSubject {
                source,
                topic: "cat.order.done".parse().unwrap(),
            };
            let subject = topic_subject(&org, &project, &env, &expected.source, &expected.topic);
            assert_eq!(subject, expected_subject);
            assert_eq!(
                parse_topic_subject(&org, &project, &env, &subject),
                Some(expected)
            );
        }
        for other in [
            "evt.acme.dev.app.shop-1.cat.order.done",
            "topic.other.dev.app.shop-1.cat.order.done",
            "topic.acme.prod.app.shop-1.cat.order.done",
            "topic.acme.dev.other.shop-1.cat.order.done",
            "topic.acme.dev.app.*.cat.order.done",
            "topic.acme.dev.app.shop-1.cat.order.*",
            "topic.acme.dev.app.shop-1.cat.>",
            "topic.acme.dev.app.shop-1.cat.wamn.cdc.orders.insert",
            "topic.acme.dev.app.shop-1.cat",
            "topic.acme.dev.app.shop-1",
            "topic.acme.dev.other.edge_plc-1.cat.order.done",
            "topic.acme.dev.app.device_plc-1.cat.order.done",
            "topic.acme.dev.app.edge_plc_1.cat.order.done",
            "topic.acme.dev.app.edge_wamn-plc.cat.order.done",
            "topic.acme.dev.app.edge_.cat.order.done",
        ] {
            assert_eq!(
                parse_topic_subject(&org, &project, &env, other),
                None,
                "{other}"
            );
        }
    }

    #[test]
    fn a_topic_filter_has_a_wildcard_in_the_place_of_the_app_or_device() {
        let (org, project, env) = (
            "acme".parse().unwrap(),
            "app".parse().unwrap(),
            "dev".parse().unwrap(),
        );
        let topic = "cat.order.done".parse().unwrap();
        for (source, token) in [
            (TopicSource::App("shop-1".parse().unwrap()), "shop-1"),
            (TopicSource::Device("plc-1".parse().unwrap()), "edge_plc-1"),
        ] {
            assert_eq!(
                topic_subject(&org, &project, &env, &source, &topic).replace(token, "*"),
                filter_subject(&org, &project, &env, &topic)
            );
        }
    }

    #[test]
    fn device_topic_filter_round_trips_and_refuses_other_text() {
        let expected = DeviceCoordinate {
            org: "acme".parse().unwrap(),
            project: "app".parse().unwrap(),
            env: "dev".parse().unwrap(),
            device: "plc-1".parse().unwrap(),
        };
        let filter = device_topic_filter(
            &expected.org,
            &expected.project,
            &expected.env,
            &expected.device,
        );
        assert_eq!(filter, "topic.acme.dev.app.edge_plc-1.>");
        assert_eq!(parse_device_topic_filter(&filter), Some(expected));
        for other in [
            "evt.acme.dev.app.edge_plc-1.>",
            "topic.acme.dev.app.shop-1.>",
            "topic.acme.dev.app.edge_.>",
            "topic.acme.dev.*.edge_plc-1.>",
            "topic.acme.dev.app.edge_plc-1",
            "topic.acme.dev.app.edge_plc-1.cat.>",
        ] {
            assert_eq!(parse_device_topic_filter(other), None, "{other}");
        }
    }

    #[test]
    fn an_app_name_is_never_the_subject_token_of_a_device() {
        let token = format!("{DEVICE_PREFIX}plc-1");
        assert!(token.parse::<wamn_registry::AppName>().is_err());
    }

    #[test]
    fn event_requires_key_and_depth_and_omits_absent_actor() {
        let body = serde_json::to_value(SourceEvent::Cdc(admission_envelope())).unwrap();
        assert!(body.get("actor").is_none());
        assert!(body.get("app").is_none());
        for field in ["key", "depth"] {
            let mut incomplete = body.clone();
            incomplete.as_object_mut().unwrap().remove(field).unwrap();
            assert!(serde_json::from_value::<SourceEvent>(incomplete).is_err());
        }
    }

    #[test]
    fn transaction_omits_absent_user_and_trace_context() {
        let body = json!({"depth": 0});
        let message: TransactionMessage = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(message).unwrap(), body);
    }

    #[test]
    fn cdc_identity_distinguishes_every_coordinate_and_refuses_old_rows() {
        let identity = CdcIdentity {
            system_id: 1,
            timeline: 2,
            commit_lsn: 42,
            row_ordinal: 0,
        };
        let id = msg_id(&"app".parse().unwrap(), &"dev".parse().unwrap(), &identity);
        for other in [
            CdcIdentity {
                system_id: 2,
                ..identity
            },
            CdcIdentity {
                timeline: 3,
                ..identity
            },
            CdcIdentity {
                commit_lsn: 43,
                ..identity
            },
            CdcIdentity {
                row_ordinal: 1,
                ..identity
            },
        ] {
            assert_ne!(
                id,
                msg_id(&"app".parse().unwrap(), &"dev".parse().unwrap(), &other)
            );
        }
        assert_ne!(
            id,
            msg_id(&"app".parse().unwrap(), &"prod".parse().unwrap(), &identity)
        );
        assert_ne!(
            id,
            msg_id(
                &"other".parse().unwrap(),
                &"dev".parse().unwrap(),
                &identity
            )
        );
        let mut body = serde_json::json!({
            "type":"cdc", "op":"insert", "key":{"id":"7"}, "depth":0, "new":{"id":"7"},
            "package_id":"orders", "entity":"order", "table":"orders",
            "identity":identity, "txid":7, "commit_ts":"2026-07-18T12:00:00Z"
        });
        let SourceEvent::Cdc(envelope) =
            SourceEvent::decode(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert!(
            verified_source_event_id(
                &"app".parse().unwrap(),
                &"dev".parse().unwrap(),
                &envelope,
                &[&id]
            )
            .is_some()
        );
        assert!(
            verified_source_event_id(
                &"app".parse().unwrap(),
                &"dev".parse().unwrap(),
                &envelope,
                &[&id, &id]
            )
            .is_none()
        );
        body.as_object_mut().unwrap().remove("identity");
        body["lsn"] = 42.into();
        assert!(SourceEvent::decode(&serde_json::to_vec(&body).unwrap()).is_err());
    }

    #[test]
    fn source_decoding_requires_an_event_type_and_safe_source_names() {
        assert!(SourceEvent::decode(&serde_json::to_vec(&admission_envelope()).unwrap()).is_err());

        for name in ["", "a.b", "a*", "a b", "a>\n"] {
            assert!(!valid_subject_token(name));
        }
    }

    fn admission_envelope() -> Envelope {
        serde_json::from_value(json!({
            "op": "insert",
            "key": {"id": "7"}, "depth": 0,
            "new": {"id": "7", "status": "ready"},
            "package_id": "cat",
            "entity": "orders",
            "table": "orders",
            "identity": {"system_id": 1, "timeline": 1, "commit_lsn": 42, "row_ordinal": 0},
            "txid": 7,
            "commit_ts": "2026-08-15T12:00:00Z"
        }))
        .unwrap()
    }

    #[test]
    fn source_identity_requires_one_exact_header() {
        let envelope = admission_envelope();
        let expected = msg_id(
            &"app".parse().unwrap(),
            &"dev".parse().unwrap(),
            &envelope.identity,
        );
        assert_eq!(
            verified_source_event_id(
                &"app".parse().unwrap(),
                &"dev".parse().unwrap(),
                &envelope,
                &[&expected]
            )
            .unwrap()
            .as_str(),
            expected
        );
        assert!(
            verified_source_event_id(
                &"app".parse().unwrap(),
                &"dev".parse().unwrap(),
                &envelope,
                &[]
            )
            .is_none()
        );
    }
}

/// A source-event coordinate that matches the delivered NATS identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSourceEventId(String);

impl VerifiedSourceEventId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Accept exactly one `Nats-Msg-Id` matching the envelope's source coordinate.
pub fn verified_source_event_id(
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
    envelope: &Envelope,
    message_ids: &[&str],
) -> Option<VerifiedSourceEventId> {
    let expected = msg_id(project, env, &envelope.identity);
    match message_ids {
        [actual] if *actual == expected => Some(VerifiedSourceEventId(expected)),
        _ => None,
    }
}

/// A decoded event with its source identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceEvent {
    Cdc(Envelope),
}

impl SourceEvent {
    pub fn decode(body: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(body)
    }
}

fn source_name<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let name = String::deserialize(deserializer)?;
    if valid_subject_token(&name) {
        Ok(name)
    } else {
        Err(serde::de::Error::custom("invalid event source name"))
    }
}

/// The single broker filter of a handler subscription. A Topic filter selects all apps of the project.
pub fn filter_subject(
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
    topic: &EventTopic,
) -> String {
    match &topic.source {
        EventSource::DataChange { model, operation } => {
            let op = operation.map_or("*", |op| op.as_str());
            wamn_registry::name::event_subject(
                org,
                project,
                env,
                &format!("{}.{model}.{op}", topic.package),
            )
        }
        EventSource::Topic(_) => format!(
            "{}*.{topic}",
            wamn_registry::name::topic_prefix(org, project, env)
        ),
    }
}

/// Marks the name of an edge device in the place of the app. An app name cannot contain `_`.
const DEVICE_PREFIX: &str = "edge_";

/// The publisher of a topic message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopicSource {
    App(wamn_registry::AppName),
    Device(wamn_registry::DeviceName),
}

/// The publisher and the exact topic of one published message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicSubject {
    pub source: TopicSource,
    pub topic: EventTopic,
}

/// The subject of one published message. The topic comes from [`EventTopic::exact_topic`].
pub fn topic_subject(
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
    source: &TopicSource,
    topic: &EventTopic,
) -> String {
    let prefix = wamn_registry::name::topic_prefix(org, project, env);
    match source {
        TopicSource::App(app) => format!("{prefix}{app}.{topic}"),
        TopicSource::Device(device) => format!("{prefix}{DEVICE_PREFIX}{device}.{topic}"),
    }
}

/// Read a subject of [`topic_subject`]. Each other text gives None.
pub fn parse_topic_subject(
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
    subject: &str,
) -> Option<TopicSubject> {
    let (source, topic) = subject
        .strip_prefix(&wamn_registry::name::topic_prefix(org, project, env))?
        .split_once('.')?;
    Some(TopicSubject {
        source: match source.strip_prefix(DEVICE_PREFIX) {
            Some(device) => TopicSource::Device(device.parse().ok()?),
            None => TopicSource::App(source.parse().ok()?),
        },
        topic: EventTopic::exact_topic(topic).ok()?,
    })
}

/// One edge device and the project deployment that it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCoordinate {
    pub org: wamn_registry::OrgId,
    pub project: wamn_registry::ProjectId,
    pub env: wamn_registry::EnvName,
    pub device: wamn_registry::DeviceName,
}

/// The filter of all topic subjects that one edge device can publish.
pub fn device_topic_filter(
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
    device: &wamn_registry::DeviceName,
) -> String {
    format!(
        "{}{DEVICE_PREFIX}{device}.>",
        wamn_registry::name::topic_prefix(org, project, env)
    )
}

/// Read a filter of [`device_topic_filter`]. Each other text gives None.
pub fn parse_device_topic_filter(filter: &str) -> Option<DeviceCoordinate> {
    let mut tokens = filter.split('.').skip(1);
    let (org, env, project, device) = (
        tokens.next()?.parse().ok()?,
        tokens.next()?.parse().ok()?,
        tokens.next()?.parse().ok()?,
        tokens.next()?.strip_prefix(DEVICE_PREFIX)?.parse().ok()?,
    );
    // The comparison covers the first token and the text after the device.
    (device_topic_filter(&org, &project, &env, &device) == filter).then_some(DeviceCoordinate {
        org,
        project,
        env,
        device,
    })
}
