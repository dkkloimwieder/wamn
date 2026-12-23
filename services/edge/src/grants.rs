//! Read edge role permissions from the local bundle's `grants.json`.
//!
//! Platform and device calls take permissions from their own configured role.

use std::collections::{BTreeMap, BTreeSet};

use wamn_edge_document::ServingManifest;
use wamn_edge_document::edge_bundle::{EdgeGrants, GRANTS_FILE_NAME};
use wamn_role::RoleName;

use anyhow::Context as _;

/// The permissions of each role, validated against one release.
#[derive(Clone, Debug)]
pub struct Grants {
    roles: BTreeMap<String, BTreeSet<String>>,
}

impl Grants {
    /// Parse `grants.json` for `manifest`.
    ///
    /// Refuses a role that is not a canonical slug and a permission that no
    /// operation in the release requires.
    pub fn parse(bytes: &[u8], manifest: &ServingManifest) -> anyhow::Result<Self> {
        let document: EdgeGrants =
            serde_json::from_slice(bytes).with_context(|| format!("parse {GRANTS_FILE_NAME}"))?;
        let required: BTreeSet<&str> = manifest
            .components
            .iter()
            .flat_map(|component| component.descriptor.operations.values())
            .filter_map(|operation| operation.registered_operation.as_ref())
            .map(wamn_package::registered_operation::RegisteredOperation::as_str)
            .collect();
        for (role, permissions) in &document.roles {
            anyhow::ensure!(
                role.parse::<RoleName>()
                    .is_ok_and(|parsed| parsed.as_str() == role),
                "{GRANTS_FILE_NAME} names invalid role {role:?}"
            );
            if let Some(permission) = permissions
                .iter()
                .find(|permission| !required.contains(permission.as_str()))
            {
                anyhow::bail!(
                    "{GRANTS_FILE_NAME} grants {permission} to {role}, and no operation in the \
                     release requires it"
                );
            }
        }
        Ok(Self {
            roles: document.roles,
        })
    }

    pub(crate) fn has_role(&self, role: &str) -> bool {
        self.roles.contains_key(role)
    }

    /// The permissions that `roles` hold together. An unknown role holds none.
    pub fn permissions(&self, roles: &[impl AsRef<str>]) -> BTreeSet<String> {
        roles
            .iter()
            .filter_map(|role| self.roles.get(role.as_ref()))
            .flatten()
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_can_have_no_permissions() {
        let grants = Grants {
            roles: BTreeMap::from([("viewer".into(), BTreeSet::new())]),
        };
        assert!(grants.has_role("viewer"));
        assert!(!grants.has_role("unknown"));
    }
}
