//! A package-local module and action written in source form.

use serde::{Deserialize, Serialize};
use std::fmt;

/// A package-local module and action written in source form.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LocalOperation(Box<str>);

/// Refusal to parse a package-local module and action written in source form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseLocalOperationError;

impl fmt::Display for ParseLocalOperationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected a lowercase snake-case module.action identity")
    }
}
impl std::error::Error for ParseLocalOperationError {}

crate::text_name::text_name!(LocalOperation, ParseLocalOperationError, |value| {
    let (module, action) = value.split_once('.').ok_or(ParseLocalOperationError)?;
    if !crate::is_snake_name(module) || !crate::is_snake_name(action) {
        return Err(ParseLocalOperationError);
    }
});

impl std::borrow::Borrow<str> for LocalOperation {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}
#[cfg(test)]
mod tests {
    use super::LocalOperation;
    #[test]
    fn parse_local_operation() {
        for (input, accepted) in [
            ("widget.get", true),
            ("a1.x_y", true),
            ("a_b.c1", true),
            ("", false),
            ("Widget.get", false),
            ("widget", false),
            ("widget.get.more", false),
            ("widget..get", false),
            ("widget._get", false),
            ("widget.get_", false),
            ("widget.get__one", false),
            ("widget-.get", false),
        ] {
            assert_eq!(
                input.parse::<LocalOperation>().is_ok(),
                accepted,
                "{input:?}"
            );
        }
    }
}
