//! Configuration shared by deployments and services.

use serde::{Deserialize, Serialize};

/// The fixed workload HTTP port used by the host and its cluster routes.
pub const HOST_HTTP_PORT: u16 = 9191;

/// A package and its immutable web artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Client {
    #[schemars(with = "String")]
    pub package: wamn_package::PackageName,
    #[schemars(with = "String", regex(pattern = "^sha256:[0-9a-f]{64}$"))]
    pub web: wamn_digest::Digest,
}
