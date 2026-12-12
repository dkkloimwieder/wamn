//! Native streaming file routes and operation-only signed reads.
//!
//! Uploads finish staging before the metadata transaction. File reads use
//! the active connection generation. No guest receives a body.
//!
//! POST `/api/<app>/files?binding=<alias>&name=<filename>` sends the raw
//! request body. Its Content-Type supplies the media type. GET
//! `/api/<app>/files/<id>` serves the stored bytes as an attachment after session admission.

use bytes::Bytes;
use futures_util::TryStreamExt as _;
use http_body_util::{BodyExt as _, StreamBody};
use hyper::body::{Body as _, Frame};
use std::collections::BTreeMap;
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, ReadBuf};
use wamn_routes::host_operations as routes;
pub(crate) use wamn_routes::host_wire::FileExposeRequestExposure as Exposure;
use wamn_routes::host_wire::{
    FileDeleteRequest, FileDeleteResult, FileExposeRequest, FileExposeResult, FilePutResult,
};
use wamn_routes::{HostAttachment, HostOperation, HostRouteSet};
use wasmtime_wasi_http::WasiBody;

use serde_json::{Value, json};
use uuid::Uuid;
use wamn_app::app_config::{AppConfig, AppConnection};
use wamn_app::ingress::{self, AuthenticatedCaller, CredentialType, Header, RoutePolicy};
use wamn_app::native_routes::FILE_UNAVAILABLE;
use wamn_blobstore::client::ObjectStorage;
use wamn_blobstore::files::{FileStorageError, FileStorageErrorType, StoredFiles};
use wamn_connection::connection_facts::{ConnectionDefinition, ConnectionSource};
use wamn_engine::ingress::IngressRouting;
use wamn_http::native_routes::{error_response, json_response};
use wamn_identity_protocol::PrincipalId;
use wamn_package::canonical_name::CanonicalName;
use wamn_package::{ComponentConnectionType, ConnectionMode, PackageName};
use wamn_postgres::WamnPostgres;

use crate::file_catalog::{self, FileExposure, FileInsert, FileLock, FileRecord};

/// Refusals defined by the file operation contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRefusal {
    InvalidInput,
    PermissionDenied,
    NotFound,
    Private,
    BindingRefused,
    Referenced,
    CdnHostRequired,
}

impl FileRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::PermissionDenied => "permission_denied",
            Self::NotFound => "file_not_found",
            Self::Private => "file_private",
            Self::BindingRefused => "binding_refused",
            Self::Referenced => "file_referenced",
            Self::CdnHostRequired => "cdn_host_required",
        }
    }
    fn status(self) -> u16 {
        match self {
            Self::InvalidInput => 400,
            Self::PermissionDenied | Self::Private | Self::BindingRefused => 403,
            Self::NotFound => 404,
            Self::Referenced | Self::CdnHostRequired => 409,
        }
    }
}

/// A file failure with the input field, refusal, and original cause.
#[derive(Debug)]
pub struct FileError {
    pub refusal: Option<FileRefusal>,
    pub field: &'static str,
    source: Option<anyhow::Error>,
}

impl FileError {
    /// Retain the underlying failure for a declared refusal.
    pub(crate) fn with_source(mut self, source: impl Into<anyhow::Error>) -> Self {
        self.source = Some(source.into());
        self
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.source {
            Some(error) => write!(f, "file {} failed: {error}", self.field),
            None => write!(f, "file {} refused: {:?}", self.field, self.refusal),
        }
    }
}
impl std::error::Error for FileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(std::convert::AsRef::as_ref)
    }
}
pub(crate) fn refused(refusal: FileRefusal, field: &'static str) -> FileError {
    FileError {
        refusal: Some(refusal),
        field,
        source: None,
    }
}
pub(crate) fn failed(field: &'static str, source: impl Into<anyhow::Error>) -> FileError {
    FileError {
        refusal: None,
        field,
        source: Some(source.into()),
    }
}
impl From<FileStorageError> for FileError {
    fn from(error: FileStorageError) -> Self {
        let refusal = match error.type_ {
            FileStorageErrorType::NotFound => Some(FileRefusal::NotFound),
            FileStorageErrorType::Refused => Some(FileRefusal::BindingRefused),
            FileStorageErrorType::Body => Some(FileRefusal::InvalidInput),
            FileStorageErrorType::Backend | FileStorageErrorType::Deadline => None,
        };
        Self {
            refusal,
            field: "binding",
            source: Some(error.into()),
        }
    }
}

