use std::error::Error;
use std::fmt;

/// Stable classification of package refusals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestErrorType {
    InvalidManifest,
    InvalidIdentity,
    UnknownRelation,
    UnknownColumn,
    InvalidModel,
    InvalidOperation,
    InvalidConnection,
    InvalidComponent,
    MissingAuthoredSql,
    UnexpectedAuthoredSql,
    SchemaQualifiedSql,
    DuplicatePath,
}

/// A deterministic package refusal with stable class and object context.
#[derive(Debug)]
pub struct ManifestError {
    type_: ManifestErrorType,
    context: Box<str>,
    object: Option<Box<str>>,
    path: Option<Box<str>>,
    source: Option<Box<dyn Error + Send + Sync + 'static>>,
}

impl ManifestError {
    #[cfg(test)]
    pub(super) fn object(&self) -> Option<&str> {
        self.object.as_deref()
    }

    /// Stable refusal class for callers that must not match display text.
    pub const fn error_type(&self) -> ManifestErrorType {
        self.type_
    }

    /// Package, model, operation, field, or path that caused the refusal.
    pub fn context(&self) -> &str {
        &self.context
    }

    #[doc(hidden)]
    pub fn new(type_: ManifestErrorType, context: impl Into<Box<str>>) -> Self {
        Self {
            type_,
            context: context.into(),
            object: None,
            path: None,
            source: None,
        }
    }

    #[doc(hidden)]
    pub fn for_object(
        type_: ManifestErrorType,
        context: impl Into<Box<str>>,
        object: impl Into<Box<str>>,
    ) -> Self {
        Self {
            type_,
            context: context.into(),
            object: Some(object.into()),
            path: None,
            source: None,
        }
    }

    #[doc(hidden)]
    pub fn for_path(
        type_: ManifestErrorType,
        context: impl Into<Box<str>>,
        path: impl Into<Box<str>>,
    ) -> Self {
        Self {
            type_,
            context: context.into(),
            object: None,
            path: Some(path.into()),
            source: None,
        }
    }

    #[doc(hidden)]
    pub fn with_source(
        type_: ManifestErrorType,
        context: impl Into<Box<str>>,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            type_,
            context: context.into(),
            object: None,
            path: None,
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}: {}", self.type_, self.context)?;
        if let Some(object) = &self.object {
            write!(formatter, " (object: {object})")?;
        }
        if let Some(path) = &self.path {
            write!(formatter, " (path: {path})")?;
        }
        Ok(())
    }
}

impl Error for ManifestError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn Error + 'static))
    }
}

impl From<crate::local_operation::ParseLocalOperationError> for ManifestError {
    fn from(error: crate::local_operation::ParseLocalOperationError) -> Self {
        Self::with_source(ManifestErrorType::InvalidIdentity, error.to_string(), error)
    }
}

impl From<crate::canonical_name::ParseCanonicalNameError> for ManifestError {
    fn from(source: crate::canonical_name::ParseCanonicalNameError) -> Self {
        Self::with_source(
            ManifestErrorType::InvalidIdentity,
            "invalid canonical name",
            source,
        )
    }
}
