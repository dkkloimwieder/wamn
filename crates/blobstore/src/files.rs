//! Streaming storage for native file routes.
//!
//! The native caller authorizes the application binding before opening this store.
//! Upload to `<env>/_wamn_files/staging/<id>`, commit metadata, then call `finish`.
//! Public copies use `<env>/public/_wamn_files/live/<id>` beneath the binding prefix.

use std::{error::Error, fmt, time::Duration};

use tokio::io::{AsyncRead, AsyncReadExt as _};
use uuid::Uuid;
use wamn_connection::connection_facts::ConnectionSource;
use wamn_storage::store::{self, ObjectError, ObjectPath, ObjectSigner, ObjectStream, Upload};

use crate::intake::MAX_OBJECT_BYTES;
use crate::store::{BoundContainer, ConnectionAuthority, ContainerObjects, StoreError};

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
    authority: ConnectionAuthority,
    files: FileObjects,
}

#[derive(Clone)]
struct FileObjects {
    objects: ContainerObjects,
    signer: ObjectSigner,
    cdn_host: Option<url::Url>,
    env: wamn_registry::EnvName,
    deadline: tokio::time::Instant,
}

#[derive(Debug)]
struct FileUpload {
    metadata: StagedFile,
    path: ObjectPath,
    upload: Upload,
}

const FILE_CACHE_CONTROL: &str = "max-age=3600";

impl fmt::Debug for StoredFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileStore")
            .field("bound", &self.files.objects)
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
            authority: bound.authority,
            files: FileObjects::new(bound.objects, signer, cdn_host, env, deadline),
        }
    }

    /// The public origin for files in this store.
    pub fn cdn_host(&self) -> Option<&url::Url> {
        self.files.cdn_host.as_ref()
    }

    /// The connection generation that opened this store.
    pub fn generation(&self) -> i64 {
        self.authority.generation
    }

    /// The storage bucket for these files.
    pub fn bucket(&self) -> &str {
        self.files.objects.container()
    }

    /// The storage prefix for these files.
    pub fn prefix(&self) -> &str {
        self.files.objects.prefix()
    }

    fn permit<'a, 'connection>(
        &'a self,
        source: &'a mut ConnectionSource<'connection>,
    ) -> GenerationPermit<'a, 'connection> {
        GenerationPermit {
            authority: &self.authority,
            source,
        }
    }
}

trait FilePermit: Send {
    fn check(
        &mut self,
        operation: &'static str,
    ) -> impl Future<Output = Result<(), FileStorageError>> + Send;
}

struct GenerationPermit<'a, 'connection> {
    authority: &'a ConnectionAuthority,
    source: &'a mut ConnectionSource<'connection>,
}

impl FilePermit for GenerationPermit<'_, '_> {
    async fn check(&mut self, operation: &'static str) -> Result<(), FileStorageError> {
        self.authority
            .permit(operation, self.source)
            .await
            .map_err(|error| FileStorageError::new(FileStorageErrorType::Refused, operation, error))
    }
}

impl FileObjects {
    fn new(
        objects: ContainerObjects,
        signer: ObjectSigner,
        cdn_host: Option<url::Url>,
        env: &wamn_registry::EnvName,
        deadline: tokio::time::Instant,
    ) -> Self {
        Self {
            objects,
            signer,
            cdn_host,
            env: env.to_owned(),
            deadline,
        }
    }

    async fn run<T>(
        &self,
        operation: &'static str,
        work: impl Future<Output = Result<T, FileStorageError>>,
    ) -> Result<T, FileStorageError> {
        if tokio::time::Instant::now() >= self.deadline {
            return Err(FileStorageError::new(
                FileStorageErrorType::Deadline,
                operation,
                "invocation deadline elapsed",
            ));
        }
        tokio::time::timeout_at(self.deadline, work)
            .await
            .map_err(|error| {
                FileStorageError::new(FileStorageErrorType::Deadline, operation, error)
            })?
    }

    fn permit_write(&self, operation: &'static str) -> Result<(), FileStorageError> {
        self.objects
            .permit_write(operation)
            .map_err(|error| FileStorageError::new(FileStorageErrorType::Refused, operation, error))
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
        self.objects
            .path(key)
            .map_err(|error| FileStorageError::new(FileStorageErrorType::Refused, "key", error))
    }

    async fn receive(
        &self,
        id: Uuid,
        mut body: impl AsyncRead + Unpin + Send,
    ) -> Result<FileUpload, FileStorageError> {
        let blob_key = live_key(&self.env, id);
        let path = self.path(&staging_key(&blob_key))?;
        let mut upload = self
            .objects
            .store
            .start_upload(&path, FILE_CACHE_CONTROL, self.deadline)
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
        Ok(FileUpload {
            metadata: StagedFile {
                id,
                blob_key,
                size,
                sha256: wamn_digest::Digest::from(hash.finalize()),
            },
            path,
            upload,
        })
    }