pub(crate) fn valid_media_type(value: &str) -> bool {
    !value.is_empty()
        && value.is_ascii()
        && !value.bytes().any(|byte| byte < 32 || byte == 127)
        && value.contains('/')
}

/// Active generation selected by the registry reader.
struct FileConnection {
    id: Uuid,
    generation: i64,
    read_only: bool,
}

struct UploadMetadata<'a> {
    name: &'a str,
    media_type: &'a str,
}

/// File handlers of one released application environment.
pub struct FileRoutes {
    pub(crate) context: Arc<wamn_connection::invocation::ReleaseContext>,
    pub(crate) database: Arc<WamnPostgres>,
    pub(crate) storage: Arc<ObjectStorage>,
}
impl fmt::Debug for FileRoutes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileRoutes")
            .field("app", &self.context.release.app)
            .field("project", &self.context.release.project)
            .finish_non_exhaustive()
    }
}

/// A session advisory lock holds no database transaction during object I/O.
impl FileRoutes {
    pub(crate) fn new(
        context: Arc<wamn_connection::invocation::ReleaseContext>,
        database: Arc<WamnPostgres>,
        storage: Arc<ObjectStorage>,
    ) -> Self {
        Self {
            context,
            database,
            storage,
        }
    }

    /// The application configuration for these file routes.
    pub fn app_config(&self) -> &AppConfig {
        &self.context.release
    }

    /// Resolve an application's binding or an existing file's active generation.
    async fn lookup(
        &self,
        binding: Option<&wamn_package::canonical_name::CanonicalName>,
        pinned: Option<Uuid>,
        source: &mut ConnectionSource<'_>,
    ) -> Result<FileConnection, FileError> {
        let release = &self.context.release;
        let (id, read_only) = match binding {
            None => (
                pinned.ok_or_else(|| refused(FileRefusal::BindingRefused, "connection"))?,
                false,
            ),
            Some(name) => {
                let mut encoded = Uuid::encode_buffer();
                let pinned_text = pinned.map(|id| id.hyphenated().encode_lower(&mut encoded));
                let (binding, package) = store_bindings(release, name)
                    .find(|(binding, _)| {
                        pinned_text
                            .as_deref()
                            .is_none_or(|id| id == binding.connection_id)
                    })
                    .ok_or_else(|| refused(FileRefusal::BindingRefused, "binding"))?;
                let read_only = match (&binding.mode, package) {
                    (ConnectionMode::Read, _) => Some(true),
                    (ConnectionMode::Write, _) => Some(false),
                    (mode, Some(package)) => mode.read_only(package, &binding.name),
                    (ConnectionMode::ByBinding(_), None) => None,
                }
                .ok_or_else(|| refused(FileRefusal::BindingRefused, "connection mode"))?;
                (
                    match pinned {
                        Some(id) => id,
                        None => binding
                            .connection_id
                            .parse()
                            .map_err(|error| failed("binding", error))?,
                    },
                    read_only,
                )
            }
        };
        let answer = self
            .context
            .connections
            .answer_from(&id, source)
            .await
            .map_err(|error| failed("binding", error))?
            .filter(|answer| {
                answer.fact.status == wamn_connection::connection_memory::ConnectionStatus::Active
            })
            .ok_or_else(|| refused(FileRefusal::BindingRefused, "connection"))?;
        // A stored file can use its active connection without a current app declaration.
        if !matches!(&answer.definition, ConnectionDefinition::Blobstore(_)) {
            return Err(refused(FileRefusal::BindingRefused, "connection"));
        }
        Ok(FileConnection {
            id,
            generation: answer.fact.active_generation,
            read_only,
        })
    }

