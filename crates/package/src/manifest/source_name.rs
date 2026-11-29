//! The singular snake_case name in authored declarations.

use serde::{Deserialize, Serialize};
use std::fmt;

/// The singular snake_case name in authored declarations.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SourceName(Box<str>);

/// Refusal to parse the singular snake_case name in authored declarations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseSourceNameError;

impl fmt::Display for ParseSourceNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("authored name must be singular snake_case")
    }
}
impl std::error::Error for ParseSourceNameError {}

crate::text_name::text_name!(
    SourceName,
    ParseSourceNameError,
    |value| {
        if !crate::is_snake_name(&value) {
            return Err(ParseSourceNameError);
        }
    },
    text
);

impl From<ParseSourceNameError> for crate::manifest::ManifestError {
    fn from(source: ParseSourceNameError) -> Self {
        Self::with_source(
            crate::manifest::ManifestErrorType::InvalidIdentity,
            "invalid authored name",
            source,
        )
    }
}
impl std::borrow::Borrow<str> for SourceName {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}
impl From<SourceName> for crate::canonical_name::CanonicalName {
    fn from(value: SourceName) -> Self {
        String::from(value)
            .try_into()
            .expect("source names are canonical names")
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn parse_rule() {
        for (input, accepted) in [
            ("a", true),
            ("record_2", true),
            ("type", true),
            ("", false),
            ("A", false),
            ("1a", false),
            ("a-b", false),
            ("a_", false),
            ("a__b", false),
            ("_a", false),
            ("é", false),
            ("a\0b", false),
        ] {
            assert_eq!(
                input.parse::<super::SourceName>().is_ok(),
                accepted,
                "{input:?}"
            );
        }
    }
}
