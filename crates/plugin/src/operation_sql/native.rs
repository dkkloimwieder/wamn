//! Authorized Postgres transactions for native callers.

use anyhow::Context as _;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_identity_protocol::{AuthorityClass, PrincipalId};
use wamn_package::canonical_name::CanonicalName;
use wamn_postgres::{
    BoundIdentity, ConnectionGuard, TransactionIdentity, WamnPostgres, open_executor_transaction,
    prepare_identity, run_executor_transaction,
};
use wamn_registry::ProjectId;

use crate::run_store::{LeaseError, executor_commit_error, executor_open_error};

use super::identity::finish_transaction;

/// Write through the executor pool in one transaction. The callback must not end it.
pub async fn executor_write<T, E>(
    postgres: &WamnPostgres,
    project: &wamn_registry::ProjectId,
    write: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<T, E>,
) -> Result<T, E>
where
    E: From<LeaseError>,
{
    let connection = open_executor_transaction(postgres, project, Some("wamn_run"), false)
        .await
        .map_err(|error| E::from(executor_open_error(error)))?;
    run_executor_transaction(connection, write, |error| {
        E::from(executor_commit_error(error))
    })
    .await
}

/// The identity for an administration transaction.
#[derive(Debug)]
pub struct AdministrationCaller<'a> {
    principal: &'a PrincipalId,
    role: Option<&'a str>,
}

impl<'a> From<&'a AuthenticatedCaller> for AdministrationCaller<'a> {
    fn from(caller: &'a AuthenticatedCaller) -> Self {
        Self {
            principal: caller.principal_id(),
            role: caller.active_role(),
        }
    }
}

impl<'a> From<&'a PrincipalId> for AdministrationCaller<'a> {
    fn from(principal: &'a PrincipalId) -> Self {
        Self {
            principal,
            role: None,
        }
    }
}

/// Check out an administration connection and prepare its transaction identity.
pub async fn prepare_administration<'a>(
    postgres: &WamnPostgres,
    project: &ProjectId,
    caller: impl Into<AdministrationCaller<'a>>,
    operation: &CanonicalName,
) -> anyhow::Result<(ConnectionGuard, BoundIdentity)> {
    let (connection, policy) = postgres
        .checkout_platform(project)
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let connection = ConnectionGuard::new(connection);
    let caller = caller.into();
    let identity = TransactionIdentity {
        principal: Some(caller.principal),
        role: caller.role,
        operation: Some(operation),
        ..TransactionIdentity::default()
    };
    let identity = prepare_identity(
        AuthorityClass::Platform,
        false,
        &identity,
        policy.statement_timeout_ms,
    )
    .context("prepare the host route transaction identity")?;
    Ok((connection, identity))
}

/// Run the callback with the caller’s authority and settle its transaction.
///
/// # Errors
/// Returns a session error if opening or settling the transaction fails.
pub async fn administration_transaction<'a, T, E>(
    postgres: &WamnPostgres,
    project: &ProjectId,
    caller: impl Into<AdministrationCaller<'a>>,
    operation: &CanonicalName,
    work: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<T, E>,
) -> anyhow::Result<Result<T, E>> {
    let (mut session, identity) =
        prepare_administration(postgres, project, caller, operation).await?;
    let result = run_administration_transaction(session.connection(), &identity, work).await?;
    session.repool();
    Ok(result)
}

/// Run an administration transaction on a connection and keep its session locks.
/// Drop the connection guard if the transaction cannot start or end.
pub async fn run_administration_transaction<T, E>(
    connection: &mut sqlx::PgConnection,
    identity: &BoundIdentity,
    work: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<T, E>,
) -> anyhow::Result<Result<T, E>> {
    identity
        .bind(connection)
        .await
        .context("begin the host route transaction")?;
    let result = work(connection).await;
    let end = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
    finish_transaction(connection, end)
        .await
        .context("end the host route transaction")?;
    Ok(result)
}
