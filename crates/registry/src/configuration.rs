//! Artifact pins shared by deployments and web routing.

use serde::{Deserialize, Serialize};

/// A package and its immutable web artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Client {
    #[schemars(with = "String")]
    pub package: wamn_package::PackageName,
    #[schemars(with = "String", regex(pattern = "^sha256:[0-9a-f]{64}$"))]
    pub web: wamn_digest::Digest,
}