    async fn put_empty(&self, path: &ObjectPath) -> Result<(), FileStorageError> {
        self.objects
            .store
            .put_empty(path, FILE_CACHE_CONTROL)
            .await
            .map_err(|error| backend("stage empty file", error))
    }

    async fn remove_key(
        &self,
        key: &str,
        permit: &mut impl FilePermit,
    ) -> Result<(), FileStorageError> {
        permit.check("delete").await?;
        match self.objects.store.delete(&self.path(key)?).await {
            Ok(()) => Ok(()),
            Err(error) if error.is_not_found() => Ok(()),
            Err(error) => Err(backend("delete", error)),
        }
    }

    async fn copy_staging(&self, blob_key: &str) -> Result<(), FileStorageError> {
        let live = self.path(blob_key)?;
        let staged = self.path(&staging_key(blob_key))?;
        self.objects
            .store
            .copy(&staged, &live)
            .await
            .map_err(|error| backend("repair", error))
    }

    async fn head(&self, key: &str, operation: &'static str) -> Result<(), FileStorageError> {
        self.objects
            .store
            .head(&self.path(key)?)
            .await
            .map(|_| ())
            .map_err(|error| backend(operation, error))
    }

    async fn read_live(
        &self,
        key: &str,
        permit: &mut impl FilePermit,
    ) -> Result<ObjectStream, FileStorageError> {
        permit.check("get").await?;
        self.objects
            .store
            .get(&self.path(key)?)
            .await
            .map(|result| store::deadline_stream(result, self.deadline))
            .map_err(|error| backend("get", error))
    }

    fn public_origin(&self) -> Result<url::Url, FileStorageError> {
        self.cdn_host.clone().ok_or_else(|| {
            FileStorageError::new(
                FileStorageErrorType::Refused,
                "expose",
                "public exposure requires cdn_host",
            )
        })
    }

    async fn copy_public(
        &self,
        blob_key: &str,
        media_type: &str,
        mut url: url::Url,
    ) -> Result<String, FileStorageError> {
        let live = self.path(blob_key)?;
        let public = self.path(&public_key(blob_key))?;
        self.objects
            .store
            .copy_public(
                &live,
                &public,
                FILE_CACHE_CONTROL,
                media_type,
                self.deadline,
            )
            .await
            .map_err(|error| backend("expose", error))?;
        url.set_path(public.as_ref());
        Ok(url.into())
    }

    async fn sign(&self, blob_key: &str, lifetime: Duration) -> Result<String, FileStorageError> {
        self.signer
            .signed_get(&self.path(blob_key)?, lifetime)
            .await
            .map_err(|error| backend("signed URL", error))
    }

    async fn stage(
        &self,
        id: Uuid,
        body: impl AsyncRead + Unpin + Send,
        permit: &mut impl FilePermit,
    ) -> Result<StagedFile, FileStorageError> {
        self.run("stage", async {
            permit.check("put").await?;
            self.permit_write("put")?;
            let FileUpload {
                metadata,
                path,
                upload,
            } = self.receive(id, body).await?;
            permit.check("put").await?;
            self.permit_write("put")?;
            if metadata.size == 0 {
                upload
                    .abort()
                    .await
                    .map_err(|error| backend("abort empty multipart", error))?;
                permit.check("put").await?;
                self.permit_write("put")?;
                self.put_empty(&path).await?;
            } else {
                upload
                    .finish()
                    .await
                    .map_err(|error| backend("stage", error))?;
            }
            Ok(metadata)
        })
        .await
    }

    async fn repair(
        &self,
        blob_key: &str,
        permit: &mut impl FilePermit,
    ) -> Result<(), FileStorageError> {
        permit.check("repair").await?;
        match self.copy_staging(blob_key).await {
            Ok(()) => self.remove_key(&staging_key(blob_key), permit).await,
            Err(error) if error.type_ == FileStorageErrorType::NotFound => {
                permit.check("repair").await?;
                self.head(blob_key, "repair").await
            }
            Err(error) => Err(error),
        }
    }

    async fn require_live(
        &self,
        blob_key: &str,
        permit: &mut impl FilePermit,
    ) -> Result<(), FileStorageError> {
        permit.check("head").await?;
        match self.head(blob_key, "head").await {
            Err(error) if error.type_ == FileStorageErrorType::NotFound => {
                self.repair(blob_key, permit).await
            }
            result => result,
        }
    }

