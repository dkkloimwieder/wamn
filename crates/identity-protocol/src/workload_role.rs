//! Closed provisioning vocabulary for identity-bound workload logins.

use crate::AuthorityClass;

/// Project database login families.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadRoleFamily {
    App,
    Query,
    Migration,
    Platform,
}

impl WorkloadRoleFamily {
    /// Every family, in declaration order.
    ///
    /// `wamn-0h0g.22.16` makes this THE DRIVER rather than a convenience:
    /// provisioning's flag set, action dispatch and Secret naming are all
    /// derived by walking it, so an admitted family reaches every one of them
    /// without a list anywhere being appended to by hand.
    pub const ALL: [Self; 4] = [Self::App, Self::Query, Self::Migration, Self::Platform];

    /// Stable NOLOGIN group role inherited by this family.
    pub const fn acl_role(self) -> &'static str {
        match self {
            Self::App => AuthorityClass::GuestSql.acl_role(),
            Self::Query => AuthorityClass::DynamicSql.acl_role(),
            Self::Migration | Self::Platform => wamn_role::PLATFORM_ROLE,
        }
    }

    /// Fixed login in each project's Cluster.
    pub const fn login_name(self) -> &'static str {
        match self {
            Self::App => wamn_role::APP_LOGIN,
            Self::Query => wamn_role::QUERY_LOGIN,
            Self::Migration => wamn_role::MIGRATION_ROLE,
            Self::Platform => wamn_role::PLATFORM_LOGIN,
        }
    }

    /// Stable role name used in labels.
    pub const fn login_prefix(self) -> &'static str {
        match self {
            Self::Migration => wamn_role::MIGRATION_ROLE,
            _ => self.acl_role(),
        }
    }

    /// Exact identity class used to derive login identities.
    pub const fn identity_type(self) -> WorkloadRoleIdentityType {
        match self {
            Self::App | Self::Query | Self::Migration | Self::Platform => {
                WorkloadRoleIdentityType::ProjectEnvKey
            } // Identity follows the RESOURCE PLANE, not the consumer's home: these
              // credentials reach the CONTROL database (`wamn-0h0g.13.63`).
              // One credential per org on the control database; `provision-org`
              // creates it (owner ruling of 2026-09-30 on `wamn-a40n.2`).
        }
    }

    /// The family's operator-facing name, in the hyphenated convention.
    ///
    /// DERIVED from the stable ACL role, not tabulated beside it: the two are
    /// one vocabulary, and a table would be a second place to append a family
    /// to. The wildcard arm is what makes an admitted family reach every
    /// derived flag, Secret prefix and message without an edit here.
    pub fn label(self) -> String {
        self.login_prefix()
            .trim_start_matches("wamn_")
            .replace('_', "-")
    }

    /// The stem this family's provisioning flags and Secret name are built from.
    ///
    /// Equal to [`Self::label`] except where an operator-facing name was frozen
    /// before the role vocabulary settled. `App` is the guest-SQL family, and
    /// its flags and Secret have always said `guest`.
    pub fn cli_stem(self) -> String {
        match self {
            Self::App => "guest".to_string(),
            _ => self.label(),
        }
    }

    /// This family's `app.kubernetes.io/component` label value, less the
    /// `-credentials` suffix every workload Secret shares.
    pub fn component_stem(self) -> String {
        match self {
            // Frozen before the family vocabulary settled on `app`.
            Self::App => "guest-sql".to_string(),
            _ => self.cli_stem(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadRoleIdentityType {
    ProjectEnvKey,
    ProjectEnv,
    Control,
    /// One org on the control database.
    Org,
}
