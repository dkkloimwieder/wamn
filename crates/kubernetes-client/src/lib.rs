//! Shared Kubernetes transport and credential Secret storage.

pub mod client;
pub mod kubernetes;
pub mod kubernetes_api {
    pub use crate::client::KubernetesApi;
}

use std::error::Error as StdError;
use std::fmt;

/// A store failure with operation context and its source.
#[derive(Debug)]
pub struct Error {
    pub type_: Option<ErrorType>,
    pub operation: &'static str,
    pub reference: String,
    source: Box<dyn StdError + Send + Sync>,
}

/// A classified failure at the credential-store boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorType {
    /// The process has no in-cluster API endpoint.
    NoCluster,
    /// The project chart has not created the credential Secret.
    ProjectCredentialSecretMissing,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.type_ == Some(ErrorType::ProjectCredentialSecretMissing) {
            return write!(
                f,
                "the project chart has not created credential Secret {}",
                self.reference
            );
        }
        write!(
            f,
            "{} Kubernetes operation on {} failed",
            self.operation, self.reference
        )
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Attach operation context to a Kubernetes API failure.
pub fn failure(
    operation: &'static str,
    reference: &str,
    source: impl Into<Box<dyn StdError + Send + Sync>>,
) -> Error {
    Error {
        type_: None,
        operation,
        reference: reference.to_owned(),
        source: source.into(),
    }
}

#[cfg(test)]
mod tests;
