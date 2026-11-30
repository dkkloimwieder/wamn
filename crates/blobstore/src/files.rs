//! Streaming storage for native file routes.
//!
//! The native caller authorizes the application binding before opening this store.
//! Upload to `<env>/_wamn_files/staging/<id>`, commit metadata, then call `finish`.
//! Public copies use `<env>/public/_wamn_files/live/<id>` beneath the binding prefix.

use std::{error::Error, fmt, time::Duration};

use tokio::io::{AsyncRead, AsyncReadExt as _};
use uuid::Uuid;
use wamn_connection::connection_facts::ConnectionSource;
use wamn_storage::store::{self, ObjectError, ObjectPath, ObjectSigner, ObjectStream};

use crate::intake::MAX_OBJECT_BYTES;
use crate::store::{BoundContainer, StoreError};

/// Maximum lifetime of a file signed URL.
pub const MAX_URL_LIFETIME: Duration = Duration::from_mins(15);

/// The category of a native storage failure, before boundary translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStorageErrorType {
    Refused,
    NotFound,
    Body,
    Backend,
    Deadline,
}

/// A storage failure with its operation and original cause.
#[derive(Debug)]
pub struct FileStorageError {
    pub type_: FileStorageErrorType,
    pub operation: &'static str,
    source: Box<dyn Error + Send + Sync>,
}

impl FileStorageError {
    pub fn new(
        type_: FileStorageErrorType,
        operation: &'static str,
        source: impl Into<Box<dyn Error + Send + Sync>>,
    ) -> Self {
        Self {
            type_,
            operation,
            source: source.into(),
        }
    }
}
impl fmt::Display for FileStorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "file storage {} failed: {}", self.operation, self.source)
    }
}
impl Error for FileStorageError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Metadata computed from the exact bytes sent to staging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFile {
    pub id: Uuid,
    pub blob_key: String,
    pub size: u64,
    pub sha256: wamn_digest::Digest,
}

/// The file namespace beneath the environment segment.
pub const FILE_PREFIX: &str = "_wamn_files/";

/// Refuse raw access to native file objects and their public copies.
pub(super) fn permit_raw_key(path: &str, verb: &'static str) -> Result<(), StoreError> {
    if is_file_key(path) {
        return Err(StoreError::Refused {
            verb,
            reason: "file-managed keys are reserved for native file operations",
        });
    }
    Ok(())
}

/// Identify the reserved segment anywhere in a bucket path or prefix.
pub(super) fn is_file_key(path: &str) -> bool {
    let reserved = FILE_PREFIX.trim_end_matches('/');
    path.split('/').any(|segment| segment == reserved)
}

fn backend(operation: &'static str, source: ObjectError) -> FileStorageError {
    let type_ = if source
        .source()
        .is_some_and(<dyn Error>::is::<tokio::time::error::Elapsed>)
    {
        FileStorageErrorType::Deadline
    } else if source.is_not_found() {
        FileStorageErrorType::NotFound
    } else {
        FileStorageErrorType::Backend
    };
    FileStorageError::new(type_, operation, source.into_source())
}

/// A store built from the connection's active generation.
#[derive(Clone)]
pub struct StoredFiles {
    bound: BoundContainer,
    signer: ObjectSigner,
    cdn_host: Option<url::Url>,
    env: wamn_registry::EnvName,
    deadline: tokio::time::Instant,
}
impl fmt::Debug for StoredFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileStore")
            .field("bound", &self.bound)
            .finish_non_exhaustive()
    }
}

/// The live key stored in `platform.file.blob_key`.
pub fn live_key(env: &wamn_registry::EnvName, id: Uuid) -> String {
    format!("{env}/{FILE_PREFIX}live/{id}")
}
fn staging_key(blob_key: &str) -> String {
    blob_key.replacen(
        &format!("{FILE_PREFIX}live/"),
        &format!("{FILE_PREFIX}staging/"),
        1,
    )
}
fn public_key(blob_key: &str) -> String {
    blob_key.replacen(FILE_PREFIX, &format!("public/{FILE_PREFIX}"), 1)
}

