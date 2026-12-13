//! File row queries and their administration transactions.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, Row as _};
use uuid::Uuid;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_connection::connection_facts::ConnectionSource;
use wamn_package::canonical_name::CanonicalName;
use wamn_registry::{AppName, ProjectId};
use wamn_routes::host_wire::FileLookupResultFile;

use wamn_postgres::{BoundIdentity, Object, WamnPostgres};

use crate::blobstore::file_route::{
    Exposure, FileError, FileRefusal, failed, refused, valid_media_type,
};
use crate::operation_sql::{
    administration_transaction, prepare_administration, run_administration_transaction,
};

const FILE_COLUMNS: &str = "id::text, connection_id, media_type, size, exposure, url, blob_key";

/// Read metadata for the given IDs from the calling application.
///
/// # Errors
///
/// Returns a catalog error if the query fails.
pub async fn lookup_metadata(
    client: &mut PgConnection,
    app: &AppName,
    ids: &[Uuid],
) -> Result<Vec<FileLookupResultFile>, FileError> {
    let rows: Vec<(Uuid, String, String, i64, DateTime<Utc>)> = sqlx::query_as(
        "SELECT id, name, media_type, size, created_at
         FROM platform.file WHERE app = $1 AND id = ANY($2) ORDER BY id",
    )
    .bind(app.as_str())
    .bind(ids)
    .fetch_all(client)
    .await
    .map_err(|error| failed("catalog", error))?;
    Ok(rows
        .into_iter()
        .map(
            |(id, name, media_type, size, created_at)| FileLookupResultFile {
                id,
                name,
                media_type,
                size,
                created_at: created_at.to_rfc3339(),
            },
        )
        .collect())
}

/// Metadata returned by the short catalog read.
#[derive(Debug, Clone)]
pub(crate) struct FileRecord {
    pub(crate) id: Uuid,
    pub(crate) connection_id: Uuid,
    pub(crate) media_type: String,
    pub(crate) size: i64,
    pub(crate) exposure: Exposure,
    pub(crate) url: Option<String>,
    pub(crate) blob_key: String,
}

/// Metadata for the row inserted after an upload is staged.
#[derive(Debug)]
pub(crate) struct FileInsert<'a> {
    pub(crate) id: Uuid,
    pub(crate) app: &'a AppName,
    pub(crate) connection_id: Uuid,
    pub(crate) name: &'a str,
    pub(crate) media_type: &'a str,
    pub(crate) size: i64,
    pub(crate) sha256: &'a wamn_digest::Digest,
    pub(crate) blob_key: &'a str,
}

/// Exposure and URL to write for one file.
#[derive(Debug)]
pub(crate) struct FileExposure<'a> {
    pub(crate) app: &'a AppName,
    pub(crate) id: Uuid,
    pub(crate) exposure: Exposure,
    pub(crate) url: Option<&'a str>,
}

/// Holds the pooled platform session for a file mutation.
#[derive(Debug)]
pub(crate) struct FileLock {
    connection: Option<Object>,
    identity: BoundIdentity,
    key: String,
}

/// Take the session lock before reading or changing the file.
pub(crate) async fn lock(
    postgres: &WamnPostgres,
    project: &ProjectId,
    caller: &AuthenticatedCaller,
    operation: &CanonicalName,
    id: Uuid,
) -> Result<FileLock, FileError> {
    let (connection, identity) = prepare_administration(postgres, project, caller, operation)
        .await
        .map_err(|error| failed("administration", error))?;
    let mut lock = FileLock {
        connection: Some(connection.into_connection()),
        identity,
        key: format!("wamn:file:{id}"),
    };
    // The platform pool sets statement_timeout, which also bounds the lock wait.
    let connection = lock
        .connection
        .as_deref_mut()
        .expect("file lock owns its session");
    sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
        .bind(&lock.key)
        .execute(connection)
        .await
        .map_err(|error| failed("administration", error))?;
    Ok(lock)
}

