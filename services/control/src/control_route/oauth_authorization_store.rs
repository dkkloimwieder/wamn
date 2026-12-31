//! Transaction-scoped storage for encrypted OAuth authorization state.

use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;
use wamn_envelope::encryption::Encrypted;
use wamn_identity_protocol::PrincipalId;

/// Build the encryption context for the pending authorization's PKCE verifier.
pub(super) fn verifier_context(state: &str) -> Vec<u8> {
    serde_json::to_vec(&("oauth-verifier", state)).expect("serialize OAuth verifier context")
}

pub(super) async fn find(
    database: &mut PgConnection,
    state: &str,
    caller: PrincipalId,
) -> sqlx::Result<Option<(Uuid, i64)>> {
    sqlx::query_as(
        "SELECT connection_id,generation FROM platform.oauth_authorization
         WHERE state=$1 AND created_by=$2",
    )
    .bind(state)
    .bind(Uuid::from(caller))
    .fetch_optional(database)
    .await
}

/// Authorization state read under a row lock for a single callback.
pub(super) struct LockedAuthorization {
    pub connection: Uuid,
    pub generation: i64,
    pub verifier: Encrypted,
    pub unexpired: bool,
}

#[derive(FromRow)]
struct AuthorizationRow {
    connection_id: Uuid,
    generation: i64,
    code_verifier: Vec<u8>,
    wrapped_key: Vec<u8>,
    nonce: Vec<u8>,
    key_id: String,
    unexpired: bool,
}

/// Store the encrypted verifier with the current connection generation for ten minutes.
///
/// # Errors
/// Returns an error if the authorization state cannot be stored.
pub(super) async fn insert(
    connection: &mut PgConnection,
    state: &str,
    connection_id: Uuid,
    generation: i64,
    verifier: &Encrypted,
    caller: PrincipalId,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO platform.oauth_authorization(state,connection_id,generation,code_verifier,wrapped_key,nonce,key_id,created_by,expires_at) \
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,clock_timestamp()+interval '10 minutes')")
        .bind(state).bind(connection_id).bind(generation).bind(&verifier.ciphertext)
        .bind(&verifier.wrapped_key).bind(&verifier.nonce).bind(&verifier.key_id)
        .bind(Uuid::from(caller)).execute(connection).await?;
    Ok(())
}

/// Lock the authorization row for this callback transaction, if it exists.
///
/// # Errors
/// Returns an error if the row cannot be locked or decoded.
pub(super) async fn lock(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &str,
    caller: PrincipalId,
) -> Result<Option<LockedAuthorization>, sqlx::Error> {
    let row = sqlx::query_as::<_, AuthorizationRow>(
        "SELECT connection_id,generation,code_verifier,wrapped_key,nonce,key_id,expires_at>clock_timestamp() AS unexpired \
         FROM platform.oauth_authorization WHERE state=$1 AND created_by=$2 FOR UPDATE",
    )
    .bind(state)
    .bind(Uuid::from(caller))
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(row.map(|row| LockedAuthorization {
        connection: row.connection_id,
        generation: row.generation,
        verifier: Encrypted {
            ciphertext: row.code_verifier,
            wrapped_key: row.wrapped_key,
            nonce: row.nonce,
            key_id: row.key_id,
        },
        unexpired: row.unexpired,
    }))
}

#[derive(FromRow)]
pub(super) struct CallbackConnection {
    pub name: String,
    pub active_generation: i64,
    pub auth_type: String,
    pub parameters: Value,
    pub credential_id: Option<Uuid>,
}

/// Lock the pending state’s live connection before locking the state itself.
///
/// # Errors
/// Returns an error if the database cannot read or lock the connection.
pub(super) async fn lock_connection(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &str,
    caller: PrincipalId,
) -> Result<Option<CallbackConnection>, sqlx::Error> {
    sqlx::query_as(
        "SELECT c.name,c.active_generation,c.auth_type,g.parameters,g.credential_id
         FROM platform.connection c
         JOIN platform.connection_generation g ON (g.connection_id,g.generation)=(c.id,c.active_generation)
         WHERE c.id=(SELECT connection_id FROM platform.oauth_authorization WHERE state=$1 AND created_by=$2)
           AND c.active FOR NO KEY UPDATE OF c",
    )
    .bind(state)
    .bind(Uuid::from(caller))
    .fetch_optional(&mut **transaction)
    .await
}

/// Delete the authorization state inside the transaction that uses it.
///
/// # Errors
/// Returns an error if the state cannot be deleted.
pub(super) async fn delete(
    connection: &mut PgConnection,
    state: &str,
    caller: PrincipalId,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "DELETE FROM platform.oauth_authorization
         WHERE state=$1 AND created_by=$2 AND expires_at>clock_timestamp()",
    )
    .bind(state)
    .bind(Uuid::from(caller))
    .execute(connection)
    .await?;
    Ok(result.rows_affected() == 1)
}