    async fn store(
        &self,
        app: &wamn_registry::AppName,
        binding: Option<&wamn_package::canonical_name::CanonicalName>,
        pinned: Option<Uuid>,
        write: bool,
        deadline: tokio::time::Instant,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(FileConnection, StoredFiles), FileError> {
        if app != &self.context.release.app {
            return Err(refused(FileRefusal::BindingRefused, "app"));
        }
        if binding.is_some_and(|alias| !declares_store(&self.context.release, alias)) {
            return Err(refused(FileRefusal::BindingRefused, "binding"));
        }
        let connection = self.lookup(binding, pinned, source).await?;
        require_binding(&connection, write)?;
        let store = self
            .storage
            .open_files(
                &self.context,
                connection.id,
                connection.read_only,
                deadline,
                source,
            )
            .await?;
        Ok((connection, store))
    }

    async fn record(
        &self,
        principal: &PrincipalId,
        app: &wamn_registry::AppName,
        id: Uuid,
        attachment: &HostAttachment,
    ) -> Result<FileRecord, FileError> {
        self.require_file_app(app)?;
        file_catalog::record(
            &self.database,
            &self.context.release.project,
            principal,
            &file_operation(attachment),
            app,
            id,
        )
        .await
    }

    fn require_file_app(&self, app: &wamn_registry::AppName) -> Result<(), FileError> {
        if app != &self.context.release.app {
            return Err(refused(FileRefusal::NotFound, "file_id"));
        }
        Ok(())
    }

    /// Stage bytes, commit one row, then promote staging to the live key.
    async fn put(
        &self,
        principal: &PrincipalId,
        attachment: &HostAttachment,
        app: &wamn_registry::AppName,
        binding: &CanonicalName,
        UploadMetadata { name, media_type }: UploadMetadata<'_>,
        mut body: impl AsyncRead + Unpin + Send,
    ) -> Result<Uuid, FileError> {
        let deadline = tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION;
        if name.is_empty() || name.contains(['\0', '\r', '\n']) || !valid_media_type(media_type) {
            return Err(refused(FileRefusal::InvalidInput, "metadata"));
        }
        let (connection, store) = self
            .store(
                app,
                Some(binding),
                None,
                true,
                deadline,
                &mut ConnectionSource::Pool,
            )
            .await?;
        let id = Uuid::new_v4();
        let staged = store.stage(id, &mut body).await?;
        let size = i64::try_from(staged.size).map_err(|error| failed("size", error))?;
        file_catalog::insert(
            &self.database,
            &self.context.release.project,
            principal,
            &file_operation(attachment),
            FileInsert {
                id,
                app,
                connection_id: connection.id,
                name,
                media_type,
                size,
                sha256: &staged.sha256,
                blob_key: &staged.blob_key,
            },
        )
        .await?;
        // A committed row remains readable through staging if promotion fails.
        if let Err(error) = store.finish(id).await {
            tracing::warn!(%error, %id, "file promotion deferred to the next read");
        }
        Ok(id)
    }

    /// Only a session with file.get reaches the application URL, including public files.
    async fn get(
        &self,
        principal: &PrincipalId,
        attachment: &HostAttachment,
        credential: CredentialType,
        app: &wamn_registry::AppName,
        id: Uuid,
    ) -> Result<hyper::Response<WasiBody>, FileError> {
        let deadline = tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION;
        if credential != CredentialType::Session {
            return Err(refused(FileRefusal::PermissionDenied, "session"));
        }
        let row = self.record(principal, app, id, attachment).await?;
        require_exposure(row.exposure)?;
        let (_, store) = self
            .store(
                app,
                None,
                Some(row.connection_id),
                false,
                deadline,
                &mut ConnectionSource::Pool,
            )
            .await?;
        let body = store
            .get(&row.blob_key)
            .await?
            .map_ok(Frame::data)
            .map_err(|error| {
                tracing::warn!(%error, "file response stream failed");
                wasmtime_wasi_http::Error::InternalError(Some("file response stream failed".into()))
            });
        hyper::Response::builder()
            .status(200)
            .header("content-type", &row.media_type)
            .header("content-length", row.size)
            .header("content-security-policy", "sandbox; default-src 'none'")
            .header("content-disposition", "attachment")
            .header("cache-control", "private, no-store")
            .header("x-content-type-options", "nosniff")
            .body(StreamBody::new(body).boxed_unsync())
            .map_err(|error| failed("response", error))
    }

    async fn delete(
        &self,
        caller: &AuthenticatedCaller,
        attachment: &HostAttachment,
        request: FileDeleteRequest,
    ) -> Result<Value, FileError> {
        let deadline = tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION;
        let principal = principal(caller, attachment)?;
        let mut lock = file_catalog::lock(
            &self.database,
            &self.context.release.project,
            &principal,
            &file_operation(attachment),
            request.file_id,
        )
        .await?;
        let result = self.delete_locked(&mut lock, request, deadline).await;
        lock.unlock().await;
        result
    }

    async fn delete_locked(
        &self,
        lock: &mut FileLock,
        request: FileDeleteRequest,
        deadline: tokio::time::Instant,
    ) -> Result<Value, FileError> {
        self.require_file_app(&request.app)?;
        let file_id = request.file_id;
        let row = lock.record(&request.app, file_id).await?;
        let (_, store) = self
            .store(
                &request.app,
                Some(&request.binding),
                Some(row.connection_id),
                true,
                deadline,
                &mut lock.source(),
            )
            .await?;
        file_catalog::delete(lock, &request.app, file_id).await?;
        if let Err(error) = store.delete(&row.blob_key, &mut lock.source()).await {
            // The host logs the object deletion failure. It returns success
            // because the metadata deletion committed.
            tracing::warn!(%error, file_id = %file_id, connection_id = %row.connection_id,
                generation = store.generation(), object_key = %row.blob_key,
                bucket = store.bucket(), prefix = store.prefix(),
                "file metadata deletion committed but object cleanup failed");
        }
        routes::FILE_DELETE
            .answer(FileDeleteResult {
                file_id: file_id.to_string(),
            })
            .map_err(|error| failed("response", error))
    }

    async fn expose(
        &self,
        caller: &AuthenticatedCaller,
        attachment: &HostAttachment,
        request: FileExposeRequest,
    ) -> Result<Value, FileError> {
        let deadline = tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION;
        let principal = principal(caller, attachment)?;
        let mut lock = file_catalog::lock(
            &self.database,
            &self.context.release.project,
            &principal,
            &file_operation(attachment),
            request.file_id,
        )
        .await?;
        let result = self.expose_locked(&mut lock, request, deadline).await;
        lock.unlock().await;
        result
    }

    async fn expose_locked(
        &self,
        lock: &mut FileLock,
        request: FileExposeRequest,
        deadline: tokio::time::Instant,
    ) -> Result<Value, FileError> {
        self.require_file_app(&request.app)?;
        let file_id = request.file_id;
        let row = lock.record(&request.app, file_id).await?;
        let mut source = lock.source();
        let (_, store) = self
            .store(
                &request.app,
                Some(&request.binding),
                Some(row.connection_id),
                true,
                deadline,
                &mut source,
            )
            .await?;
        if request.exposure == Exposure::Public && store.cdn_host().is_none() {
            return Err(refused(FileRefusal::CdnHostRequired, "exposure"));
        }
        let published = request.exposure == Exposure::Public && row.exposure != Exposure::Public;
        let url = change_exposure(
            &store,
            &row.blob_key,
            row.exposure,
            row.url,
            request.exposure,
            &mut source,
        )
        .await?;
        let written = file_catalog::set_exposure(
            lock,
            FileExposure {
                app: &request.app,
                id: file_id,
                exposure: request.exposure,
                url: url.as_deref(),
            },
        )
        .await?;
        if let Err(error) = written {
            // A confirmed rollback can remove a newly copied public object.
            // A lost COMMIT answer remains uncertain and reaches the caller above.
            if published
                && let Err(cleanup) = store.unexpose(&row.blob_key, &mut lock.source()).await
            {
                tracing::warn!(%cleanup, file_id = %file_id, "public copy cleanup after catalog rollback failed");
            }
            return Err(error);
        }
        routes::FILE_EXPOSE
            .answer(FileExposeResult {
                file_id: file_id.to_string(),
                exposure: request.exposure,
                url,
            })
            .map_err(|error| failed("response", error))
    }

    /// Sign a file under the operation authority retained by SQL after commit or replay.
    pub(super) async fn signed_url(
        &self,
        principal: &PrincipalId,
        id: Uuid,
        lifetime: Duration,
        deadline: tokio::time::Instant,
    ) -> Result<String, FileError> {
        let app = &self.context.release.app;
        let (_, attachment) = file_attachment(HostOperation::FileGet);
        let row = self.record(principal, app, id, attachment).await?;
        let (_, store) = self
            .store(
                app,
                None,
                Some(row.connection_id),
                false,
                deadline,
                &mut ConnectionSource::Pool,
            )
            .await?;
        store
            .signed_url(&row.blob_key, lifetime)
            .await
            .map_err(Into::into)
    }

    pub async fn handle(
        &self,
        attachment: &HostAttachment,
        caller: &AuthenticatedCaller,
        payload: &Value,
    ) -> Result<Value, FileError> {
        match attachment.route.operation {
            HostOperation::FileGet => {
                let request = routes::FILE_GET
                    .parse(payload)
                    .map_err(|_| invalid_input())?;
                let principal = principal(caller, attachment)?;
                let row = self
                    .record(&principal, &request.app, request.file_id, attachment)
                    .await?;
                require_exposure(row.exposure)?;
                routes::FILE_GET
                    .answer(FileExposeResult {
                        file_id: row.id.to_string(),
                        exposure: row.exposure,
                        url: row.url,
                    })
                    .map_err(|error| failed("response", error))
            }
            HostOperation::FileDelete => {
                self.delete(
                    caller,
                    attachment,
                    routes::FILE_DELETE
                        .parse(payload)
                        .map_err(|_| invalid_input())?,
                )
                .await
            }
            HostOperation::FileExpose => {
                self.expose(
                    caller,
                    attachment,
                    routes::FILE_EXPOSE
                        .parse(payload)
                        .map_err(|_| invalid_input())?,
                )
                .await
            }
            _ => Err(refused(FileRefusal::InvalidInput, "operation")),
        }
    }
    pub async fn http(
        &self,
        routing: &IngressRouting,
        request: hyper::Request<WasiBody>,
        retry_ms: impl FnOnce() -> Option<u64>,
    ) -> std::ops::ControlFlow<hyper::Response<WasiBody>, hyper::Request<WasiBody>> {
        let Some(route) = native_route(request.uri().path()) else {
            return std::ops::ControlFlow::Continue(request);
        };
        let result = self.http_request(routing, request, route, retry_ms).await;
        std::ops::ControlFlow::Break(match result {
            Ok(response) => response,
            Err(error) => file_error_response(&error),
        })
    }

    async fn http_request(
        &self,
        routing: &IngressRouting,
        request: hyper::Request<WasiBody>,
        route: NativeRoute,
        retry_ms: impl FnOnce() -> Option<u64>,
    ) -> Result<hyper::Response<WasiBody>, FileError> {
        let operation = match route {
            NativeRoute::Upload { .. } => HostOperation::FilePut,
            NativeRoute::Get { .. } => HostOperation::FileGet,
            NativeRoute::Invalid => return Err(refused(FileRefusal::InvalidInput, "path")),
        };
        let (id, attachment) = file_attachment(operation);
        if request.method().as_str() != attachment.method() {
            return Ok(error_response(405, "method_not_allowed"));
        }
        let headers: Result<Vec<_>, _> = request
            .headers()
            .iter()
            .map(|(name, value)| {
                value.to_str().map(|value| Header {
                    name: name.to_string(),
                    value: value.to_owned(),
                })
            })
            .collect();
        let headers = headers.map_err(|_| refused(FileRefusal::InvalidInput, "headers"))?;
        let caller = match routing
            .authenticate_policy(
                self.context.connections.project_env_key(),
                id,
                RoutePolicy {
                    policy: &attachment.auth_policy,
                },
                &headers,
                &[],
            )
            .await
        {
            Ok(Some(caller)) => caller,
            result => {
                let error = result.err().unwrap_or_else(ingress::unauthorized);
                return Ok(error_response(error.status, &error.code));
            }
        };
        let principal = principal(&caller, attachment)?;
        let response = match route {
            NativeRoute::Invalid => Err(refused(FileRefusal::InvalidInput, "path")),
            NativeRoute::Get { app, id } => {
                self.get(&principal, attachment, caller.credential_type(), &app, id)
                    .await
            }
            NativeRoute::Upload { app } => {
                if let Some(ms) = retry_ms() {
                    return Ok(wamn_http::native_routes::retry_response(ms));
                }
                let query = request
                    .uri()
                    .query()
                    .ok_or_else(|| refused(FileRefusal::InvalidInput, "binding"))?;
                let mut fields = BTreeMap::new();
                for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
                    if fields
                        .insert(key.into_owned(), value.into_owned())
                        .is_some()
                    {
                        return Err(refused(FileRefusal::InvalidInput, "query"));
                    }
                }
                let query = routes::FILE_PUT
                    .parse(&json!(fields))
                    .map_err(|_| refused(FileRefusal::InvalidInput, "query"))?;
                let media_type = request
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(|| refused(FileRefusal::InvalidInput, "media_type"))?
                    .to_owned();
                let id = self
                    .put(
                        &principal,
                        attachment,
                        &app,
                        &query.binding,
                        UploadMetadata {
                            name: &query.name,
                            media_type: &media_type,
                        },
                        BodyReader {
                            body: request.into_body(),
                            chunk: Bytes::new(),
                        },
                    )
                    .await?;
                let result = routes::FILE_PUT
                    .answer(FilePutResult {
                        file_id: id.to_string(),
                    })
                    .map_err(|error| failed("response", error))?;
                Ok(json_response(201, &result))
            }
        }?;
        Ok(response)
    }
}