    async fn get(
        &self,
        blob_key: &str,
        permit: &mut impl FilePermit,
    ) -> Result<ObjectStream, FileStorageError> {
        self.run("get", async {
            match self.read_live(blob_key, permit).await {
                Err(error) if error.type_ == FileStorageErrorType::NotFound => {
                    // Repair is a storage recovery action, also permitted for a read binding.
                    self.repair(blob_key, permit).await?;
                    self.read_live(blob_key, permit).await
                }
                result => result,
            }
        })
        .await
    }

    async fn discard_staged(
        &self,
        id: Uuid,
        permit: &mut impl FilePermit,
    ) -> Result<(), FileStorageError> {
        self.run("delete", async {
            self.permit_write("delete")?;
            self.remove_key(&staging_key(&live_key(&self.env, id)), permit)
                .await
        })
        .await
    }

    async fn finish(&self, id: Uuid, permit: &mut impl FilePermit) -> Result<(), FileStorageError> {
        self.run("finish", async {
            permit.check("put").await?;
            self.permit_write("put")?;
            self.repair(&live_key(&self.env, id), permit).await
        })
        .await
    }

    async fn delete(
        &self,
        blob_key: &str,
        permit: &mut impl FilePermit,
    ) -> Result<(), FileStorageError> {
        self.run("delete", async {
            permit.check("delete").await?;
            self.permit_write("delete")?;
            self.remove_key(&public_key(blob_key), permit).await?;
            self.remove_key(blob_key, permit).await?;
            self.remove_key(&staging_key(blob_key), permit).await
        })
        .await
    }

    async fn expose(
        &self,
        blob_key: &str,
        media_type: &str,
        permit: &mut impl FilePermit,
    ) -> Result<String, FileStorageError> {
        self.run("expose", async {
            permit.check("expose").await?;
            self.permit_write("expose")?;
            let origin = self.public_origin()?;
            // Establish the live object through the same staging recovery path.
            self.require_live(blob_key, permit).await?;
            permit.check("expose").await?;
            self.copy_public(blob_key, media_type, origin).await
        })
        .await
    }

    async fn unexpose(
        &self,
        blob_key: &str,
        permit: &mut impl FilePermit,
    ) -> Result<(), FileStorageError> {
        self.run("unexpose", async {
            permit.check("unexpose").await?;
            self.permit_write("unexpose")?;
            self.remove_key(&public_key(blob_key), permit).await
        })
        .await
    }

    async fn signed_url(
        &self,
        blob_key: &str,
        lifetime: Duration,
        permit: &mut impl FilePermit,
    ) -> Result<String, FileStorageError> {
        self.run("signed URL", async {
            permit.check("signed URL").await?;
            let lifetime = signed_lifetime(lifetime)?;
            self.require_live(blob_key, permit).await?;
            permit.check("signed URL").await?;
            self.sign(blob_key, lifetime).await
        })
        .await
    }
}

fn signed_lifetime(lifetime: Duration) -> Result<Duration, FileStorageError> {
    if lifetime.is_zero() {
        return Err(FileStorageError::new(
            FileStorageErrorType::Refused,
            "signed URL",
            "URL lifetime must be positive",
        ));
    }
    Ok(lifetime.min(MAX_URL_LIFETIME))
}

impl StoredFiles {
    /// Stream into staging using bounded multipart buffers and compute SHA-256.
    /// The caller must insert no row until this returns successfully.
    pub async fn stage(
        &self,
        id: Uuid,
        body: impl AsyncRead + Unpin + Send,
    ) -> Result<StagedFile, FileStorageError> {
        let mut source = ConnectionSource::Pool;
        let mut permit = self.permit(&mut source);
        self.files.stage(id, body, &mut permit).await
    }

    /// Return a streaming read, with repair when the committed row still names staged bytes.
    pub async fn get(&self, blob_key: &str) -> Result<ObjectStream, FileStorageError> {
        let mut source = ConnectionSource::Pool;
        let mut permit = self.permit(&mut source);
        self.files.get(blob_key, &mut permit).await
    }

    /// Remove only the staged upload after the metadata insert rolls back.
    pub async fn discard_staged(&self, id: Uuid) -> Result<(), FileStorageError> {
        let mut source = ConnectionSource::Pool;
        let mut permit = self.permit(&mut source);
        self.files.discard_staged(id, &mut permit).await
    }

    /// After metadata commit, copy staging to live and remove staging. Retries are safe.
    pub async fn finish(&self, id: Uuid) -> Result<(), FileStorageError> {
        let mut source = ConnectionSource::Pool;
        let mut permit = self.permit(&mut source);
        self.files.finish(id, &mut permit).await
    }

    /// Delete public, live, and staged objects after the metadata deletion succeeds.
    pub async fn delete(
        &self,
        blob_key: &str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), FileStorageError> {
        let mut permit = self.permit(source);
        self.files.delete(blob_key, &mut permit).await
    }

