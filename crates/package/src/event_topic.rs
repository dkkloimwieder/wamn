//! Authored Data change subscriptions.

use crate::{PackageName, RowOperation, manifest::source_name::SourceName};
use serde::{
    Deserialize, Serialize,
    de::value::{Error, StrDeserializer},
};
use std::{fmt, str::FromStr};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventTopic {
    pub package: PackageName,
    pub model: SourceName,
    /// None means all row operations.
    pub operation: Option<RowOperation>,
}

impl EventTopic {
    pub fn overlaps(&self, other: &Self) -> bool {
        self.package == other.package
            && self.model == other.model
            && (self.operation.is_none()
                || other.operation.is_none()
                || self.operation == other.operation)
    }

    pub fn matches(&self, package: &PackageName, model: &str, op: RowOperation) -> bool {
        &self.package == package
            && self.model.as_str() == model
            && self.operation.is_none_or(|operation| operation == op)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseEventTopicError;

impl fmt::Display for ParseEventTopicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("only Data change topics <package>.wamn.cdc.<model>.<op> are supported (insert, update, delete or *), other topics are not built yet")
    }
}

impl std::error::Error for ParseEventTopicError {}

impl FromStr for EventTopic {
    type Err = ParseEventTopicError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (package, rest) = value.split_once(".wamn.cdc.").ok_or(ParseEventTopicError)?;
        let (model, op) = rest.split_once('.').ok_or(ParseEventTopicError)?;
        let operation = match op {
            "*" => None,
            _ => Some(
                RowOperation::deserialize(StrDeserializer::<Error>::new(op))
                    .map_err(|_| ParseEventTopicError)?,
            ),
        };
        Ok(Self {
            package: package.parse().map_err(|_| ParseEventTopicError)?,
            model: model.parse().map_err(|_| ParseEventTopicError)?,
            operation,
        })
    }
}

impl fmt::Display for EventTopic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.wamn.cdc.{}.{}",
            self.package,
            self.model,
            self.operation.map_or("*", RowOperation::as_str)
        )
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
            "files.changed",
            "*.wamn.cdc.document.insert",
            "files.wamn.cdc.*.*",
            "files.wamn.cdc.document",
            "files.wamn.cdc.document.read",
            "files.wamn.cdc.document.insert.extra",
        ] {
            assert!(text.parse::<EventTopic>().is_err(), "{text}");
        }
    }
}
