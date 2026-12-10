//! CloudNativePG managed roles for project databases.

use serde::Serialize;
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::HOST_PLATFORM_POOL_MAX_SIZE;
use wamn_registry::name::project_login_certificate;

use crate::platform_env::HostCapacity;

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
pub(crate) fn limits(capacity: HostCapacity) -> impl Iterator<Item = RoleLimit> {
    WorkloadRoleFamily::ALL
        .into_iter()
        .map(move |family| RoleLimit {
            name: family.login_name(),
            acl_role: family.acl_role(),
            connections: match family {
                WorkloadRoleFamily::App => app_connection_limit(capacity),
                WorkloadRoleFamily::Platform => {
                    u64::from(capacity.host_pods.unsigned_abs())
                        * HOST_PLATFORM_POOL_MAX_SIZE as u64
                        + 4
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

/// Every host pod may open its whole guest pool to the project database.
pub(crate) fn app_connection_limit(capacity: HostCapacity) -> u64 {
    u64::from(capacity.host_pods.unsigned_abs())
        * u64::from(capacity.guest_pool_size.unsigned_abs())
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