async fn change_exposure(
    store: &StoredFiles,
    blob_key: &str,
    current: Exposure,
    url: Option<String>,
    requested: Exposure,
    source: &mut ConnectionSource<'_>,
) -> Result<Option<String>, FileError> {
    if requested == Exposure::Public {
        if current == Exposure::Public {
            return url.map(Some).ok_or_else(|| {
                failed(
                    "exposure",
                    anyhow::anyhow!("a public file must retain its URL"),
                )
            });
        }
        Ok(Some(store.expose(blob_key, source).await?))
    } else {
        // Repeat deletion after a prior failed metadata update as well.
        store.unexpose(blob_key, source).await?;
        Ok(None)
    }
}

fn file_attachment(operation: HostOperation) -> (&'static CanonicalName, &'static HostAttachment) {
    HostRouteSet::App
        .attachments()
        .find(|(_, attachment)| attachment.route.operation == operation)
        .expect("the file operation must have an app route")
}

fn file_operation(attachment: &HostAttachment) -> CanonicalName {
    attachment
        .operation
        .as_str()
        .parse()
        .expect("a registered operation must be a canonical name")
}

fn principal(
    caller: &AuthenticatedCaller,
    attachment: &HostAttachment,
) -> Result<PrincipalId, FileError> {
    if !caller.permits(&attachment.reference) {
        return Err(refused(FileRefusal::PermissionDenied, "operation"));
    }
    Ok(*caller.principal_id())
}

