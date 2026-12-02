//! Delete credential values after their replacement generation ages five minutes.

pub(crate) async fn delete_retired_credentials(
    connection: &mut sqlx::PgConnection,
) -> Result<(), sqlx::Error> {
    // Deactivation also locks the connection before it deletes values.
    sqlx::query(
        "DELETE FROM platform.credential_value v
         USING (
             SELECT stored.credential_id
             FROM platform.credential_value stored
             JOIN platform.credential k ON k.id=stored.credential_id
             JOIN platform.connection c ON c.id=k.connection_id
             JOIN platform.connection_generation active
               ON (active.connection_id,active.generation)=(c.id,c.active_generation)
             JOIN LATERAL (
                 SELECT max(generation) AS generation FROM platform.connection_generation
                 WHERE connection_id=c.id AND credential_id=k.id
             ) last_use ON true
             JOIN LATERAL (
                 SELECT created_at FROM platform.connection_generation
                 WHERE connection_id=c.id AND generation>last_use.generation
                 ORDER BY generation LIMIT 1
             ) successor ON true
             WHERE active.credential_id IS DISTINCT FROM k.id
               AND successor.created_at <= now() - interval '5 minutes'
             ORDER BY c.id
             FOR NO KEY UPDATE OF c SKIP LOCKED
         ) retired
         WHERE v.credential_id=retired.credential_id",
    )
    .execute(connection)
    .await?;
    Ok(())
}