impl FileLock {
    /// Use the locked session for storage authority reads.
    pub(crate) fn source(&mut self) -> ConnectionSource<'_> {
        ConnectionSource::Session(
            self.connection
                .as_deref_mut()
                .expect("file lock owns its session"),
        )
    }

    /// Return the session after PostgreSQL confirms that it released the lock.
    pub(crate) async fn unlock(mut self) {
        let Some(connection) = self.connection.as_deref_mut() else {
            return;
        };
        let result =
            sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                .bind(&self.key)
                .fetch_one(connection)
                .await;
        let connection = self.connection.take().expect("file lock owns its session");
        if !matches!(result, Ok(true)) {
            tracing::warn!(lock = %self.key, ?result, "file session unlock failed");
            drop(connection.detach());
        }
    }

    async fn transaction<T>(
        &mut self,
        work: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<T, FileError>,
    ) -> Result<Result<T, FileError>, FileError> {
        let connection = self
            .connection
            .as_deref_mut()
            .expect("file lock owns its session");
        let result = run_administration_transaction(connection, &self.identity, work).await;
        if result.is_err()
            && let Some(mut connection) = self.connection.take()
        {
            connection.close_on_drop();
        }
        result.map_err(|error| failed("catalog", error))
    }

    pub(crate) async fn record(
        &mut self,
        app: &AppName,
        id: Uuid,
    ) -> Result<FileRecord, FileError> {
        self.transaction(async |client| read_record(client, app, id).await)
            .await?
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Cancellation can leave the session locked or a transaction open.
        if let Some(connection) = &mut self.connection {
            connection.close_on_drop();
        }
    }
}

pub(crate) async fn record(
    postgres: &WamnPostgres,
    project: &ProjectId,
    caller: &AuthenticatedCaller,
    operation: &CanonicalName,
    app: &wamn_registry::AppName,
    id: Uuid,
) -> Result<FileRecord, FileError> {
    administration_transaction(postgres, project, caller, operation, async |client| {
        read_record(client, app, id).await
    })
    .await
    .map_err(|error| failed("catalog", error))?
}

async fn read_record(
    client: &mut sqlx::PgConnection,
    app: &AppName,
    id: Uuid,
) -> Result<FileRecord, FileError> {
    let sql =
        format!("SELECT {FILE_COLUMNS} FROM platform.file WHERE id = $1::text::uuid AND app = $2");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id.to_string())
        .bind(app.as_str())
        .fetch_optional(client)
        .await
        .map_err(file_sql_error)?
        .ok_or_else(|| refused(FileRefusal::NotFound, "file_id"))?;
    decode_record(&row)
}

pub(crate) async fn insert(
    postgres: &WamnPostgres,
    project: &ProjectId,
    caller: &AuthenticatedCaller,
    operation: &CanonicalName,
    file: FileInsert<'_>,
) -> Result<Result<(), FileError>, FileError> {
    administration_transaction(postgres, project, caller, operation, async |client| {
        sqlx::query(
            "INSERT INTO platform.file (id, app, connection_id, name, media_type, size, sha256, blob_key, exposure) VALUES ($1::text::uuid,$2,$3,$4,$5,$6,$7,$8,'app')",
        )
        .bind(file.id.to_string())
        .bind(file.app.as_str())
        .bind(file.connection_id)
        .bind(file.name)
        .bind(file.media_type)
        .bind(file.size)
        .bind(file.sha256.to_string())
        .bind(file.blob_key)
        .execute(client)
        .await
        .map_err(file_sql_error)?;
        Ok(())
    })
    .await
    .map_err(|error| failed("catalog", error))
}

pub(crate) async fn delete(lock: &mut FileLock, app: &AppName, id: Uuid) -> Result<(), FileError> {
    lock.transaction(async |client| {
        let deleted =
            sqlx::query("DELETE FROM platform.file WHERE id = $1::text::uuid AND app = $2")
                .bind(id.to_string())
                .bind(app.as_str())
                .execute(client)
                .await
                .map_err(file_sql_error)?;
        if deleted.rows_affected() != 1 {
            return Err(refused(FileRefusal::NotFound, "file_id"));
        }
        Ok(())
    })
    .await?
}

pub(crate) async fn set_exposure(
    lock: &mut FileLock,
    file: FileExposure<'_>,
) -> Result<Result<(), FileError>, FileError> {
    lock.transaction(async |client| {
        sqlx::query("UPDATE platform.file SET exposure = $3, url = $4 WHERE id = $1::text::uuid AND app = $2 AND (exposure IS DISTINCT FROM $3 OR url IS DISTINCT FROM $4)")
            .bind(file.id.to_string())
            .bind(file.app.as_str())
            .bind(file.exposure.literal())
            .bind(file.url)
            .execute(client)
            .await
            .map_err(file_sql_error)?;
        Ok(())
    })
    .await
}

