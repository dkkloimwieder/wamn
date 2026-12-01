//! Reserved platform principals in system and project databases.

/// The reserved principal namespace. A platform principal name is
/// `wamn:<component>`, where the component is kebab-case and carries no action
/// and no version. A project or application cannot create a name with this prefix.
pub const PLATFORM_PRINCIPAL_PREFIX: &str = "wamn:";

/// A platform component that writes under its own principal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformComponent {
    /// Project provisioning. Its row is the first row in a project database.
    Provisioning,
    /// Package application, including operation grants.
    ApplyPackage,
    /// Executor queue delivery and management candidate cases.
    Executor,
    /// The record history retention task, which removes expired log entries.
    AuditRetention,
    /// The identity issuer in the system database.
    IdentityService,
}

impl PlatformComponent {
    /// The kebab-case component name, for example `apply-package`.
    pub const fn as_str(self) -> &'static str {
        match self {
            PlatformComponent::Provisioning => "provisioning",
            PlatformComponent::ApplyPackage => "apply-package",
            PlatformComponent::Executor => "executor",
            PlatformComponent::AuditRetention => "audit-retention",
            PlatformComponent::IdentityService => "identity-service",
        }
    }

    /// The principal name `wamn:<component>`, which `display_name` carries.
    pub fn principal_name(self) -> String {
        format!("{PLATFORM_PRINCIPAL_PREFIX}{}", self.as_str())
    }
}

/// The name of the one `service` user that every environment holds for workflow
/// runs (docs/architecture/execution.md#environment-workflows). Admins grant it
/// roles like any user. The platform grants it none.
pub const WORKFLOW_USER_NAME: &str = "workflow";
