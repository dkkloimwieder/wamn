//! Issuer-targeted Ed25519 keys stay inside the system-database signing authority.
//!
//! Rotation publishes and activates in separate commits. Signers hold
//! the issuer row's shared lock until signing completes; lifecycle mutations
//! take its exclusive lock. A committed flip is therefore a signing-cutoff
//! barrier, not an estimate of the last signature. Retirement retains public
//! evidence for the approved 930 seconds without per-token writes.
//! Identity encrypts new keys and decrypts the signing key before a transaction begins.

use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use sqlx::PgConnection as Client;
use sqlx::{Connection as _, Row as _};

use wamn_envelope::encryption::{Encrypted, Envelope, Plaintext};

use wamn_identity_protocol::keys::{PublicSessionKey, SessionJwks, decode_public_key};

use crate::session_token::corrupt_key;
use wamn_authentication::identity_error::{IdentityError, IdentityErrorType};

/// Public overlap after the signing cutoff: 900-second lifetime plus 30 seconds.
pub const KEY_RETENTION_SECONDS: i64 = 930;

/// The maximum public JWKS cache lifetime advertised by identity.
pub const JWKS_CACHE_SECONDS: i64 = 300;
/// Allow thirty seconds beyond cache expiry before a published key signs.
pub const KEY_PUBLICATION_MARGIN_SECONDS: i64 = 30;
/// A key must be published for the full cache lifetime plus the safety margin.
const KEY_PUBLICATION_DELAY_SECONDS: i64 = JWKS_CACHE_SECONDS + KEY_PUBLICATION_MARGIN_SECONDS;

/// Initialize a new issuer with its first key and active pointer in one commit.
pub async fn initialize_session_key(
    client: &mut Client,
    issuer: &str,
    envelope: &Envelope,
) -> Result<(), IdentityError> {
    validate_issuer(issuer)?;
    if session_signing_state_exists(client, issuer).await? {
        return Ok(());
    }
    let (public_key, encrypted_private_key) = generate_session_key(issuer, envelope).await?;
    let mut transaction = client.begin().await.map_err(key_database_error)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(issuer)
        .execute(&mut *transaction)
        .await
        .map_err(key_database_error)?;
    if !session_signing_state_exists(&mut transaction, issuer).await? {
        bind_identity_service(&mut transaction).await?;
        let kid = insert_session_key(
            &mut transaction,
            issuer,
            public_key.as_ref(),
            &encrypted_private_key,
        )
        .await?;
        sqlx::query(
            "INSERT INTO identity.session_signing_state (issuer, active_kid) VALUES ($1, $2::text::uuid)",
        )
        .bind(issuer)
        .bind(kid)
        .execute(&mut *transaction)
        .await
        .map_err(key_database_error)?;
    }
    transaction.commit().await.map_err(key_database_error)
}

async fn session_signing_state_exists(
    client: &mut Client,
    issuer: &str,
) -> Result<bool, IdentityError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM identity.session_signing_state WHERE issuer = $1)",
    )
    .bind(issuer)
    .fetch_one(client)
    .await
    .map_err(key_database_error)
}

/// Check whether the issuer has an active signing generation.
pub async fn active_session_key_exists(
    client: &mut Client,
    issuer: &str,
) -> Result<bool, IdentityError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM identity.session_signing_state s \
         JOIN identity.session_key k ON k.issuer = s.issuer AND k.kid = s.active_kid \
         WHERE s.issuer = $1 AND k.signing_cutoff IS NULL AND k.private_key_envelope IS NOT NULL)",
    )
    .bind(issuer)
    .fetch_one(client)
    .await
    .map_err(key_database_error)
}

async fn generate_session_key(
    issuer: &str,
    envelope: &Envelope,
) -> Result<(<Ed25519KeyPair as KeyPair>::PublicKey, Vec<u8>), IdentityError> {
    let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| {
        IdentityError::new(IdentityErrorType::Entropy, "generate session signing key")
    })?;
    let pair = Ed25519KeyPair::from_pkcs8(document.as_ref()).map_err(|_| corrupt_key())?;
    let public_key = *pair.public_key();
    let context = session_key_context(issuer, public_key.as_ref());
    let encrypted = envelope.encrypt(document.as_ref(), &context).await?;
    let packed = serde_json::to_vec(&encrypted).map_err(|_| corrupt_key())?;
    Ok((public_key, packed))
}