fn file_sql_error(error: sqlx::Error) -> FileError {
    if error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .as_deref()
        == Some("23503")
    {
        refused(FileRefusal::Referenced, "file_id").with_source(error)
    } else {
        failed("catalog", error)
    }
}

fn decode_record(row: &sqlx::postgres::PgRow) -> Result<FileRecord, FileError> {
    let id: String = row.try_get(0).map_err(file_sql_error)?;
    let exposure: String = row.try_get(4).map_err(file_sql_error)?;
    let file = FileRecord {
        id: id.parse().map_err(|error| failed("file_id", error))?,
        connection_id: row.try_get(1).map_err(file_sql_error)?,
        media_type: row.try_get(2).map_err(file_sql_error)?,
        size: row.try_get(3).map_err(file_sql_error)?,
        exposure: match exposure.as_str() {
            "private" => Exposure::Private,
            "app" => Exposure::App,
            "public" => Exposure::Public,
            _ => return Err(failed("exposure", anyhow::anyhow!("invalid file exposure"))),
        },
        url: row.try_get(5).map_err(file_sql_error)?,
        blob_key: row.try_get(6).map_err(file_sql_error)?,
    };
    if file.size < 0
        || !valid_media_type(&file.media_type)
        || (file.exposure == Exposure::Public) != file.url.is_some()
    {
        return Err(failed(
            "catalog",
            anyhow::anyhow!("file catalog contains invalid security metadata"),
        ));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::lookup_metadata;
    use chrono::{DateTime, Utc};
    use uuid::Uuid;
    use wamn_test_infrastructure::database;

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn file_lookup_reads_metadata_for_the_calling_app() -> anyhow::Result<()> {
        let project = database::project().await?;
        let mut admin = project.admin().await?;
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
        let connection: Uuid = sqlx::query_scalar(
            "WITH store AS (
                 INSERT INTO platform.connection
                     (name, integration_type, auth_type, target_id, active_generation, service_principal_id)
                 VALUES ('files', 'gcs', 'none', uuidv7(), 1, uuidv7()) RETURNING id
             )
             INSERT INTO platform.connection_generation (connection_id, generation)
             SELECT id, 1 FROM store RETURNING connection_id",
        )
        .fetch_one(&mut *tx)
        .await?;
        let orders = "orders".parse::<wamn_registry::AppName>()?;
        let own = Uuid::new_v4();
        let second = Uuid::new_v4();
        let other_app = Uuid::new_v4();
        let unrequested = Uuid::new_v4();
        let mut expected = Vec::new();
        for (id, app, name, media_type, size) in [
            (own, orders.as_str(), "report.txt", "text/plain", 34_i64),
            (other_app, "support", "support.txt", "text/plain", 12),
            (second, orders.as_str(), "diagram.png", "image/png", 512),
            (unrequested, orders.as_str(), "draft.txt", "text/plain", 24),
        ] {
            let stored_at: DateTime<Utc> = sqlx::query_scalar(
                "INSERT INTO platform.file
                     (id, app, connection_id, name, media_type, size, sha256, blob_key)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 RETURNING created_at",
            )
            .bind(id)
            .bind(app)
            .bind(connection)
            .bind(name)
            .bind(media_type)
            .bind(size)
            .bind(wamn_digest::bytes_sha256(name.as_bytes()).to_string())
            .bind(format!("_wamn_files/live/{id}"))
            .fetch_one(&mut *tx)
            .await?;
            if id == own || id == second {
                expected.push((id, name, media_type, size, stored_at));
            }
        }
        tx.commit().await?;

        let mut observer = database::observer(&project.postgres, &project.database).await?;
        let files = lookup_metadata(
            &mut observer,
            &orders,
            &[own, other_app, second, Uuid::new_v4()],
        )
        .await?;
        let mut actual = Vec::new();
        for file in &files {
            actual.push((
                file.id,
                file.name.as_str(),
                file.media_type.as_str(),
                file.size,
                file.created_at.parse::<DateTime<Utc>>()?,
            ));
        }
        expected.sort_unstable_by_key(|file| file.0);
        actual.sort_unstable_by_key(|file| file.0);
        assert_eq!(actual, expected);
        Ok(())
    }
}
