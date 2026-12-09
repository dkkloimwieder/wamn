//! CloudNativePG managed roles for project databases.

use serde::Serialize;
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::HOST_PLATFORM_POOL_MAX_SIZE;
use wamn_registry::name::project_login_certificate;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectRole {
    name: &'static str,
    certificate_secret: String,
    connection_limit: u64,
    in_roles: [&'static str; 1],
    inherit: bool,
    replication: bool,
}

/// Each role's limit, including the extra platform connections used outside the host.
pub(crate) fn limits(replicas: u32, guest_pool_size: u32) -> impl Iterator<Item = RoleLimit> {
    WorkloadRoleFamily::ALL
        .into_iter()
        .map(move |family| RoleLimit {
            name: family.login_name(),
            acl_role: family.acl_role(),
            connections: match family {
                WorkloadRoleFamily::App => app_connection_limit(replicas, guest_pool_size),
                WorkloadRoleFamily::Platform => {
                    u64::from(replicas) * HOST_PLATFORM_POOL_MAX_SIZE as u64 + 4
                }
                WorkloadRoleFamily::Migration => 4,
            },
            replication: false,
        })
        .chain(std::iter::once(RoleLimit {
            name: wamn_role::CDC_LOGIN,
            acl_role: wamn_role::CHECKPOINT_ROLE,
            connections: 4,
            replication: true,
        }))
}

pub(crate) fn app_connection_limit(replicas: u32, guest_pool_size: u32) -> u64 {
    u64::from(replicas) * u64::from(guest_pool_size)
}

pub(crate) struct RoleLimit {
    name: &'static str,
    acl_role: &'static str,
    pub(crate) connections: u64,
    replication: bool,
}

impl RoleLimit {
    pub(crate) fn chart_role(self, database: &str) -> ProjectRole {
        ProjectRole {
            name: self.name,
            certificate_secret: project_login_certificate(database, self.name),
            connection_limit: self.connections,
            in_roles: [self.acl_role],
            inherit: !self.replication,
            replication: self.replication,
        }
    }
}
