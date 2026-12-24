//! Topics that event handlers subscribe to and components publish.

use crate::{PackageName, RowOperation, manifest::source_name::SourceName};
use serde::{
    Deserialize, Serialize,
    de::value::{Error, StrDeserializer},
};
use std::{fmt, str::FromStr};

/// The maximum length of a Topic name, package included.
const MAX_TOPIC_LENGTH: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventTopic {
    pub package: PackageName,
    pub source: EventSource,
}

/// What a topic names within its package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventSource {
    DataChange {
        model: SourceName,
        /// None means all row operations.
        operation: Option<RowOperation>,
    },
    /// The checked text after the package, for example `order.*`.
    Topic(Box<str>),
}

impl EventTopic {
    /// Parse the name of one published message: a Topic without wildcards.
    pub fn exact_topic(value: &str) -> Result<Self, ParseEventTopicError> {
        let topic: Self = value.parse()?;
        match &topic.source {
            EventSource::Topic(name) if !name.contains(['*', '>']) => Ok(topic),
            _ => Err(ParseEventTopicError),
        }
    }

    /// Whether one message can match both topics. An exact name overlaps each pattern that it matches.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.package == other.package
            && match (&self.source, &other.source) {
                (
                    EventSource::DataChange { model, operation },
                    EventSource::DataChange {
                        model: other_model,
                        operation: other_operation,
                    },
                ) => {
                    model == other_model
                        && (operation.is_none()
                            || other_operation.is_none()
                            || operation == other_operation)
                }
                (EventSource::Topic(topic), EventSource::Topic(other)) => {
                    topics_overlap(topic, other)
                }
                _ => false,
            }
    }

    /// Whether this topic selects one Data change.
    pub fn matches(&self, package: &PackageName, model: &str, op: RowOperation) -> bool {
        &self.package == package
            && matches!(
                &self.source,
                EventSource::DataChange { model: name, operation }
                    if name.as_str() == model && operation.is_none_or(|operation| operation == op)
            )
    }
}

fn topics_overlap(left: &str, right: &str) -> bool {
    let (mut left, mut right) = (left.split('.'), right.split('.'));
    loop {
        match (left.next(), right.next()) {
            (None, None) | (Some(">"), Some(_)) | (Some(_), Some(">")) => return true,
            (Some(a), Some(b)) if a == b || a == "*" || b == "*" => {}
            _ => return false,
        }
    }
}

/// Whether a name is one exact broker token.
pub fn valid_subject_token(raw: &str) -> bool {
    !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseEventTopicError;

impl fmt::Display for ParseEventTopicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "expected a Data change topic <package>.wamn.cdc.<model>.<op> (insert, update, delete or *) \
             or a Topic <package>.<topic> with at most {MAX_TOPIC_LENGTH} characters. \
             Each part of <topic> uses letters, digits, _ and -, and the first part is never \"wamn\". \
             Only a handler can use wildcards: * is one part, and > at the end is the rest"
        )
    }
}

impl std::error::Error for ParseEventTopicError {}

impl FromStr for EventTopic {
    type Err = ParseEventTopicError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (package, rest) = value.split_once('.').ok_or(ParseEventTopicError)?;
        let source = if rest.split('.').next() == Some("wamn") {
            data_change(rest)?
        } else {
            if value.len() > MAX_TOPIC_LENGTH || !valid_topic(rest) {
                return Err(ParseEventTopicError);
            }
            EventSource::Topic(rest.into())
        };
        Ok(Self {
            package: package.parse().map_err(|_| ParseEventTopicError)?,
            source,
        })
    }
}

fn data_change(rest: &str) -> Result<EventSource, ParseEventTopicError> {
    let (model, op) = rest
        .strip_prefix("wamn.cdc.")
        .and_then(|rest| rest.split_once('.'))
        .ok_or(ParseEventTopicError)?;
    let operation = match op {
        "*" => None,
        _ => Some(
            RowOperation::deserialize(StrDeserializer::<Error>::new(op))
                .map_err(|_| ParseEventTopicError)?,
        ),
    };
    Ok(EventSource::DataChange {
        model: model.parse().map_err(|_| ParseEventTopicError)?,
        operation,
    })
}