fn declares_store(app: &AppConfig, alias: &wamn_package::canonical_name::CanonicalName) -> bool {
    store_bindings(app, alias).any(|(binding, _)| binding.selector.name() == Some(alias))
}

fn store_bindings<'a>(
    app: &'a AppConfig,
    alias: &'a CanonicalName,
) -> impl Iterator<Item = (&'a AppConnection, Option<&'a PackageName>)> {
    let package = app
        .connections
        .iter()
        .find(|binding| &binding.name == alias);
    let components = app.components.iter().filter_map(|component| {
        wamn_app::app_config::binding(app, &component.name, alias.as_str())
            .map(|binding| (binding, Some(&component.package)))
    });
    package
        .into_iter()
        .map(|binding| (binding, None))
        .chain(components)
        .filter(|(binding, _)| {
            binding.interface == ComponentConnectionType::Blobstore.import_package()
        })
}

fn require_binding(connection: &FileConnection, write: bool) -> Result<(), FileError> {
    if connection.generation <= 0 || write && connection.read_only {
        return Err(refused(FileRefusal::BindingRefused, "binding"));
    }
    Ok(())
}
fn invalid_input() -> FileError {
    refused(FileRefusal::InvalidInput, "input")
}

fn require_exposure(exposure: Exposure) -> Result<(), FileError> {
    if exposure == Exposure::Private {
        Err(refused(FileRefusal::Private, "file_id"))
    } else {
        Ok(())
    }
}
#[derive(Debug, PartialEq, Eq)]
enum NativeRoute {
    Invalid,
    Upload {
        app: wamn_registry::AppName,
    },
    Get {
        app: wamn_registry::AppName,
        id: Uuid,
    },
}
fn native_route(path: &str) -> Option<NativeRoute> {
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        ["", "api", app, "files"] => Some(match app.parse() {
            Ok(app) => NativeRoute::Upload { app },
            Err(_) => NativeRoute::Invalid,
        }),
        ["", "api", app, "files", id] => Some(NativeRoute::Get {
            app: match app.parse() {
                Ok(app) => app,
                Err(_) => return Some(NativeRoute::Invalid),
            },
            id: match id.parse() {
                Ok(id) => id,
                Err(_) => return Some(NativeRoute::Invalid),
            },
        }),
        ["", "api", _, "files", ..] => Some(NativeRoute::Invalid),
        _ => None,
    }
}
fn file_error_response(error: &FileError) -> hyper::Response<WasiBody> {
    if let Some(refusal) = error.refusal {
        json_response(
            refusal.status(),
            &json!({"error":{"code":refusal.code(),"detail":{"field":error.field}}}),
        )
    } else {
        tracing::warn!(%error,"native file route failed");
        error_response(503, FILE_UNAVAILABLE)
    }
}

