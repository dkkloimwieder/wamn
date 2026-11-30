//! Shared Kubernetes transport.

pub mod client;

use std::error::Error as StdError;
use std::fmt;

/// A Kubernetes API failure with operation context and its source.
#[derive(Debug)]
pub struct Error {
    pub type_: Option<ErrorType>,
    pub operation: &'static str,
    pub reference: String,
    source: Box<dyn StdError + Send + Sync>,
}

/// A classified Kubernetes API failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorType {
    /// The process has no in-cluster API endpoint.
    NoCluster,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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