async fn insert_session_key(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    issuer: &str,
    public_key: &[u8],
    encrypted_private_key: &[u8],
) -> Result<String, IdentityError> {
    sqlx::query_scalar(
        "INSERT INTO identity.session_key (issuer, public_key, private_key_envelope) \
         VALUES ($1, $2, $3) RETURNING kid::text",
    )
    .bind(issuer)
    .bind(public_key)
    .bind(encrypted_private_key)
    .fetch_one(&mut **transaction)
    .await
    .map_err(key_database_error)
}

fn session_key_context(issuer: &str, public_key: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&("session-key", issuer, public_key)).expect("serialize session key context")
}

/// A decrypted key that signing must match to the issuer's current key.
#[derive(Debug)]
pub(crate) struct ActiveSessionKey {
    kid: String,
    document: Plaintext,
}

/// Read and decrypt the active signing key before opening a transaction.
///
/// # Errors
///
/// Returns an error if the issuer has no active key or identity cannot read or decrypt it.
pub(crate) async fn read_active_session_key(
    client: &mut Client,
    issuer: &str,
    envelope: &Envelope,
) -> Result<ActiveSessionKey, IdentityError> {
    let row = sqlx::query(
        "SELECT k.kid::text, k.private_key_envelope, k.public_key \
         FROM identity.session_signing_state s \
         JOIN identity.session_key k ON k.issuer = s.issuer AND k.kid = s.active_kid \
         WHERE s.issuer = $1 AND k.signing_cutoff IS NULL",
    )
    .bind(issuer)
    .fetch_optional(client)
    .await
    .map_err(key_database_error)?
    .ok_or_else(|| invalid("issuer has no active session signing key"))?;
    let kid = row.get(0);
    let packed: Option<&[u8]> = row.get(1);
    let encrypted: Encrypted =
        serde_json::from_slice(packed.ok_or_else(corrupt_key)?).map_err(|_| corrupt_key())?;
    let context = session_key_context(issuer, row.get(2));
    let document = envelope.decrypt(&encrypted, &context).await?;
    Ok(ActiveSessionKey { kid, document })
}

async fn activate_session_key_if_current(
    client: &mut Client,
    issuer: &str,
    kid: &str,
    expected: Option<&str>,
) -> Result<(), IdentityError> {
    let mut transaction = client.begin().await.map_err(key_database_error)?;
    bind_identity_service(&mut transaction).await?;
    let active = lock_issuer(&mut transaction, issuer).await?;
    // Scheduled activation must not undo a removal.
    if active.as_deref() != expected {
        transaction.commit().await.map_err(key_database_error)?;
        return Ok(());
    }
    let row = sqlx::query(
        "SELECT signing_cutoff IS NULL AND private_key_envelope IS NOT NULL \
         AND published_at + ($3::bigint * interval '1 second') <= clock_timestamp() \
         FROM identity.session_key WHERE issuer = $1 AND kid::text = $2",
    )
    .bind(issuer)
    .bind(kid)
    .bind(KEY_PUBLICATION_DELAY_SECONDS)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(key_database_error)?;
    if !row.is_some_and(|row| row.get::<bool, _>(0)) {
        return Err(invalid(
            "session activation requires an unretired key published ahead of the JWKS cache lifetime",
        ));
    }
    if let Some(active) = active.as_deref() {
        sqlx::query(
            "UPDATE identity.session_key
             SET signing_cutoff = clock_timestamp(), private_key_envelope = NULL
             WHERE issuer = $1 AND kid::text = $2",
        )
        .bind(issuer)
        .bind(active)
        .execute(&mut *transaction)
        .await
        .map_err(key_database_error)?;
    }
    sqlx::query(
        "UPDATE identity.session_signing_state SET active_kid = $2::text::uuid WHERE issuer = $1",
    )
    .bind(issuer)
    .bind(kid)
    .execute(&mut *transaction)
    .await
    .map_err(key_database_error)?;
    transaction.commit().await.map_err(key_database_error)
}