/// Adapt native request frames without collecting the body.
struct BodyReader {
    body: WasiBody,
    chunk: Bytes,
}
impl AsyncRead for BodyReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if output.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            if !self.chunk.is_empty() {
                let count = self.chunk.len().min(output.remaining());
                output.put_slice(&self.chunk.split_to(count));
                return Poll::Ready(Ok(()));
            }
            match std::task::ready!(Pin::new(&mut self.body).poll_frame(cx)) {
                None => return Poll::Ready(Ok(())),
                Some(Ok(frame)) => {
                    if let Ok(bytes) = frame.into_data() {
                        self.chunk = bytes;
                    }
                }
                Some(Err(error)) => return Poll::Ready(Err(std::io::Error::other(error))),
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashSet;

    pub(crate) async fn open_file_binding(
        files: &FileRoutes,
        app: &wamn_registry::AppName,
        binding: &CanonicalName,
    ) -> Result<(), FileError> {
        let deadline = tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION;
        files
            .store(
                app,
                Some(binding),
                None,
                true,
                deadline,
                &mut ConnectionSource::Pool,
            )
            .await?;
        Ok(())
    }

    fn caller(
        permission: Option<&str>,
        admin: bool,
        credential: CredentialType,
    ) -> AuthenticatedCaller {
        AuthenticatedCaller::new(
            file_attachment(HostOperation::FileGet).0.clone(),
            "22222222-2222-4222-8222-222222222222".parse().unwrap(),
            credential,
            admin,
            permission
                .map(str::to_owned)
                .into_iter()
                .collect::<HashSet<_>>(),
            None,
        )
    }

    #[test]
    fn native_file_routes_recognize_only_blobstore_package_connections() -> anyhow::Result<()> {
        let alias: CanonicalName = "files".parse()?;
        let mut app = AppConfig {
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
            app: "orders".parse()?,
            grant_cache_seconds: 0,
            connections: vec![AppConnection {
                name: alias.clone(),
                selector: alias.clone().into(),
                connection_id: Uuid::new_v4().to_string(),
                mode: ConnectionMode::Write,
                interface: ComponentConnectionType::Blobstore.import_package().into(),
                integration_type: "gcs".parse()?,
                runtime_type: wamn_connection_type::RuntimeType::Host,
                target_type: "cloud".into(),
            }],
            components: Vec::new(),
        };
        assert!(declares_store(&app, &alias));

        app.connections[0].interface = "wamn:connection/http@0.1.0".into();
        assert!(!declares_store(&app, &alias));
        Ok(())
    }

    #[test]
    fn every_file_operation_requires_a_grant() {
        for (_, attachment) in HostRouteSet::App.attachments() {
            if !attachment.route.operation.name().starts_with("file.") {
                continue;
            }
            assert_eq!(
                principal(&caller(None, false, CredentialType::Session), attachment)
                    .unwrap_err()
                    .refusal,
                Some(FileRefusal::PermissionDenied)
            );
            assert!(
                principal(
                    &caller(Some(&attachment.reference), false, CredentialType::Session),
                    attachment
                )
                .is_ok()
            );
        }
    }
    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn private_file_get_refuses_an_administrator_session() -> anyhow::Result<()> {
        use wamn_authentication::authorization::Authorization;
        use wamn_connection::invocation::ReleaseContext;
        use wamn_identity_protocol::{AuthorityClass, workload_role::WorkloadRoleFamily};
        use wamn_postgres::{ClassCredentials, ProjectConfig, StaticCredentialProvider};

        let database = wamn_test_infrastructure::database::project().await?;
        let mut admin = database.admin().await?;
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
        let caller = caller(None, true, CredentialType::Session);
        sqlx::query(
            "INSERT INTO platform.\"user\" (id, issuer, sub, type, email)
             VALUES ($1, 'https://fixture.example', 'admin', 'user', 'admin@example.test')",
        )
        .bind(Uuid::from(*caller.principal_id()))
        .execute(&mut *tx)
        .await?;
        let connection_id: Uuid = sqlx::query_scalar(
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
        let app = Arc::new(AppConfig {
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
            app: "orders".parse()?,
            grant_cache_seconds: 0,
            connections: Vec::new(),
            components: Vec::new(),
        });
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO platform.file
                 (id, app, connection_id, name, media_type, size, sha256, blob_key, exposure)
             VALUES ($1, $2, $3, 'fixture.txt', 'text/plain', 0, $4, $5, 'private')",
        )
        .bind(id)
        .bind(app.app.as_str())
        .bind(connection_id)
        .bind(wamn_digest::bytes_sha256(b"").to_string())
        .bind(format!("_wamn_files/live/{id}"))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let login = database.login_url(WorkloadRoleFamily::Platform.login_name())?;
        let mut provider = StaticCredentialProvider::default();
        provider.insert(
            app.project.clone(),
            ProjectConfig {
                credentials: ClassCredentials::default()
                    .with_class(AuthorityClass::Platform, login),
                guest_pool_max_size: 1,
                platform_pool_max_size: 1,
                wait_timeout_ms: 2000,
                statement_timeout_ms: 5000,
            },
        );
        let database = Arc::new(WamnPostgres::with_provider(Arc::new(provider)));
        let authorization = Arc::new(Authorization::new(Arc::clone(&database)));
        let facts = authorization.facts(Arc::clone(&app))?;
        let context = Arc::new(ReleaseContext::new(app, facts)?);
        let files = FileRoutes::new(context, database, Arc::new(ObjectStorage::default()));
        let (_, attachment) = file_attachment(HostOperation::FileGet);
        let error = files
            .get(
                &principal(&caller, attachment)?,
                attachment,
                caller.credential_type(),
                &files.app_config().app,
                id,
            )
            .await
            .expect_err("the native GET must refuse a private file");
        assert_eq!(error.refusal.map(FileRefusal::code), Some("file_private"));
        Ok(())
    }
}
