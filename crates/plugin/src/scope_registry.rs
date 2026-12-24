//! Operation identity and transaction authority stored in invocation scopes.

use std::sync::Arc;

use crate::OperationTransaction;
use wamn_app::app_config::AppConfig;
use wamn_connection::connection::ConnectionInvocation;
use wamn_connection::invocation::ReleaseContext;
use wamn_engine::invocation_scope::InvocationScopes;
use wamn_postgres::{INVALID_IDENTITY, SessionIdentity, SqlError, valid_runner, valid_schema};
use wamn_registry::DEFAULT_PROJECT;

pub fn validate_context(
    identity: &SessionIdentity,
    context: &ReleaseContext,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        identity.project_env_key.as_ref()
            == Some(&wamn_registry::name::project_env_key(
                &context.release.org,
                &context.release.project,
                &context.release.env
            ))
            && identity.project.as_ref() == Some(context.connections.project())
            && identity.app.as_ref() == Some(&context.release.app),
        "invocation application authority mismatch"
    );
    Ok(())
}

/// SQL authority retained through commit and result signing.
#[derive(Debug, Default)]
pub struct Authority {
    pub identity: SessionIdentity,
    /// The deployed application, absent for a platform call.
    pub(crate) app: Option<Arc<AppConfig>>,
    pub workflow_run: Option<String>,
    pub depth: u32,
    pub transaction: Option<OperationTransaction>,
    pub wal_position: Option<String>,
    pub(crate) read: bool,
    /// The operation sent an HTTP request or a topic message and lost the answer.
    pub(crate) outcome_unknown: bool,
}

/// Register the project_env_key identity for a component id from workload bind.
pub(crate) fn set_project_env_key(
    scopes: &InvocationScopes,
    component_id: &str,
    project_env_key: &wamn_registry::ProjectEnvKey,
) {
    scopes.update::<Authority, _>(component_id, |record| {
        record.identity.project_env_key = Some(project_env_key.clone());
    });
}

pub(super) fn project_env_key_for(
    scopes: &InvocationScopes,
    component_id: &str,
) -> Option<wamn_registry::ProjectEnvKey> {
    scopes
        .read::<Authority, _>(component_id, |record| {
            record.identity.project_env_key.clone()
        })
        .flatten()
}

/// Register the component's project from the workload's `wamn.project` setting.
/// If the setting is absent, the plugin uses the default project.
pub fn set_project(
    scopes: &InvocationScopes,
    component_id: &str,
    project: &wamn_registry::ProjectId,
) {
    scopes.update::<Authority, _>(component_id, |record| {
        record.identity.project = Some(project.clone());
    });
}

pub(super) fn project_for(
    scopes: &InvocationScopes,
    component_id: &str,
) -> wamn_registry::ProjectId {
    scopes
        .read::<Authority, _>(component_id, |record| record.identity.project.clone())
        .flatten()
        .unwrap_or_else(|| (*DEFAULT_PROJECT).clone())
}

pub(super) fn current_depth(scopes: &InvocationScopes, component_id: &str) -> u32 {
    scopes
        .read::<Authority, _>(component_id, |record| record.depth)
        .unwrap_or_default()
}

pub(super) fn current_run_for(scopes: &InvocationScopes, component_id: &str) -> Option<String> {
    if active_read(scopes, component_id) {
        return None;
    }
    scopes
        .read::<Authority, _>(component_id, |record| record.workflow_run.clone())
        .flatten()
}

/// The invocation currently bound to one pooled instance.
#[must_use]
pub fn invocation(scopes: &InvocationScopes, component_id: &str) -> Option<ConnectionInvocation> {
    crate::invocation::invocation(scopes, component_id)
}

/// Look up the session identity by the supplied invocation scope ID.
///
/// Return `None` if the scope has no identity with a project environment key.
pub fn session_identity(scopes: &InvocationScopes, component_id: &str) -> Option<SessionIdentity> {
    scopes
        .read::<Authority, _>(component_id, |record| record.identity.clone())
        .filter(|identity| identity.project_env_key.is_some())
}

pub(super) fn require_sql_identity(
    scopes: &InvocationScopes,
    component_id: &str,
) -> Result<SessionIdentity, SqlError> {
    session_identity(scopes, component_id).ok_or_else(|| {
        tracing::warn!(
            component_id,
            "wamn:postgres call from component with no project_env_key identity"
        );
        SqlError::QueryError((
            INVALID_IDENTITY.to_owned(),
            "no project_env_key identity configured for this component".to_string(),
        ))
    })
}

/// Whether the active operation uses a read transaction.
pub(super) fn active_read(scopes: &InvocationScopes, scope: &str) -> bool {
    scopes
        .read::<Authority, _>(scope, |record| record.read)
        .unwrap_or(false)
}

/// Record that an outside call of `scope` was sent and got no answer.
pub(crate) fn set_outcome_unknown(scopes: &InvocationScopes, scope: &str) {
    scopes.update_existing::<Authority, _>(scope, |record| record.outcome_unknown = true);
}

/// Bind `transaction` as the operation transaction of `scope`.
///
/// # Errors
///
/// Fails when `scope` already has one.
pub fn bind_operation_transaction(
    scopes: &InvocationScopes,
    scope: &str,
    transaction: &OperationTransaction,
) -> anyhow::Result<()> {
    scopes
        .update_existing::<Authority, _>(scope, |record| {
            anyhow::ensure!(
                record.transaction.is_none(),
                "operation-transaction-scope-already-bound"
            );
            record.transaction = Some(transaction.clone());
            Ok(())
        })
        .unwrap_or_else(|| Err(anyhow::anyhow!("invocation scope was revoked")))
}

/// Drop the binding of `scope`. The transaction stays open for its owner.
pub fn revoke_operation_transaction(scopes: &InvocationScopes, scope: &str) {
    let transaction =
        scopes.update_existing::<Authority, _>(scope, |record| record.transaction.take());
    drop(transaction);
}

pub(super) fn operation_transaction_for(
    scopes: &InvocationScopes,
    scope: &str,
) -> Option<OperationTransaction> {
    scopes
        .read::<Authority, _>(scope, |record| record.transaction.clone())
        .flatten()
}

pub(crate) fn validate_identity(identity: &SessionIdentity) -> anyhow::Result<()> {
    anyhow::ensure!(
        identity.project_env_key.is_some(),
        "project environment identity is absent"
    );
    anyhow::ensure!(
        identity.schema.as_deref().is_none_or(valid_schema),
        "invalid schema"
    );
    anyhow::ensure!(
        identity.runner.as_deref().is_none_or(valid_runner),
        "invalid runner"
    );
    anyhow::ensure!(
        identity.role.as_deref().is_none_or(|role| role
            .parse::<wamn_role::RoleName>()
            .is_ok_and(|parsed| parsed.as_str() == role)),
        "invalid role"
    );
    Ok(())
}