impl StoredFiles {
    pub(super) fn new(
        bound: BoundContainer,
        signer: ObjectSigner,
        cdn_host: Option<url::Url>,
        env: &wamn_registry::EnvName,
        deadline: tokio::time::Instant,
    ) -> Self {
        Self {
            bound,
            signer,
            cdn_host,
            env: env.to_owned(),
            deadline,
        }
    }

    /// The public origin for files in this store.
    pub fn cdn_host(&self) -> Option<&url::Url> {
        self.cdn_host.as_ref()
    }

    /// The connection generation that opened this store.
    pub fn generation(&self) -> i64 {
        self.bound.generation()
    }

    /// The storage bucket for these files.
    pub fn bucket(&self) -> &str {
        self.bound.container()
    }

    /// The storage prefix for these files.
    pub fn prefix(&self) -> &str {
        self.bound.prefix()
    }

    async fn run<T>(
        &self,
        operation: &'static str,
        work: impl Future<Output = Result<T, FileStorageError>>,
    ) -> Result<T, FileStorageError> {
        let remaining = self
            .deadline
            .saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(FileStorageError::new(
                FileStorageErrorType::Deadline,
                operation,
                "invocation deadline elapsed",
            ));
        }
        tokio::time::timeout(remaining, work)
            .await
            .map_err(|error| {
                FileStorageError::new(FileStorageErrorType::Deadline, operation, error)
            })?
    }

    async fn permit(
        &self,
        operation: &'static str,
        write: bool,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), FileStorageError> {
        self.bound
            .permit_connection_from(operation, source)
            .await
            .map_err(|error| {
                FileStorageError::new(FileStorageErrorType::Refused, operation, error)
            })?;
        if write {
            self.bound.permit_write(operation).map_err(|error| {
                FileStorageError::new(FileStorageErrorType::Refused, operation, error)
            })?;
        }
        Ok(())
    }

    fn path(&self, key: &str) -> Result<ObjectPath, FileStorageError> {
        let valid = key
            .strip_prefix(&format!("{}/", self.env))
            .is_some_and(|key| {
                [FILE_PREFIX, &format!("public/{FILE_PREFIX}")]
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
            });
        if !valid {
            return Err(FileStorageError::new(
                FileStorageErrorType::Refused,
                "key",
                "file key belongs to another environment or an obsolete layout",
            ));
        }
        self.bound
            .path(key)
            .map_err(|error| FileStorageError::new(FileStorageErrorType::Refused, "key", error))
    }

    /// Stream into staging using bounded multipart buffers and compute SHA-256.
    /// The caller must insert no row until this returns successfully.
    pub async fn stage(
        &self,
        id: Uuid,
        mut body: impl AsyncRead + Unpin + Send,
    ) -> Result<StagedFile, FileStorageError> {
        self.run("stage", async {
            let mut source = ConnectionSource::Pool;
            self.permit("put", true, &mut source).await?;
            let path = self.path(&staging_key(&live_key(&self.env, id)))?;
            // Server-side copies retain this attribute, including the public copy.
            let cache_control = "max-age=3600";
            let mut upload = self
                .bound
                .store
                .start_upload(&path, cache_control, self.deadline)
                .await
                .map_err(|error| backend("stage", error))?;
            let mut hash = wamn_digest::Hasher::new();
            let mut size = 0u64;
            let mut buffer = vec![0; 64 * 1024];
            loop {
                let count = body.read(&mut buffer).await.map_err(|error| {
                    FileStorageError::new(FileStorageErrorType::Body, "read upload", error)
                })?;
                if count == 0 {
                    break;
                }
                size = size
                    .checked_add(count as u64)
                    .filter(|size| *size <= MAX_OBJECT_BYTES as u64)
                    .ok_or_else(|| {
                        FileStorageError::new(
                            FileStorageErrorType::Refused,
                            "size",
                            "file exceeds the 64 MiB upload limit",
                        )
                    })?;
                hash.update(&buffer[..count]);
                upload
                    .write(&buffer[..count])
                    .await
                    .map_err(|error| backend("stage", error))?;
            }
            self.permit("put", true, &mut source).await?;
            if size == 0 {
                upload
                    .abort()
                    .await
                    .map_err(|error| backend("abort empty multipart", error))?;
                self.permit("put", true, &mut source).await?;
                self.bound
                    .store
                    .put_empty(&path, cache_control)
                    .await
                    .map_err(|error| backend("stage empty file", error))?;
            } else {
                upload
                    .finish()
                    .await
                    .map_err(|error| backend("stage", error))?;
            }
            Ok(StagedFile {
                id,
                blob_key: live_key(&self.env, id),
                size,
                sha256: wamn_digest::Digest::from(hash.finalize()),
            })
        })
        .await
    }

    async fn remove_key(
        &self,
        key: &str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), FileStorageError> {
        self.permit("delete", false, source).await?;
        match self.bound.store.delete(&self.path(key)?).await {
            Ok(()) => Ok(()),
            Err(error) if error.is_not_found() => Ok(()),
            Err(error) => Err(backend("delete", error)),
        }
    }

    async fn repair(
        &self,
        blob_key: &str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), FileStorageError> {
        self.permit("repair", false, source).await?;
        let live = self.path(blob_key)?;
        let staged = self.path(&staging_key(blob_key))?;
        match self.bound.store.copy(&staged, &live).await {
            Ok(()) => self.remove_key(&staging_key(blob_key), source).await,
            Err(error) if error.is_not_found() => {
                self.permit("repair", false, source).await?;
                self.bound
                    .store
                    .head(&live)
                    .await
                    .map(|_| ())
                    .map_err(|error| backend("repair", error))
            }
            Err(error) => Err(backend("repair", error)),
        }
    }

    async fn require_live(
        &self,
        blob_key: &str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), FileStorageError> {
        self.permit("head", false, source).await?;
        match self.bound.store.head(&self.path(blob_key)?).await {
            Ok(_) => Ok(()),
            Err(error) if error.is_not_found() => self.repair(blob_key, source).await,
            Err(error) => Err(backend("head", error)),
        }
    }

    /// Return a streaming read, with repair when the committed row still names staged bytes.
    pub async fn get(&self, blob_key: &str) -> Result<ObjectStream, FileStorageError> {
        let result = self
            .run("get", async {
                let mut source = ConnectionSource::Pool;
                self.permit("get", false, &mut source).await?;
                match self.bound.store.get(&self.path(blob_key)?).await {
                    Ok(result) => Ok(result),
                    Err(error) if error.is_not_found() => {
                        self.permit("get staging", false, &mut source).await?;
                        let staged = self
                            .bound
                            .store
                            .get(&self.path(&staging_key(blob_key))?)
                            .await
                            .map_err(|error| backend("get staging", error))?;
                        // Repair is a storage recovery action, also permitted for a read binding.
                        self.repair(blob_key, &mut source).await?;
                        Ok(staged)
                    }
                    Err(error) => Err(backend("get", error)),
                }
            })
            .await?;
        Ok(store::deadline_stream(result, self.deadline))
    }

    /// After metadata commit, copy staging to live and remove staging. Retries are safe.
    pub async fn finish(&self, id: Uuid) -> Result<(), FileStorageError> {
        self.run("finish", async {
            let mut source = ConnectionSource::Pool;
            self.permit("put", true, &mut source).await?;
            self.repair(&live_key(&self.env, id), &mut source).await
        })
        .await
    }

    /// Delete public, live, and staged objects after the metadata deletion succeeds.
    pub async fn delete(
        &self,
        blob_key: &str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), FileStorageError> {
        self.run("delete", async {
            self.permit("delete", true, source).await?;
            self.remove_key(&public_key(blob_key), source).await?;
            self.remove_key(blob_key, source).await?;
            self.remove_key(&staging_key(blob_key), source).await
        })
        .await
    }

    /// Copy to the public namespace and return its generation's CDN URL.
    pub async fn expose(
        &self,
        blob_key: &str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<String, FileStorageError> {
        self.run("expose", async {
            self.permit("expose", true, source).await?;
            let mut url = self.cdn_host.clone().ok_or_else(|| {
                FileStorageError::new(
                    FileStorageErrorType::Refused,
                    "expose",
                    "public exposure requires cdn_host",
                )
            })?;
            // Establish the live object through the same staging recovery path.
            self.require_live(blob_key, source).await?;
            let key = public_key(blob_key);
            self.permit("expose", false, source).await?;
            self.bound
                .store
                .copy(&self.path(blob_key)?, &self.path(&key)?)
                .await
                .map_err(|error| backend("expose", error))?;
            url.set_path(self.path(&key)?.as_ref());
            Ok(url.into())
        })
        .await
    }

    /// Remove the public origin object immediately. Retries are safe.
    pub async fn unexpose(
        &self,
        blob_key: &str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), FileStorageError> {
        self.run("unexpose", async {
            self.permit("unexpose", true, source).await?;
            self.remove_key(&public_key(blob_key), source).await
        })
        .await
    }

    /// Sign a confined GET using the pinned generation, for at most fifteen minutes.
    pub async fn signed_url(
        &self,
        blob_key: &str,
        lifetime: Duration,
    ) -> Result<String, FileStorageError> {
        self.run("signed URL", async {
            let mut source = ConnectionSource::Pool;
            self.permit("signed URL", false, &mut source).await?;
            if lifetime.is_zero() {
                return Err(FileStorageError::new(
                    FileStorageErrorType::Refused,
                    "signed URL",
                    "URL lifetime must be positive",
                ));
            }
            self.require_live(blob_key, &mut source).await?;
            self.permit("signed URL", false, &mut source).await?;
            self.signer
                .signed_get(&self.path(blob_key)?, lifetime.min(MAX_URL_LIFETIME))
                .await
                .map_err(|error| backend("signed URL", error))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_binding::ActiveConnection;
    use std::sync::Arc;

    use bytes::Bytes;
    use futures_util::TryStreamExt as _;
    use object_store::{
        MultipartUpload, ObjectStore, ObjectStoreExt as _, PutMultipartOptions, PutOptions,
        PutPayload, PutResult, UploadPart,
        memory::InMemory,
        path::Path,
        signer::{Method, Signer},
    };
    use std::{
        io,
        pin::Pin,
        sync::Mutex,
        task::{Context, Poll},
    };
    use tokio::io::ReadBuf;
    use wamn_connection::connection_facts::ConnectionSource::Pool;

    fn store(
        connection: &ActiveConnection,
        read_only: bool,
        cdn: Option<&str>,
    ) -> (StoredFiles, Arc<InMemory>) {
        let backend = Arc::new(InMemory::new());
        let bound = connection
            .bind(
                Arc::clone(&backend) as Arc<dyn ObjectStore>,
                "bucket",
                "project/app/",
            )
            .with_read_only(read_only);
        (
            StoredFiles::new(
                bound,
                ObjectSigner::new(Arc::new(RecordingSigner::default())),
                cdn.map(|host| url::Url::parse(&format!("https://{host}")).unwrap()),
                &"dev".parse().unwrap(),
                tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION,
            ),
            backend,
        )
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn staging_and_get_repair_use_the_bound_prefix() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (files, backend) = store(&connection, false, Some("cdn.example.com"));
        let id = Uuid::new_v4();
        let staged = files.stage(id, &b"abc"[..]).await.unwrap();
        assert_eq!(staged.size, 3);
        let staging = Path::from(format!("project/app/dev/_wamn_files/staging/{id}"));
        let live = Path::from(format!(
            "project/app/{}",
            live_key(&"dev".parse().unwrap(), id)
        ));
        assert!(backend.head(&staging).await.is_ok());
        assert!(backend.head(&live).await.is_err());
        let reader = StoredFiles {
            bound: files.bound.clone().with_read_only(true),
            ..files.clone()
        };
        assert_eq!(
            reader
                .get(&live_key(&"dev".parse().unwrap(), id))
                .await
                .unwrap()
                .try_collect::<Vec<_>>()
                .await
                .unwrap()
                .concat(),
            b"abc"[..]
        );
        assert!(backend.head(&staging).await.is_err());
        assert!(backend.head(&live).await.is_ok());
        files.finish(id).await.unwrap();
        files
            .expose(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
            .await
            .unwrap();
        files
            .expose(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
            .await
            .unwrap();
        let public = Path::from(format!(
            "project/app/{}",
            public_key(&live_key(&"dev".parse().unwrap(), id))
        ));
        backend.head(&public).await.unwrap();
        files
            .unexpose(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
            .await
            .unwrap();
        files
            .unexpose(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
            .await
            .unwrap();
        assert!(matches!(
            backend.get(&public).await,
            Err(object_store::Error::NotFound { .. })
        ));
        files
            .delete(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
            .await
            .unwrap();
        files
            .delete(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
            .await
            .unwrap();
        assert_eq!(
            files
                .get(&live_key(&"dev".parse().unwrap(), id))
                .await
                .err()
                .unwrap()
                .type_,
            FileStorageErrorType::NotFound
        );
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn empty_and_multi_part_uploads_hash_the_transferred_bytes() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (files, _) = store(&connection, false, None);
        for data in [Vec::new(), vec![42; 11 * 1024 * 1024]] {
            let id = Uuid::new_v4();
            let metadata = files.stage(id, data.as_slice()).await.unwrap();
            assert_eq!(metadata.size, data.len() as u64);
            assert_eq!(metadata.sha256, wamn_digest::bytes_sha256(&data));
            files.finish(id).await.unwrap();
            assert_eq!(
                files
                    .get(&live_key(&"dev".parse().unwrap(), id))
                    .await
                    .unwrap()
                    .try_collect::<Vec<_>>()
                    .await
                    .unwrap()
                    .concat(),
                data
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn stage_deadline_stops_the_upload_and_its_tasks() {
        let connection = ActiveConnection::start().await.expect("active connection");
        for (bytes, expected) in [
            (6 * 1024 * 1024, FileStorageErrorType::Body),
            (11 * 1024 * 1024, FileStorageErrorType::Deadline),
        ] {
            let upload_lifetime = Arc::new(());
            let backend = Arc::new(MetadataOnlyStore {
                blocked_upload: Some(Arc::clone(&upload_lifetime)),
                ..MetadataOnlyStore::default()
            });
            let files = StoredFiles::new(
                connection.bind(
                    Arc::clone(&backend) as Arc<dyn ObjectStore>,
                    "bucket",
                    "project/app",
                ),
                ObjectSigner::new(Arc::new(RecordingSigner::default())),
                None,
                &"dev".parse().unwrap(),
                tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION,
            );
            let idle_references = Arc::strong_count(&upload_lifetime);
            let phase = Mutex::new(UploadPhase::StartingTimer);
            let body = PauseOnRead {
                reader: tokio::io::repeat(42).take(bytes).chain(BrokenBody),
                phase: &phase,
            };

            // Freeze time while the first poll calculates and starts the timer.
            let result = {
                tokio::time::pause();
                let mut upload = std::pin::pin!(files.stage(Uuid::new_v4(), body));
                std::future::poll_fn(|cx| {
                    let result = upload.as_mut().poll(cx);
                    let mut phase = phase.lock().unwrap();
                    if matches!(*phase, UploadPhase::StartingTimer) {
                        tokio::time::resume();
                        *phase = UploadPhase::ReadingDatabase;
                    }
                    result
                })
                .await
            };
            assert_eq!(result.unwrap_err().type_, expected);
            assert_eq!(
                *phase.lock().unwrap(),
                UploadPhase::ReadingBody,
                "the upload must start before the deadline"
            );
            let now = tokio::time::Instant::now();
            if expected == FileStorageErrorType::Deadline {
                // Tokio rounds up the deadline and advances paused time in whole milliseconds.
                let latest = files.deadline + Duration::from_millis(2);
                assert!(
                    (files.deadline..latest).contains(&now),
                    "timeout at {now:?} is outside timer precision for {:?}",
                    files.deadline
                );
            } else {
                assert!(now < files.deadline);
            }
            tokio::task::yield_now().await;
            tokio::time::sleep_until(files.deadline).await;
            tokio::task::yield_now().await;
            assert_eq!(
                Arc::strong_count(&upload_lifetime),
                idle_references,
                "the upload and its part tasks must release the upload state"
            );
            assert!(
                backend
                    .list(None)
                    .try_collect::<Vec<_>>()
                    .await
                    .unwrap()
                    .is_empty()
            );
            tokio::time::resume();
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum UploadPhase {
        StartingTimer,
        ReadingDatabase,
        ReadingBody,
    }

    struct PauseOnRead<'a, R> {
        reader: R,
        phase: &'a Mutex<UploadPhase>,
    }

    impl<R: AsyncRead + Unpin> AsyncRead for PauseOnRead<'_, R> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            {
                let mut phase = self.phase.lock().unwrap();
                if matches!(*phase, UploadPhase::ReadingDatabase) {
                    tokio::time::pause();
                }
                *phase = UploadPhase::ReadingBody;
            }
            Pin::new(&mut self.reader).poll_read(cx, buffer)
        }
    }

    struct BrokenBody;
    impl AsyncRead for BrokenBody {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "truncated upload",
            )))
        }
    }
    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn failed_and_cancelled_bodies_leave_no_committed_object() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (mut files, backend) = store(&connection, false, None);
        let too_large = tokio::io::repeat(0).take(MAX_OBJECT_BYTES as u64 + 1);
        let overflow_id = Uuid::new_v4();
        assert_eq!(
            files.stage(overflow_id, too_large).await.unwrap_err().type_,
            FileStorageErrorType::Refused
        );
        assert!(
            backend
                .head(&Path::from(format!(
                    "project/app/{}",
                    staging_key(&live_key(&"dev".parse().unwrap(), overflow_id))
                )))
                .await
                .is_err()
        );
        let id = Uuid::new_v4();
        assert_eq!(
            files.stage(id, BrokenBody).await.unwrap_err().type_,
            FileStorageErrorType::Body
        );
        let (body, _sender) = tokio::io::duplex(1024);
        let phase = Mutex::new(UploadPhase::ReadingDatabase);
        files.deadline = tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION;
        let cancel_at = files.deadline - Duration::from_secs(1);
        let operation = files.stage(
            id,
            PauseOnRead {
                reader: body,
                phase: &phase,
            },
        );
        assert!(tokio::time::timeout_at(cancel_at, operation).await.is_err());
        assert_eq!(
            *phase.lock().unwrap(),
            UploadPhase::ReadingBody,
            "the upload must start before cancellation"
        );
        tokio::task::yield_now().await;
        assert!(
            backend
                .head(&Path::from(format!(
                    "project/app/{}",
                    staging_key(&live_key(&"dev".parse().unwrap(), id))
                )))
                .await
                .is_err()
        );
        assert!(
            backend
                .head(&Path::from(format!(
                    "project/app/{}",
                    live_key(&"dev".parse().unwrap(), id)
                )))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn raw_mutations_cannot_overwrite_or_remove_private_or_public_files() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (files, _) = store(&connection, false, Some("cdn.example.com"));
        let id = Uuid::new_v4();
        files.bound.put("ordinary", vec![1]).await.unwrap();
        files.stage(id, &b"original"[..]).await.unwrap();
        for key in [
            staging_key(&live_key(&"dev".parse().unwrap(), id)),
            live_key(&"dev".parse().unwrap(), id),
            public_key(&live_key(&"dev".parse().unwrap(), id)),
            format!("dev//public//_wamn_files/live/{id}"),
            format!("prod/_wamn_files/live/{id}"),
            format!("prod/public/_wamn_files/live/{id}"),
        ] {
            assert!(matches!(
                files.bound.put(&key, vec![2]).await,
                Err(StoreError::Refused { .. })
            ));
            assert!(matches!(
                files.bound.delete(&key).await,
                Err(StoreError::Refused { .. })
            ));
        }
        files.bound.clear().await.unwrap();
        assert!(!files.bound.has("ordinary").await.unwrap());
        assert!(files.path("../other/secret").is_err());
        files.finish(id).await.unwrap();
        files
            .expose(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
            .await
            .unwrap();
        files.bound.clear().await.unwrap();
        assert_eq!(
            files
                .get(&live_key(&"dev".parse().unwrap(), id))
                .await
                .unwrap()
                .try_collect::<Vec<_>>()
                .await
                .unwrap()
                .concat(),
            b"original"[..]
        );
        // Similar author keys remain legal.
        files
            .bound
            .put("_wamn_files_backup/item", vec![3])
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn read_bindings_refuse_all_file_mutations() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (files, backend) = store(&connection, true, Some("cdn.example.com"));
        let id = Uuid::new_v4();
        assert_eq!(
            files.stage(id, &b"x"[..]).await.unwrap_err().type_,
            FileStorageErrorType::Refused
        );
        assert!(files.finish(id).await.is_err());
        assert!(
            files
                .delete(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
                .await
                .is_err()
        );
        assert!(
            files
                .expose(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
                .await
                .is_err()
        );
        assert!(
            files
                .unexpose(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
                .await
                .is_err()
        );
        assert!(
            backend
                .list(None)
                .try_collect::<Vec<_>>()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[derive(Debug, Default)]
    struct RecordingSigner(Mutex<Vec<(Path, Duration)>>);
    #[async_trait::async_trait]
    impl Signer for RecordingSigner {
        async fn signed_url(
            &self,
            method: Method,
            path: &Path,
            expires: Duration,
        ) -> object_store::Result<url::Url> {
            assert_eq!(method, Method::GET);
            self.0.lock().unwrap().push((path.clone(), expires));
            Ok(url::Url::parse("https://signed.example.com/read").unwrap())
        }
    }
    #[derive(Debug, Default)]
    struct MetadataOnlyStore {
        inner: Arc<InMemory>,
        calls: Mutex<Vec<(&'static str, Path)>>,
        fail_head: std::sync::atomic::AtomicBool,
        blocked_upload: Option<Arc<()>>,
    }

    impl fmt::Display for MetadataOnlyStore {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("MetadataOnlyStore")
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for MetadataOnlyStore {
        async fn put_opts(
            &self,
            path: &Path,
            payload: object_store::PutPayload,
            options: PutOptions,
        ) -> object_store::Result<object_store::PutResult> {
            self.inner.put_opts(path, payload, options).await
        }
        async fn put_multipart_opts(
            &self,
            path: &Path,
            options: PutMultipartOptions,
        ) -> object_store::Result<Box<dyn MultipartUpload>> {
            if let Some(lifetime) = &self.blocked_upload {
                return Ok(Box::new(BlockedUpload(Arc::clone(lifetime))));
            }
            self.inner.put_multipart_opts(path, options).await
        }
        async fn get_opts(
            &self,
            path: &Path,
            options: object_store::GetOptions,
        ) -> object_store::Result<object_store::GetResult> {
            assert!(
                options.head,
                "existence-only operations must not open a full GET"
            );
            self.calls.lock().unwrap().push(("head", path.clone()));
            if self.fail_head.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(object_store::Error::Generic {
                    store: "test",
                    source: "HEAD failed".into(),
                });
            }
            self.inner.get_opts(path, options).await
        }
        fn delete_stream(
            &self,
            paths: futures_util::stream::BoxStream<'static, object_store::Result<Path>>,
        ) -> futures_util::stream::BoxStream<'static, object_store::Result<Path>> {
            self.inner.delete_stream(paths)
        }
        fn list(
            &self,
            prefix: Option<&Path>,
        ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>
        {
            self.inner.list(prefix)
        }
        async fn list_with_delimiter(
            &self,
            prefix: Option<&Path>,
        ) -> object_store::Result<object_store::ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }
        async fn copy_opts(
            &self,
            from: &Path,
            to: &Path,
            options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            self.calls.lock().unwrap().push(("copy", to.clone()));
            self.inner.copy_opts(from, to, options).await
        }
    }

    #[derive(Debug)]
    struct BlockedUpload(Arc<()>);

    #[async_trait::async_trait]
    impl MultipartUpload for BlockedUpload {
        fn put_part(&mut self, _: PutPayload) -> UploadPart {
            let lifetime = Arc::clone(&self.0);
            Box::pin(async move {
                let result = std::future::pending().await;
                drop(lifetime);
                result
            })
        }

        async fn complete(&mut self) -> object_store::Result<PutResult> {
            std::future::pending().await
        }

        async fn abort(&mut self) -> object_store::Result<()> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn expose_and_sign_use_head_and_repair_only_a_missing_live_object() {
        let connection = ActiveConnection::start().await.expect("active connection");
        for missing_live in [false, true] {
            let backend = Arc::new(MetadataOnlyStore::default());
            let bound = connection.bind(
                Arc::clone(&backend) as Arc<dyn ObjectStore>,
                "bucket",
                "project/app",
            );
            let files = StoredFiles::new(
                bound,
                ObjectSigner::new(Arc::new(RecordingSigner::default())),
                Some(url::Url::parse("https://cdn.example.com").unwrap()),
                &"dev".parse().unwrap(),
                tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION,
            );
            let id = Uuid::new_v4();
            let live = files.path(&live_key(&"dev".parse().unwrap(), id)).unwrap();
            let staged = files
                .path(&staging_key(&live_key(&"dev".parse().unwrap(), id)))
                .unwrap();
            backend
                .inner
                .put(&staged, Bytes::from_static(b"staged").into())
                .await
                .unwrap();
            if !missing_live {
                backend
                    .inner
                    .put(&live, Bytes::from_static(b"live").into())
                    .await
                    .unwrap();
            }
            files
                .signed_url(
                    &live_key(&"dev".parse().unwrap(), id),
                    Duration::from_secs(30),
                )
                .await
                .unwrap();
            files
                .expose(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
                .await
                .unwrap();
            {
                let calls = backend.calls.lock().unwrap();
                assert_eq!(calls.iter().filter(|(verb, _)| *verb == "head").count(), 2);
                assert_eq!(
                    calls
                        .iter()
                        .any(|(verb, to)| *verb == "copy" && to == &*live),
                    missing_live
                );
            }
            assert_eq!(backend.inner.head(&staged).await.is_err(), missing_live);
            let bytes = backend
                .inner
                .get(
                    &files
                        .path(&public_key(&live_key(&"dev".parse().unwrap(), id)))
                        .unwrap(),
                )
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap();
            assert_eq!(
                bytes.as_ref(),
                if missing_live {
                    &b"staged"[..]
                } else {
                    &b"live"[..]
                }
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn expose_and_sign_propagate_head_failures_without_repair() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let backend = Arc::new(MetadataOnlyStore::default());
        backend
            .fail_head
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let bound = connection.bind(
            Arc::clone(&backend) as Arc<dyn ObjectStore>,
            "bucket",
            "project/app",
        );
        let signer = Arc::new(RecordingSigner::default());
        let files = StoredFiles::new(
            bound,
            ObjectSigner::new(Arc::<RecordingSigner>::clone(&signer)),
            Some(url::Url::parse("https://cdn.example.com").unwrap()),
            &"dev".parse().unwrap(),
            tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION,
        );
        let id = Uuid::new_v4();
        assert_eq!(
            files
                .expose(&live_key(&"dev".parse().unwrap(), id), &mut Pool)
                .await
                .unwrap_err()
                .type_,
            FileStorageErrorType::Backend
        );
        assert_eq!(
            files
                .signed_url(
                    &live_key(&"dev".parse().unwrap(), id),
                    Duration::from_secs(30)
                )
                .await
                .unwrap_err()
                .type_,
            FileStorageErrorType::Backend
        );
        assert!(
            backend
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|(verb, _)| *verb == "head")
        );
        assert!(signer.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn signed_urls_confine_the_key_and_cap_lifetime() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (mut files, _) = store(&connection, false, None);
        let signer = Arc::new(RecordingSigner::default());
        files.signer = ObjectSigner::new(Arc::<RecordingSigner>::clone(&signer));
        let id = Uuid::new_v4();
        files.stage(id, &b"x"[..]).await.unwrap();
        files
            .signed_url(
                &live_key(&"dev".parse().unwrap(), id),
                Duration::from_secs(30),
            )
            .await
            .unwrap();
        files
            .signed_url(
                &live_key(&"dev".parse().unwrap(), id),
                Duration::from_hours(1),
            )
            .await
            .unwrap();
        assert!(
            files
                .signed_url(&live_key(&"dev".parse().unwrap(), id), Duration::ZERO)
                .await
                .is_err()
        );
        let calls = signer.0.lock().unwrap();
        assert_eq!(
            calls[0],
            (
                Path::from(format!(
                    "project/app/{}",
                    live_key(&"dev".parse().unwrap(), id)
                )),
                Duration::from_secs(30)
            )
        );
        assert_eq!(calls[1].1, MAX_URL_LIFETIME);
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn public_exposure_requires_a_cdn_origin_before_copying() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (files, backend) = store(&connection, false, None);
        assert_eq!(
            files
                .expose(
                    &live_key(&"dev".parse().unwrap(), Uuid::new_v4()),
                    &mut Pool
                )
                .await
                .unwrap_err()
                .type_,
            FileStorageErrorType::Refused
        );
        assert!(
            backend
                .list(None)
                .try_collect::<Vec<_>>()
                .await
                .unwrap()
                .is_empty()
        );
    }
}