/// Replace a due or missing active key after the new key has been public for 330 seconds.
/// A session lock serializes schedulers in different identity replicas.
pub async fn rotate_session_keys(
    client: &mut Client,
    issuer: &str,
    interval: std::time::Duration,
    envelope: &Envelope,
) -> Result<(), IdentityError> {
    validate_issuer(issuer)?;
    let seconds =
        i64::try_from(interval.as_secs()).map_err(|_| invalid("invalid signing key interval"))?;
    if seconds == 0 {
        return Err(invalid("signing key interval must be positive"));
    }
    let locked: bool = sqlx::query(sqlx::AssertSqlSafe(
        ("SELECT pg_try_advisory_lock(hashtextextended($1, 0))").to_string(),
    ))
    .bind(issuer)
    .fetch_one(&mut *client)
    .await
    .map_err(key_database_error)?
    .get(0);
    if !locked {
        return Ok(());
    }
    let result: Result<(), IdentityError> = async {
        let due = sqlx::query_scalar::<_, Option<String>>(
            "SELECT s.active_kid::text FROM identity.session_signing_state s
             LEFT JOIN identity.session_key k ON k.issuer = s.issuer AND k.kid = s.active_kid
             WHERE s.issuer = $1 AND (s.active_kid IS NULL OR
                 k.published_at + ($2::bigint * interval '1 second') <= clock_timestamp())",
        )
        .bind(issuer)
        .bind(seconds)
        .fetch_optional(&mut *client)
        .await
        .map_err(key_database_error)?;
        if let Some(expected) = due {
            let pending = sqlx::query_as::<_, (String, bool)>(
                "SELECT kid::text,
                     published_at + ($2::bigint * interval '1 second') <= clock_timestamp()
                 FROM identity.session_key WHERE issuer = $1 AND signing_cutoff IS NULL
                   AND private_key_envelope IS NOT NULL
                   AND kid IS DISTINCT FROM $3::text::uuid
                 ORDER BY published_at ASC LIMIT 1",
            )
            .bind(issuer)
            .bind(KEY_PUBLICATION_DELAY_SECONDS)
            .bind(expected.as_deref())
            .fetch_optional(&mut *client)
            .await
            .map_err(key_database_error)?;
            if let Some((kid, ready)) = pending {
                if ready {
                    activate_session_key_if_current(client, issuer, &kid, expected.as_deref())
                        .await?;
                }
            } else {
                let (public_key, encrypted_private_key) =
                    generate_session_key(issuer, envelope).await?;
                let mut transaction = client.begin().await.map_err(key_database_error)?;
                bind_identity_service(&mut transaction).await?;
                insert_session_key(
                    &mut transaction,
                    issuer,
                    public_key.as_ref(),
                    &encrypted_private_key,
                )
                .await?;
                transaction.commit().await.map_err(key_database_error)?;
            }
        }
        retire_session_keys(client, issuer).await?;
        Ok(())
    }
    .await;
    let unlock = sqlx::query(sqlx::AssertSqlSafe(
        ("SELECT pg_advisory_unlock(hashtextextended($1, 0))").to_string(),
    ))
    .bind(issuer)
    .fetch_one(&mut *client)
    .await
    .map_err(key_database_error);
    result?;
    unlock?;
    Ok(())
}

/// Read only the public projection, excluding keys at their retirement deadline.
pub async fn session_jwks(
    client: &mut sqlx::PgConnection,
    issuer: &str,
) -> Result<SessionJwks, IdentityError> {
    validate_issuer(issuer)?;
    let rows = sqlx::query(
        "SELECT kid::text, public_key FROM identity.session_key \
         WHERE issuer = $1 AND (signing_cutoff IS NULL OR \
             clock_timestamp() < signing_cutoff + ($2::bigint * interval '1 second')) ORDER BY kid",
    )
    .bind(issuer)
    .bind(KEY_RETENTION_SECONDS)
    .fetch_all(&mut *client)
    .await
    .map_err(key_database_error)?;
    let mut keys = Vec::with_capacity(rows.len());
    for row in rows {
        let key = PublicSessionKey::new(row.get(0), row.get::<&[u8], _>(1));
        decode_public_key(&key).map_err(|_| corrupt_key())?;
        keys.push(key);
    }
    Ok(SessionJwks { keys })
}

