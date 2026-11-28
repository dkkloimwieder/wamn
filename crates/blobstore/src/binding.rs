//! Refuse an unauthorized storage binding.

/// A storage refusal before a client or container is exposed.
#[derive(Debug)]
pub struct BindingError(());

impl BindingError {
    /// Refuse a binding whose authority cannot be established.
    pub fn unauthorized() -> Self {
        Self(())
    }
}

impl core::fmt::Display for BindingError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("storage credential: blobstore binding refused")
    }
}

impl std::error::Error for BindingError {}
