//! A closed set of authorities for selecting credentials.
//!
//! Only trusted host code and operator-owned workload bindings select a class.
//! The type provides no parser.

use std::fmt;

/// Which authority a trusted caller acts under when it selects a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthorityClass {
    /// Project component `wamn:postgres` imports.
    GuestSql,
    /// All host platform work, including retention.
    Platform,
}

impl AuthorityClass {
    /// Every authority class, in declaration order.
    pub const ALL: [Self; 2] = [Self::GuestSql, Self::Platform];

    /// The stable NOLOGIN ACL role this authority's generations inherit.
    pub const fn acl_role(self) -> &'static str {
        match self {
            Self::GuestSql => wamn_role::APP_ROLE,
            Self::Platform => wamn_role::PLATFORM_ROLE,
        }
    }

    /// Stable label for cache keys, telemetry and error text.
    ///
    /// One-way by design: no inverse exists, so a label can never be turned
    /// back into a class. See the module doc.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GuestSql => "guest-sql",
            Self::Platform => "platform",
        }
    }
}

impl fmt::Display for AuthorityClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