/// Remove compromised public and private material without activating another key.
///
/// A concurrent signer finishes before this operation commits. An active-key
/// removal leaves the issuer unable to sign until rotation activates a replacement.
pub async fn remove_compromised_session_key(
    client: &mut Client,
    issuer: &str,
    kid: &str,
) -> Result<bool, IdentityError> {
    let mut transaction = client.begin().await.map_err(key_database_error)?;
    bind_identity_service(&mut transaction).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(issuer)
        .execute(&mut *transaction)
        .await
        .map_err(key_database_error)?;
    lock_issuer(&mut transaction, issuer).await?;
    sqlx::query(
        "UPDATE identity.session_signing_state SET active_kid = NULL \
         WHERE issuer = $1 AND active_kid::text = $2",
    )
    .bind(issuer)
    .bind(kid)
    .execute(&mut *transaction)
    .await
    .map(|result| result.rows_affected())
    .map_err(key_database_error)?;
    let removed =
        sqlx::query("DELETE FROM identity.session_key WHERE issuer = $1 AND kid::text = $2")
            .bind(issuer)
            .bind(kid)
            .execute(&mut *transaction)
            .await
            .map(|result| result.rows_affected())
            .map_err(key_database_error)?;
    transaction.commit().await.map_err(key_database_error)?;
    Ok(removed != 0)
}

/// Delete expired keys after the public key set excludes them.
async fn retire_session_keys(client: &mut Client, issuer: &str) -> Result<(), IdentityError> {
    let mut transaction = client.begin().await.map_err(key_database_error)?;
    bind_identity_service(&mut transaction).await?;
    lock_issuer(&mut transaction, issuer).await?;
    sqlx::query(
        "DELETE FROM identity.session_key WHERE issuer = $1 AND \
         clock_timestamp() >= signing_cutoff + ($2::bigint * interval '1 second')",
    )
    .bind(issuer)
    .bind(KEY_RETENTION_SECONDS)
    .execute(&mut *transaction)
    .await
    .map_err(key_database_error)?;
    transaction.commit().await.map_err(key_database_error)
}

// Only this module reads private material. The synchronous message builder runs
// after the shared lock is acquired, so iat is not sampled before a lock wait.
pub(super) async fn sign_message<T>(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    issuer: &str,
    signing_key: &ActiveSessionKey,
    message: impl FnOnce(&str, &jsonwebtoken::EncodingKey) -> Result<T, IdentityError>,
) -> Result<T, IdentityError> {
    let row = sqlx::query(
        "SELECT active_kid::text FROM identity.session_signing_state WHERE issuer = $1 FOR SHARE",
    )
    .bind(issuer)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(key_database_error)?;
    let kid = row
        .and_then(|row| row.get::<Option<String>, _>(0))
        .ok_or_else(|| invalid("issuer has no active session signing key"))?;
    if kid != signing_key.kid {
        return Err(invalid("active session signing key changed before signing"));
    }
    sqlx::query(
        "SELECT 1 FROM identity.session_key \
         WHERE issuer = $1 AND kid::text = $2 AND signing_cutoff IS NULL",
    )
    .bind(issuer)
    .bind(&kid)
    .fetch_one(&mut **transaction)
    .await
    .map_err(key_database_error)?;
    let key = jsonwebtoken::EncodingKey::from_ed_der(signing_key.document.expose());
    message(&kid, &key)
}

/// Bind the identity service as the actor for key changes.
pub(crate) async fn bind_identity_service(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), IdentityError> {
    let actor = wamn_identity_protocol::PlatformComponent::IdentityService.principal_id();
    wamn_postgres::bind_transaction_identity(transaction, &actor, "", "", None, None)
        .await
        .map_err(key_database_error)
}

async fn lock_issuer(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    issuer: &str,
) -> Result<Option<String>, IdentityError> {
    validate_issuer(issuer)?;
    let row = sqlx::query(
        "SELECT active_kid::text FROM identity.session_signing_state WHERE issuer = $1 FOR UPDATE",
    )
    .bind(issuer)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(key_database_error)?;
    row.map(|row| row.get(0)).ok_or_else(|| {
        IdentityError::new(
            IdentityErrorType::NotFound,
            "session issuer is not initialized",
        )
    })
}

fn validate_issuer(issuer: &str) -> Result<(), IdentityError> {
    if issuer.trim().is_empty() {
        return Err(invalid("session issuer must be nonempty"));
    }
    Ok(())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "map_err consumes the database error; only SQLSTATE leaves this boundary"
)]
pub(crate) fn key_database_error(error: sqlx::Error) -> IdentityError {
    // PostgreSQL DETAIL can contain rejected row values, including private
    // PKCS#8 bytes. Retain only the safe SQLSTATE, never the database message.
    IdentityError::new(
        IdentityErrorType::Database,
        format!(
            "session key database operation failed (SQLSTATE {})",
            error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref()
                .unwrap_or("unavailable"),
        ),
    )
}

fn invalid(message: &'static str) -> IdentityError {
    IdentityError::new(IdentityErrorType::InvalidInput, message)
}
