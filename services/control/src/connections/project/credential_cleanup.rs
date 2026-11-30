//! Find credential versions that control can remove.

use sqlx::Row as _;
use uuid::Uuid;
use wamn_connection::project_connections::store::CredentialReference;

const RETIRED_CREDENTIALS_SQL: &str = "SELECT k.ref,k.version FROM platform.credential k JOIN platform.connection c ON c.id=k.connection_id JOIN platform.connection_generation active ON (active.connection_id,active.generation)=(c.id,c.active_generation) JOIN LATERAL (SELECT max(generation) AS generation FROM platform.connection_generation WHERE connection_id=c.id AND credential_id=k.id) last_use ON true JOIN LATERAL (SELECT created_at FROM platform.connection_generation WHERE connection_id=c.id AND generation>last_use.generation ORDER BY generation LIMIT 1) successor ON true WHERE active.credential_id IS DISTINCT FROM k.id AND successor.created_at<now()-interval '5 minutes'";
const UNPUBLISHED_BATCH_SIZE: i64 = 64;

/// Find one batch of expired versions that no project transaction published.
pub(crate) async fn unpublished_credentials(
    connection: &mut sqlx::PgConnection,
    versions: &[Uuid],
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM unnest($1::uuid[]) AS version(id)
         WHERE NOT EXISTS (SELECT 1 FROM platform.credential WHERE credential.id = version.id)
         ORDER BY id
         LIMIT $2",
    )
    .bind(versions)
    .bind(UNPUBLISHED_BATCH_SIZE)
    .fetch_all(connection)
    .await
}

/// Read credential versions whose replacement generation has aged five minutes.
pub(crate) async fn retired_credentials(
    connection: &mut sqlx::PgConnection,
) -> Result<Vec<CredentialReference>, sqlx::Error> {
    let rows = sqlx::query(RETIRED_CREDENTIALS_SQL)
        .fetch_all(connection)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| CredentialReference {
            reference: row.get("ref"),
            version: row.get("version"),
        })
        .collect())
}
