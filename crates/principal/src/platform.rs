//! Reserved platform principals in system and project databases.

use crate::PrincipalId;

const PROJECT_SCHEMA: &[u8] = include_bytes!("../../../deploy/sql/app-schema.sql");
const SYSTEM_SCHEMA: &[u8] = include_bytes!("../../../deploy/sql/system-schema.sql");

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
    /// Components seeded in each project database.
    pub const ALL: [PlatformComponent; 4] = [
        PlatformComponent::Provisioning,
        PlatformComponent::ApplyPackage,
        PlatformComponent::Executor,
        PlatformComponent::AuditRetention,
    ];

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

    /// Return the principal UUID from the SQL seed row.
    pub const fn principal_id(self) -> PrincipalId {
        match self {
            Self::Provisioning => const { component_id(PROJECT_SCHEMA, Self::Provisioning) },
            Self::ApplyPackage => const { component_id(PROJECT_SCHEMA, Self::ApplyPackage) },
            Self::Executor => const { component_id(PROJECT_SCHEMA, Self::Executor) },
            Self::AuditRetention => const { component_id(PROJECT_SCHEMA, Self::AuditRetention) },
            Self::IdentityService => const { component_id(SYSTEM_SCHEMA, Self::IdentityService) },
        }
    }
}

/// The name of the one `service` user that every environment holds for workflow
/// runs (docs/architecture/execution.md#environment-workflows). Admins grant it
/// roles like any user. The platform grants it none.
pub const WORKFLOW_USER_NAME: &str = "workflow";

/// Return the UUID of the workflow user from the project seed row.
pub const fn workflow_user_id() -> PrincipalId {
    const { seed_id(PROJECT_SCHEMA, "", WORKFLOW_USER_NAME) }
}

const fn component_id(sql: &[u8], component: PlatformComponent) -> PrincipalId {
    seed_id(sql, PLATFORM_PRINCIPAL_PREFIX, component.as_str())
}

// Seed rows start with the name and UUID as text literals.
const fn seed_id(mut sql: &[u8], prefix: &str, name: &str) -> PrincipalId {
    let mut in_seeds = false;
    while let [_, rest @ ..] = sql {
        if in_seeds
            && let [b'(', b'\'', row @ ..] = sql
            && let Some((row_prefix, row)) = row.split_at_checked(prefix.len())
            && equal_bytes(row_prefix, prefix.as_bytes())
            && let Some((row_name, [b'\'', b',', b' ', b'\'', id @ ..])) =
                row.split_at_checked(name.len())
            && equal_bytes(row_name, name.as_bytes())
            && let Some((id, [b'\'', b',' | b')', ..])) = id.split_at_checked(36)
            && let Ok(id) = uuid::Uuid::try_parse_ascii(id)
        {
            return PrincipalId(id);
        }
        sql = match sql {
            [b'-', b'-', comment @ ..] => after_byte(comment, b'\n'),
            [b'/', b'*', comment @ ..] => after_block_comment(comment),
            [quote @ (b'\'' | b'"'), literal @ ..] => after_byte(literal, *quote),
            [b'F', ..] if starts_with(sql, b"FROM (VALUES -- Principal seed rows.") => {
                in_seeds = true;
                rest
            }
            [b')', ..] if in_seeds && starts_with(sql, b") AS seed(") => break,
            _ => rest,
        };
    }
    panic!("missing or invalid principal UUID in SQL seed rows");
}

const fn after_byte(mut bytes: &[u8], delimiter: u8) -> &[u8] {
    while let [byte, rest @ ..] = bytes {
        if *byte == delimiter {
            return rest;
        }
        bytes = rest;
    }
    bytes
}

const fn after_block_comment(mut sql: &[u8]) -> &[u8] {
    let mut depth = 1;
    loop {
        sql = match sql {
            [b'/', b'*', rest @ ..] => {
                depth += 1;
                rest
            }
            [b'*', b'/', rest @ ..] => {
                depth -= 1;
                if depth == 0 {
                    return rest;
                }
                rest
            }
            [_, rest @ ..] => rest,
            [] => panic!("unclosed block comment in principal seed SQL"),
        };
    }
}

const fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    match bytes.split_at_checked(prefix.len()) {
        Some((start, _)) => equal_bytes(start, prefix),
        None => false,
    }
}

const fn equal_bytes(left: &[u8], right: &[u8]) -> bool {
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}
