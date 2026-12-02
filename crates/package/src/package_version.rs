//! The exact authored version of a package.

use serde::{Deserialize, Serialize};
use std::fmt;

/// The exact authored version of a package.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PackageVersion(Box<str>);

/// Refusal to parse the exact authored version of a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsePackageVersionError;

impl fmt::Display for ParsePackageVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("package version must be canonical text without operation token separators")
    }
}
impl std::error::Error for ParsePackageVersionError {}

crate::text_name::text_name!(PackageVersion, ParsePackageVersionError, |value| {
    if value.is_empty()
        || value.trim() != value
        || value.as_bytes().contains(&0)
        || value.contains(['@', ':', '/'])
    {
        return Err(ParsePackageVersionError);
    }
});

#[cfg(test)]
mod tests {
    use super::PackageVersion;
    #[test]
    fn parse_package_version() {
        for (input, accepted) in [
            ("1.0.0", true),
            ("1.0.0-dev.habcdef123456", true),
            ("build_1", true),
            ("", false),
            (" 1.0.0", false),
            ("1.0.0 ", false),
            ("1\0.0", false),
            ("1@0", false),
            ("1:0", false),
            ("1/0", false),
        ] {
            assert_eq!(
                input.parse::<PackageVersion>().is_ok(),
                accepted,
                "{input:?}"
            );
        }
    }
}
