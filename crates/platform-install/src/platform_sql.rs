//! Statements for system database bootstrap.

/// Record the installation's platform domain if it changed.
pub const UPDATE_PLATFORM_META_SQL: &str = "UPDATE registry.meta SET platform_domain = $1 \
     WHERE platform_domain IS DISTINCT FROM $1";