fn valid_topic(topic: &str) -> bool {
    let mut parts = topic.split('.').peekable();
    while let Some(part) = parts.next() {
        let valid = match part {
            "*" => true,
            ">" => parts.peek().is_none(),
            _ => valid_subject_token(part),
        };
        if !valid {
            return false;
        }
    }
    true
}

impl fmt::Display for EventTopic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.source {
            EventSource::DataChange { model, operation } => write!(
                f,
                "{}.wamn.cdc.{model}.{}",
                self.package,
                operation.map_or("*", RowOperation::as_str)
            ),
            EventSource::Topic(topic) => write!(f, "{}.{topic}", self.package),
        }
    }
}

impl Serialize for EventTopic {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for EventTopic {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_change_topics() {
        let insert: EventTopic = "files.wamn.cdc.document.insert".parse().unwrap();
        for (text, matches) in [
            ("files.wamn.cdc.document.*", true),
            ("files.wamn.cdc.document.insert", true),
            ("files.wamn.cdc.document.update", false),
            ("files.wamn.cdc.document.delete", false),
            ("files.wamn.cdc.folder.*", false),
            ("other.wamn.cdc.document.*", false),
        ] {
            let topic: EventTopic = serde_json::from_value(text.into()).unwrap();
            assert_eq!(serde_json::to_value(&topic).unwrap(), text);
            assert_eq!(
                topic.matches(&insert.package, "document", RowOperation::Insert),
                matches
            );
            assert_eq!(topic.overlaps(&insert), matches);
            assert_eq!(insert.overlaps(&topic), matches);
        }
        for text in [
            "*.wamn.cdc.document.insert",
            "files.wamn.cdc.*.*",
            "files.wamn.cdc.document",
            "files.wamn.cdc.document.read",
            "files.wamn.cdc.document.insert.extra",
        ] {
            assert!(text.parse::<EventTopic>().is_err(), "{text}");
        }
    }

    #[test]
    fn topic_names() {
        let longest = format!("files.{}", "a".repeat(194));
        for (text, exact) in [
            ("files.changed", true),
            ("files.a.wamn", true),
            ("files.wamn-x.B_2", true),
            ("files.WAMN", true),
            ("files.a.wamn.cdc.document.insert", true),
            (longest.as_str(), true),
            ("files.*", false),
            ("files.>", false),
            ("files.*.b.>", false),
        ] {
            let topic: EventTopic = serde_json::from_value(text.into()).unwrap();
            assert!(matches!(topic.source, EventSource::Topic(_)), "{text}");
            assert_eq!(serde_json::to_value(&topic).unwrap(), text);
            assert_eq!(EventTopic::exact_topic(text).is_ok(), exact, "{text}");
        }
        assert!(EventTopic::exact_topic("files.wamn.cdc.document.insert").is_err());
        for text in [
            "files",
            "files.",
            ".changed",
            "files..a",
            "files.a.",
            "files.a*",
            "files.>.a",
            "files.a b",
            "files.\u{e9}",
            "*.changed",
            ">",
            "Files.changed",
            "wamn.changed",
            "files.wamn",
            "files.wamn.other",
            "files.wamn.*",
            "files.wamn.>",
            &format!("{longest}a"),
        ] {
            assert!(text.parse::<EventTopic>().is_err(), "{text}");
        }
    }

    #[test]
    fn topic_overlaps() {
        for (left, right, overlaps) in [
            ("files.a", "files.a", true),
            ("files.a", "files.b", false),
            ("files.a", "other.a", false),
            ("files.a.>", "files.a", false),
            ("files.a.>", "files.a.>", true),
            ("files.a.>", "files.a.*.c", true),
            ("files.a.>", "files.b.>", false),
            ("files.*.b", "files.a.*", true),
            ("files.>", "files.*", true),
            ("files.a.*", "files.a.b.c", false),
            ("files.*.c.>", "files.a.*.d", true),
            ("files.>", "files.wamn.cdc.document.*", false),
        ] {
            let [a, b]: [EventTopic; 2] = [left, right].map(|text| text.parse().unwrap());
            assert_eq!(a.overlaps(&b), overlaps, "{left} {right}");
            assert_eq!(b.overlaps(&a), overlaps, "{right} {left}");
        }
    }
}