    /// Copy to the public namespace and return its generation's CDN URL.
    pub async fn expose(
        &self,
        blob_key: &str,
        media_type: &str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<String, FileStorageError> {
        let mut permit = self.permit(source);
        self.files.expose(blob_key, media_type, &mut permit).await
    }

    /// Remove the public origin object immediately. Retries are safe.
    pub async fn unexpose(
        &self,
        blob_key: &str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), FileStorageError> {
        let mut permit = self.permit(source);
        self.files.unexpose(blob_key, &mut permit).await
    }

    /// Sign a confined GET using the pinned generation, for at most fifteen minutes.
    pub async fn signed_url(
        &self,
        blob_key: &str,
        lifetime: Duration,
    ) -> Result<String, FileStorageError> {
        let mut source = ConnectionSource::Pool;
        let mut permit = self.permit(&mut source);
        self.files.signed_url(blob_key, lifetime, &mut permit).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::ready, sync::Arc};

    use bytes::Bytes;
    use futures_util::TryStreamExt as _;
    use object_store::{
        Attribute, MultipartUpload, ObjectStore, ObjectStoreExt as _, PutMultipartOptions,
        PutOptions, PutPayload, PutResult, UploadPart,
        memory::InMemory,
        path::Path,
        signer::{Method, Signer},
    };
    use std::{
        io,
        pin::Pin,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
        task::{Context, Poll},
    };
    use tokio::io::ReadBuf;
    use wamn_storage::store::Objects;

    fn store(read_only: bool, cdn: Option<&str>) -> (FileObjects, Arc<InMemory>) {
        let backend = Arc::new(InMemory::new());
        (
            files(
                Arc::clone(&backend) as Arc<dyn ObjectStore>,
                read_only,
                cdn,
                Arc::new(RecordingSigner::default()),
            ),
            backend,
        )
    }

    fn files(
        backend: Arc<dyn ObjectStore>,
        read_only: bool,
        cdn: Option<&str>,
        signer: Arc<RecordingSigner>,
    ) -> FileObjects {
        FileObjects::new(
            ContainerObjects::new(Objects::new(backend), "bucket", "project/app/", read_only),
            ObjectSigner::new(signer),
            cdn.map(|host| url::Url::parse(&format!("https://{host}")).unwrap()),
            &"dev".parse().unwrap(),
            tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION,
        )
    }

    impl<F, Fut> FilePermit for F
    where
        F: FnMut(&'static str) -> Fut + Send,
        Fut: Future<Output = Result<(), FileStorageError>> + Send,
    {
        fn check(
            &mut self,
            operation: &'static str,
        ) -> impl Future<Output = Result<(), FileStorageError>> + Send {
            self(operation)
        }
    }

    async fn allow(_: &'static str) -> Result<(), FileStorageError> {
        Ok(())
    }

    #[tokio::test]
    async fn discard_staged_removes_only_the_upload() {
        let (files, _) = store(false, None);
        let backend = &files.objects.store;
        let id = Uuid::new_v4();
        let staged = files.stage(id, &b"abc"[..], &mut allow).await.unwrap();
        let staging = files.path(&staging_key(&staged.blob_key)).unwrap();
        let live = files.path(&staged.blob_key).unwrap();
        let public = files.path(&public_key(&staged.blob_key)).unwrap();
        backend.copy(&staging, &live).await.unwrap();
        backend.copy(&staging, &public).await.unwrap();

        files.discard_staged(id, &mut allow).await.unwrap();

        assert!(backend.head(&staging).await.unwrap_err().is_not_found());
        backend.head(&live).await.unwrap();
        backend.head(&public).await.unwrap();
    }

    #[tokio::test]
    async fn get_reads_live_after_another_reader_repairs_the_file() {
        let (files, _) = store(false, None);
        let staged = files
            .stage(Uuid::new_v4(), &b"abc"[..], &mut allow)
            .await
            .unwrap();
        let key = &staged.blob_key;
        let mut other_permit = allow;
        // Let the second reader finish at the first permit after the live miss.
        let mut reads = [None, Some(files.get(key, &mut other_permit))].into_iter();
        let mut permit = |_| {
            let other = reads.next().flatten();
            async move {
                if let Some(read) = other {
                    drop(read.await?);
                }
                Ok(())
            }
        };
        let stream = files.get(key, &mut permit).await.unwrap();
        assert_eq!(
            stream.try_collect::<Vec<_>>().await.unwrap().concat(),
            b"abc"
        );
    }

    #[tokio::test]
    async fn get_recovers_a_staged_file_under_the_bound_prefix() {
        let backend = Arc::new(InMemory::new());
        let files = files(
            Arc::clone(&backend) as Arc<dyn ObjectStore>,
            false,
            Some("cdn.example.com"),
            Arc::new(RecordingSigner::default()),
        );
        let reader = self::files(
            Arc::clone(&backend) as Arc<dyn ObjectStore>,
            true,
            None,
            Arc::new(RecordingSigner::default()),
        );
        let id = Uuid::new_v4();
        let blob_key = live_key(&"dev".parse().unwrap(), id);
        let staged_path = Path::from(format!("project/app/dev/_wamn_files/staging/{id}"));
        let live_path = Path::from(format!("project/app/dev/_wamn_files/live/{id}"));
        let public_path = Path::from(format!("project/app/dev/public/_wamn_files/live/{id}"));
        let mut checks = 0;
        let mut refuse_commit = |operation| {
            checks += 1;
            ready(if checks == 2 {
                Err(FileStorageError::new(
                    FileStorageErrorType::Refused,
                    operation,
                    "generation changed",
                ))
            } else {
                Ok(())
            })
        };
        let refused = files.stage(id, &b"abc"[..], &mut refuse_commit).await;
        assert_eq!(refused.unwrap_err().type_, FileStorageErrorType::Refused);
        assert!(backend.list(None).try_next().await.unwrap().is_none());

        let staged = files.stage(id, &b"abc"[..], &mut allow).await.unwrap();
        assert_eq!(staged.size, 3);
        backend.head(&staged_path).await.unwrap();
        assert!(matches!(
            backend.head(&live_path).await,
            Err(object_store::Error::NotFound { .. })
        ));

        let stream = reader.get(&blob_key, &mut allow).await.unwrap();
        assert_eq!(
            stream.try_collect::<Vec<_>>().await.unwrap().concat(),
            b"abc"
        );
        assert_eq!(
            backend
                .get(&live_path)
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap(),
            b"abc"[..]
        );
        assert!(matches!(
            backend.head(&staged_path).await,
            Err(object_store::Error::NotFound { .. })
        ));
        files.finish(id, &mut allow).await.unwrap();

        for _ in 0..2 {
            files
                .expose(&blob_key, "text/plain", &mut allow)
                .await
                .unwrap();
        }
        backend.head(&public_path).await.unwrap();
        for _ in 0..2 {
            files.unexpose(&blob_key, &mut allow).await.unwrap();
        }
        assert!(matches!(
            backend.get(&public_path).await,
            Err(object_store::Error::NotFound { .. })
        ));
        for _ in 0..2 {
            files.delete(&blob_key, &mut allow).await.unwrap();
        }
        assert_eq!(
            files
                .get(&blob_key, &mut allow)
                .await
                .err()
                .expect("deleted file")
                .type_,
            FileStorageErrorType::NotFound
        );
    }

    #[tokio::test]
    async fn empty_and_multipart_uploads_report_size_and_hash() {
        let (files, backend) = store(false, Some("cdn.example.com"));
        for data in [Vec::new(), vec![42; 11 * 1024 * 1024]] {
            let id = Uuid::new_v4();
            let staged = files.stage(id, data.as_slice(), &mut allow).await.unwrap();
            assert_eq!(staged.id, id);
            assert_eq!(staged.blob_key, live_key(&"dev".parse().unwrap(), id));
            assert_eq!(staged.size, data.len() as u64);
            assert_eq!(staged.sha256, wamn_digest::bytes_sha256(&data));
            files.finish(id, &mut allow).await.unwrap();
            let stream = files.get(&staged.blob_key, &mut allow).await.unwrap();
            assert_eq!(stream.try_collect::<Vec<_>>().await.unwrap().concat(), data);
            let live = files.path(&staged.blob_key).unwrap();
            let private = backend.get(&live).await.unwrap().attributes;
            assert!(private.get(&Attribute::ContentDisposition).is_none());
            let media_type = "text/html";
            files
                .expose(&staged.blob_key, media_type, &mut allow)
                .await
                .unwrap();
            let public = files.path(&public_key(&staged.blob_key)).unwrap();
            let attributes = backend.get(&public).await.unwrap().attributes;
            assert_eq!(
                attributes.get(&Attribute::ContentType).unwrap().as_ref(),
                media_type
            );
            assert_eq!(
                attributes
                    .get(&Attribute::ContentDisposition)
                    .unwrap()
                    .as_ref(),
                "attachment"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stage_deadline_stops_the_upload_and_its_tasks() {
        for (bytes, expected) in [
            (6 * 1024 * 1024, FileStorageErrorType::Body),
            (11 * 1024 * 1024, FileStorageErrorType::Deadline),
        ] {
            let upload_lifetime = Arc::new(());
            let backend = Arc::new(RecordingStore {
                blocked_upload: Some(Arc::clone(&upload_lifetime)),
                ..RecordingStore::default()
            });
            let files = files(
                Arc::clone(&backend) as Arc<dyn ObjectStore>,
                false,
                None,
                Arc::new(RecordingSigner::default()),
            );
            let deadline = files.deadline;
            let idle_references = Arc::strong_count(&upload_lifetime);
            let started = AtomicBool::new(false);
            let body = ObservedRead {
                reader: tokio::io::repeat(42).take(bytes).chain(BrokenBody),
                started: &started,
            };
            let mut permit = allow;
            let result = tokio::select! {
                result = files.stage(Uuid::new_v4(), body, &mut permit) => result,
                () = tokio::time::sleep_until(deadline + Duration::from_secs(1)) => {
                    panic!("stage did not return at its deadline");
                }
            };
            assert_eq!(result.unwrap_err().type_, expected);
            assert!(
                started.load(Ordering::Relaxed),
                "the upload must start before the deadline"
            );
            let now = tokio::time::Instant::now();
            if expected == FileStorageErrorType::Deadline {
                // Tokio rounds up the deadline and advances paused time in whole milliseconds.
                let latest = deadline + Duration::from_millis(2);
                assert!(
                    (deadline..latest).contains(&now),
                    "timeout at {now:?} is outside timer precision for {deadline:?}"
                );
            } else {
                assert!(now < deadline);
            }
            tokio::task::yield_now().await;
            tokio::time::sleep_until(deadline).await;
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
        }
    }

    struct ObservedRead<'a, R> {
        reader: R,
        started: &'a AtomicBool,
    }

    impl<R: AsyncRead + Unpin> AsyncRead for ObservedRead<'_, R> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            self.started.store(true, Ordering::Relaxed);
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
    #[tokio::test(start_paused = true)]
    async fn failed_and_cancelled_bodies_leave_no_committed_object() {
        let (mut files, backend) = store(false, None);
        let too_large = tokio::io::repeat(0).take(MAX_OBJECT_BYTES as u64 + 1);
        let overflow_id = Uuid::new_v4();
        assert_eq!(
            files
                .receive(overflow_id, too_large)
                .await
                .unwrap_err()
                .type_,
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
            files.receive(id, BrokenBody).await.unwrap_err().type_,
            FileStorageErrorType::Body
        );
        let (body, _sender) = tokio::io::duplex(1024);
        let started = AtomicBool::new(false);
        files.deadline = tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION;
        let cancel_at = files.deadline - Duration::from_secs(1);
        let operation = files.receive(
            id,
            ObservedRead {
                reader: body,
                started: &started,
            },
        );
        assert!(tokio::time::timeout_at(cancel_at, operation).await.is_err());
        assert!(
            started.load(Ordering::Relaxed),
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
    async fn raw_mutations_cannot_overwrite_or_remove_private_or_public_files() {
        let (files, backend) = store(false, None);
        let id = Uuid::new_v4();
        let live = live_key(&"dev".parse().unwrap(), id);
        let staged = staging_key(&live);
        let public = public_key(&live);
        let private_and_public = [&staged, &live, &public];
        for key in private_and_public {
            backend
                .put(
                    &Path::from(format!("project/app/{key}")),
                    Bytes::from_static(b"original").into(),
                )
                .await
                .unwrap();
        }
        files.objects.put("ordinary", vec![1]).await.unwrap();
        let other_keys = [
            format!("dev//public//_wamn_files/live/{id}"),
            format!("prod/_wamn_files/live/{id}"),
            format!("prod/public/_wamn_files/live/{id}"),
        ];
        for key in private_and_public.into_iter().chain(&other_keys) {
            assert!(matches!(
                files.objects.put(key, vec![2]).await,
                Err(StoreError::Refused { .. })
            ));
            assert!(matches!(
                files.objects.delete(key).await,
                Err(StoreError::Refused { .. })
            ));
        }
        files.objects.clear(|_| ready(Ok(()))).await.unwrap();
        assert!(!files.objects.has("ordinary").await.unwrap());
        assert!(files.path("../other/secret").is_err());
        for key in private_and_public {
            let path = Path::from(format!("project/app/{key}"));
            assert_eq!(
                backend.get(&path).await.unwrap().bytes().await.unwrap(),
                b"original"[..]
            );
        }
        files
            .objects
            .put("_wamn_files_backup/item", vec![3])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn read_binding_refuses_file_writes() {
        let backend = Arc::new(InMemory::new());
        let files = files(
            Arc::clone(&backend) as Arc<dyn ObjectStore>,
            true,
            Some("cdn.example.com"),
            Arc::new(RecordingSigner::default()),
        );
        let id = Uuid::new_v4();
        let key = live_key(&"dev".parse().unwrap(), id);
        let staged = Path::from(format!("project/app/dev/_wamn_files/staging/{id}"));
        let live = Path::from(format!("project/app/dev/_wamn_files/live/{id}"));
        let public = Path::from(format!("project/app/dev/public/_wamn_files/live/{id}"));
        let objects = [
            (&staged, b"staged"),
            (&live, b"before"),
            (&public, b"public"),
        ];
        for (path, body) in objects {
            backend
                .put(path, Bytes::from_static(body).into())
                .await
                .unwrap();
        }

        for (operation, result) in [
            (
                "stage",
                files
                    .stage(Uuid::new_v4(), BrokenBody, &mut allow)
                    .await
                    .map(|_| ()),
            ),
            ("finish", files.finish(id, &mut allow).await),
            ("delete", files.delete(&key, &mut allow).await),
            (
                "expose",
                files
                    .expose(&key, "text/plain", &mut allow)
                    .await
                    .map(|_| ()),
            ),
            ("unexpose", files.unexpose(&key, &mut allow).await),
        ] {
            assert_eq!(
                result.expect_err(operation).type_,
                FileStorageErrorType::Refused,
                "{operation}"
            );
        }
        let stream = files.get(&key, &mut allow).await.unwrap();
        assert_eq!(
            stream.try_collect::<Vec<_>>().await.unwrap().concat(),
            b"before"
        );
        assert_eq!(
            backend.get(&staged).await.unwrap().bytes().await.unwrap(),
            b"staged"[..]
        );
        assert_eq!(
            backend.get(&public).await.unwrap().bytes().await.unwrap(),
            b"public"[..]
        );
        let mut actual = backend
            .list(None)
            .map_ok(|object| object.location)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        actual.sort_unstable();
        let mut expected = objects.map(|(path, _)| path.clone());
        expected.sort_unstable();
        assert_eq!(actual, expected);
    }

    #[derive(Debug, Default)]
    struct RecordingSigner {
        calls: Mutex<Vec<(Path, Duration)>>,
        require_live: Option<Arc<InMemory>>,
    }
    #[async_trait::async_trait]
    impl Signer for RecordingSigner {
        async fn signed_url(
            &self,
            method: Method,
            path: &Path,
            expires: Duration,
        ) -> object_store::Result<url::Url> {
            assert_eq!(method, Method::GET);
            if let Some(store) = &self.require_live {
                store.head(path).await?;
            }
            self.calls.lock().unwrap().push((path.clone(), expires));
            Ok(url::Url::parse("https://signed.example.com/read").unwrap())
        }
    }
    #[derive(Debug, Default)]
    struct RecordingStore {
        inner: Arc<InMemory>,
        fail_head: AtomicBool,
        reads: Mutex<Vec<(Path, bool)>>,
        copies: Mutex<Vec<Path>>,
        blocked_upload: Option<Arc<()>>,
    }

    impl fmt::Display for RecordingStore {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("RecordingStore")
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for RecordingStore {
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
            self.reads
                .lock()
                .unwrap()
                .push((path.clone(), options.head));
            if options.head && self.fail_head.load(Ordering::SeqCst) {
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
            self.copies.lock().unwrap().push(to.clone());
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
    async fn head_checks_the_live_key_and_public_copy_uses_live_bytes() {
        let backend = Arc::new(RecordingStore::default());
        let files = files(
            Arc::clone(&backend) as Arc<dyn ObjectStore>,
            false,
            Some("cdn.example.com"),
            Arc::new(RecordingSigner::default()),
        );
        let id = Uuid::new_v4();
        let blob_key = live_key(&"dev".parse().unwrap(), id);
        let live = Path::from(format!("project/app/{blob_key}"));
        let staged = Path::from(format!("project/app/dev/_wamn_files/staging/{id}"));
        backend
            .inner
            .put(&staged, Bytes::from_static(b"staged").into())
            .await
            .unwrap();
        assert_eq!(
            files.head(&blob_key, "head").await.unwrap_err().type_,
            FileStorageErrorType::NotFound
        );

        backend
            .inner
            .put(&live, Bytes::from_static(b"live").into())
            .await
            .unwrap();
        files.head(&blob_key, "head").await.unwrap();
        let url = files
            .copy_public(&blob_key, "text/plain", files.public_origin().unwrap())
            .await
            .unwrap();
        let public = Path::from(format!("project/app/dev/public/_wamn_files/live/{id}"));
        assert_eq!(url, format!("https://cdn.example.com/{public}"));
        assert_eq!(
            backend
                .inner
                .get(&public)
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap(),
            b"live"[..]
        );
    }

    #[tokio::test]
    async fn expose_and_sign_propagate_head_failures_without_copying_or_signing() {
        let backend = Arc::new(RecordingStore::default());
        let signer = Arc::new(RecordingSigner::default());
        let key = live_key(&"dev".parse().unwrap(), Uuid::new_v4());
        let without_cdn = files(
            Arc::clone(&backend) as Arc<dyn ObjectStore>,
            false,
            None,
            Arc::clone(&signer),
        );
        let refused = without_cdn.expose(&key, "text/plain", &mut allow).await;
        assert_eq!(refused.unwrap_err().type_, FileStorageErrorType::Refused);
        assert!(backend.inner.list(None).try_next().await.unwrap().is_none());
        assert!(backend.reads.lock().unwrap().is_empty());
        backend.fail_head.store(true, Ordering::SeqCst);
        let files = files(
            Arc::clone(&backend) as Arc<dyn ObjectStore>,
            false,
            Some("cdn.example.com"),
            Arc::clone(&signer),
        );
        let path = Path::from(format!("project/app/{key}"));
        backend
            .inner
            .put(&path, Bytes::from_static(b"live").into())
            .await
            .unwrap();
        let exposed = files.expose(&key, "text/plain", &mut allow).await;
        assert_eq!(exposed.unwrap_err().type_, FileStorageErrorType::Backend);
        let sign_error = files
            .signed_url(&key, Duration::from_secs(30), &mut allow)
            .await
            .unwrap_err();
        assert_eq!(sign_error.type_, FileStorageErrorType::Backend);
        assert_eq!(
            *backend.reads.lock().unwrap(),
            [(path.clone(), true), (path, true)]
        );
        assert!(backend.copies.lock().unwrap().is_empty());
        assert!(signer.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn signed_urls_confine_the_key_and_cap_lifetime() {
        let backend = Arc::new(RecordingStore::default());
        let signer = Arc::new(RecordingSigner {
            require_live: Some(Arc::clone(&backend.inner)),
            ..RecordingSigner::default()
        });
        let files = files(
            Arc::clone(&backend) as Arc<dyn ObjectStore>,
            false,
            None,
            Arc::clone(&signer),
        );
        let public_files = self::files(
            Arc::clone(&backend) as Arc<dyn ObjectStore>,
            false,
            Some("cdn.example.com"),
            Arc::clone(&signer),
        );
        for (expose, missing_live) in [(false, false), (false, true), (true, false), (true, true)] {
            let id = Uuid::new_v4();
            let key = live_key(&"dev".parse().unwrap(), id);
            let live = Path::from(format!("project/app/dev/_wamn_files/live/{id}"));
            let staged = Path::from(format!("project/app/dev/_wamn_files/staging/{id}"));
            let public = Path::from(format!("project/app/dev/public/_wamn_files/live/{id}"));
            let staged_data = b"staged";
            backend
                .inner
                .put(&staged, Bytes::from_static(staged_data).into())
                .await
                .unwrap();
            let expected = if missing_live {
                staged_data.as_slice()
            } else {
                let live_data = b"live";
                backend
                    .inner
                    .put(&live, Bytes::from_static(live_data).into())
                    .await
                    .unwrap();
                live_data.as_slice()
            };

            let mut expected_copies = Vec::new();
            if missing_live {
                expected_copies.push(&live);
            }
            let mut expected_reads = vec![(live.clone(), true)];
            if expose {
                public_files
                    .expose(&key, "text/plain", &mut allow)
                    .await
                    .unwrap();
                expected_reads.push((live.clone(), false));
                assert_eq!(
                    backend
                        .inner
                        .get(&public)
                        .await
                        .unwrap()
                        .bytes()
                        .await
                        .unwrap(),
                    expected
                );
            } else {
                let (requested, expires) = if missing_live {
                    (Duration::from_secs(30), Duration::from_secs(30))
                } else {
                    (Duration::from_hours(1), Duration::from_mins(15))
                };
                files.signed_url(&key, requested, &mut allow).await.unwrap();
                let calls = std::mem::take(&mut *signer.calls.lock().unwrap());
                assert_eq!(calls, [(live.clone(), expires)]);
            }
            let reads = std::mem::take(&mut *backend.reads.lock().unwrap());
            assert_eq!(reads, expected_reads);
            let copies = std::mem::take(&mut *backend.copies.lock().unwrap());
            assert_eq!(copies.iter().collect::<Vec<_>>(), expected_copies);
            assert_eq!(
                matches!(
                    backend.inner.head(&staged).await,
                    Err(object_store::Error::NotFound { .. })
                ),
                missing_live
            );
            assert_eq!(
                backend
                    .inner
                    .get(&live)
                    .await
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap(),
                expected
            );
        }
        let key = live_key(&"dev".parse().unwrap(), Uuid::new_v4());
        assert_eq!(
            files
                .signed_url(&key, Duration::ZERO, &mut allow)
                .await
                .unwrap_err()
                .type_,
            FileStorageErrorType::Refused
        );
        assert!(signer.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn public_exposure_requires_a_cdn_origin() {
        let (files, _) = store(false, None);
        assert_eq!(
            files.public_origin().unwrap_err().type_,
            FileStorageErrorType::Refused
        );
    }
}
