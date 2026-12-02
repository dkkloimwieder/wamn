//! Closed provisioning vocabulary for identity-bound workload logins.

use crate::AuthorityClass;

/// Project database login families.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadRoleFamily {
    App,
    Migration,
    Platform,
}

impl WorkloadRoleFamily {
    /// Every family, in declaration order, for project login provisioning.
    pub const ALL: [Self; 3] = [Self::App, Self::Migration, Self::Platform];

    /// Stable NOLOGIN group role inherited by this family.
    pub const fn acl_role(self) -> &'static str {
        match self {
            Self::App => AuthorityClass::GuestSql.acl_role(),
            Self::Migration | Self::Platform => wamn_role::PLATFORM_ROLE,
        }
    }

    /// Fixed login in each project's Cluster.
    pub const fn login_name(self) -> &'static str {
        match self {
            Self::App => wamn_role::APP_LOGIN,
            Self::Migration => wamn_role::MIGRATION_ROLE,
            Self::Platform => wamn_role::PLATFORM_LOGIN,
        }
    }

    /// The filename stem for this family's connection file in the project Secret.
    pub fn component_stem(self) -> String {
        let role = match self {
            Self::App => return "guest-sql".to_owned(),
            Self::Migration => wamn_role::MIGRATION_ROLE,
            Self::Platform => self.acl_role(),
        };
        role.trim_start_matches("wamn_").replace('_', "-")
    }
}
