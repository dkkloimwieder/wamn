//! Compose the operation plugin with the host's stores.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use wamn_authentication::authorization::Authorization;
use wamn_blobstore::client::ObjectStorage;
use wamn_postgres::{SqlError, WamnPostgres};

use crate::{PgError, blobstore::result_signing::WorkloadFiles};

/// Host plugin for guest and native operations over PostgreSQL.
pub struct OperationHost {
    pub(super) capture: crate::capture::Throttle,
    pub(super) store: Arc<WamnPostgres>,
    pub(super) topic_sender: Option<Arc<crate::TopicSender>>,
    pub(super) file_workloads: RwLock<HashMap<String, Arc<WorkloadFiles>>>,
    pub(super) file_storage: Arc<ObjectStorage>,
    pub(super) authorization: Arc<Authorization>,
    pub(super) ingress_memory_bytes: usize,
    pub(super) operation_metrics: super::operation::OperationMetrics,
    pub(super) operation_workloads:
        RwLock<HashMap<String, Arc<super::operation::OperationWorkload>>>,
    /// The single invocation and workload authority registry.
    pub scopes: Arc<wamn_engine::invocation_scope::InvocationScopes>,
}

impl std::fmt::Debug for OperationHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OperationHost")
            .finish_non_exhaustive()
    }
}

impl OperationHost {
    /// Use the host's operation, authorization, and file stores.
    pub fn new(
        store: Arc<WamnPostgres>,
        authorization: Arc<Authorization>,
        ingress_memory_bytes: u64,
        file_storage: Arc<ObjectStorage>,
    ) -> Self {
        Self {
            store,
            topic_sender: None,
            capture: crate::capture::Throttle::default(),
            authorization,
            ingress_memory_bytes: usize::try_from(ingress_memory_bytes).unwrap_or(usize::MAX),
            file_storage,
            file_workloads: RwLock::default(),
            operation_metrics: super::operation::OperationMetrics::default(),
            operation_workloads: RwLock::default(),
            scopes: Arc::default(),
        }
    }

    /// Publish topic messages through `sender`. Without a sender, each publish call is refused.
    #[must_use]
    pub fn with_topic_sender(mut self, sender: Arc<crate::TopicSender>) -> Self {
        self.topic_sender = Some(sender);
        self
    }

    /// Release the file routes and scopes of a stopped workload.
    pub(super) fn clear_component_identity(&self, workload_id: &str) {
        self.unregister_file_routes(workload_id);
        self.scopes.revoke_workload(workload_id);
        self.operation_workloads
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|scope, entry| {
                entry.workload.as_ref() != workload_id && !scope.starts_with(workload_id)
            });
    }

    /// Read the current caller for one workflow node.
    ///
    /// Admission or lease selection sets `is_workflow_user` for the run.
    /// The project platform login reads the run role for the workflow user.
    /// The guest login reads the current grants for other principals.
    /// Return `None` if the principal is inactive or cannot use the role.
    pub async fn workflow_node_caller(
        &self,
        project: &wamn_registry::ProjectId,
        project_env_key: &wamn_registry::ProjectEnvKey,
        principal_id: &wamn_identity_protocol::PrincipalId,
        is_workflow_user: bool,
        role: &str,
    ) -> anyhow::Result<Option<wamn_app::ingress::AuthenticatedCaller>> {
        if is_workflow_user {
            use wamn_app::ingress::{AuthenticatedCaller, CredentialType};
            let permissions = self
                .authorization
                .workflow_role_permissions(project, principal_id, role)
                .await?;
            return Ok(permissions.map(|permissions| {
                AuthenticatedCaller::new(
                    wamn_identity_protocol::WORKFLOW_USER_NAME
                        .parse()
                        .expect("fixed workflow caller"),
                    *principal_id,
                    CredentialType::QueuedService,
                    role == wamn_identity_protocol::ADMIN_ROLE,
                    permissions.into_iter().collect(),
                    Some(role.into()),
                )
            }));
        }
        let grants = self
            .authorization
            .guest_principal_grants(project, project_env_key, principal_id)
            .await
            .map_err(|error| {
                if matches!(
                    error.downcast_ref::<SqlError>(),
                    Some(SqlError::ConnectionUnavailable)
                ) {
                    PgError::ConnectionUnavailable.into()
                } else {
                    error
                }
            })?;
        Ok(grants
            .active
            .then(|| wamn_authority::auth_cache::role_caller(principal_id, role, &grants.roles))
            .flatten())
    }
}
