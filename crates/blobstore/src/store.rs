//! The bound object contract exposed to the host plugin.

use std::sync::Arc;

use crate::observation::{Refusal, authorized, record};
use wamn_connection::connection_facts::{ConnectionFacts, ConnectionSource};
pub use wamn_storage::store::ObjectErrorType;
use wamn_storage::store::{ObjectError, ObjectPath, Objects};

use crate::confinement::{self, KeyRefusal};
use crate::files::{is_file_key, permit_raw_key};
use crate::intake::{IntakeError, MAX_OBJECT_BYTES};

/// Maximum combined UTF-8 bytes of relative object names buffered for one listing.
const MAX_LIST_NAME_BYTES: usize = 1024 * 1024;

/// Why a store operation failed.
///
/// The host enforces confinement and intake limits.
/// [`StoreError::Backend`] and [`StoreError::ResponseLost`] report storage failures.
#[derive(Debug)]
pub enum StoreError {
    /// The invocation deadline elapsed.
    Deadline,
    /// The guest-supplied key broke a containment rule.
    Confinement(KeyRefusal),
    /// The body exceeded the ceiling, or the drain did not establish that it was complete.
    Intake(IntakeError),
    /// The store returned more object name bytes than the host can buffer.
    ListingTooLarge,
    /// The object does not exist.
    NoSuchObject,
    /// The backend refused or failed.
    Backend(BackendError),
    /// The store found the object, but its response body did not arrive.
    /// Retry the read.
    ResponseLost(Box<dyn std::error::Error + Send + Sync>),
    /// The verb is refused by WAMN and will not be implemented in this shape.
    Refused {
        /// The verb refused.
        verb: &'static str,
        /// Why, in one sentence.
        reason: &'static str,
    },
}

impl core::fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Deadline => formatter.write_str("invocation deadline elapsed"),
            Self::Confinement(refusal) => {
                write!(formatter, "object key refused: {}", refusal.code())
            }
            Self::Intake(error) => write!(formatter, "{error}"),
            Self::ListingTooLarge => {
                formatter.write_str("object names exceed the listing byte limit")
            }
            Self::NoSuchObject => formatter.write_str("no such object"),
            Self::Backend(error) => error.fmt(formatter),
            Self::ResponseLost(_) => formatter.write_str("object body did not arrive"),
            Self::Refused { verb, reason } => {
                write!(formatter, "{verb} is refused by this platform: {reason}")
            }
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backend(error) => Some(error),
            Self::ResponseLost(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

/// What the store knows about one object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectHead {
    /// Object size in bytes.
    pub size: u64,
    /// Last-modified time, nanoseconds since the Unix epoch.
    pub last_modified_unix_nanos: u64,
}

/// An object storage failure with its original cause.
#[derive(Debug)]
pub struct BackendError {
    pub type_: ObjectErrorType,
    source: Box<dyn std::error::Error + Send + Sync>,
}

impl BackendError {
    pub fn new(
        type_: ObjectErrorType,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self {
            type_,
            source: source.into(),
        }
    }
}

impl core::fmt::Display for BackendError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("object store failed")
    }
}

impl std::error::Error for BackendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

fn backend(error: ObjectError) -> StoreError {
    let type_ = error.type_();
    StoreError::Backend(BackendError::new(type_, error.into_source()))
}

/// One component's confined view of an object store.
///
/// The binding fixes the bucket. Every key resolves under the bound prefix.
#[derive(Clone)]
pub struct BoundContainer {
    pub(super) objects: ContainerObjects,
    pub(super) authority: ConnectionAuthority,
}

#[derive(Clone)]
pub(super) struct ContainerObjects {
    pub(super) store: Objects,
    container: Arc<str>,
    prefix: Arc<str>,
    read_only: bool,
}

#[derive(Clone)]
pub(super) struct ConnectionAuthority {
    pub(super) facts: Arc<ConnectionFacts>,
    pub(super) id: uuid::Uuid,
    pub(super) generation: i64,
}

impl core::fmt::Debug for BoundContainer {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.objects.fmt(formatter)
    }
}

impl core::fmt::Debug for ContainerObjects {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // The store handle can carry credentials.
        formatter
            .debug_struct("BoundContainer")
            .field("container", &self.container)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl ConnectionAuthority {
    pub(super) async fn permit(
        &self,
        verb: &'static str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), StoreError> {
        let answer = self
            .facts
            .answer_from(&self.id, source)
            .await
            .ok()
            .flatten();
        if !authorized(answer.as_ref(), Some(self.generation)) {
            return Err(StoreError::Refused {
                verb,
                reason: "the connection is disabled, unavailable, or its generation changed",
            });
        }
        Ok(())
    }
}

impl ContainerObjects {
    pub(super) fn new(
        store: Objects,
        container: impl Into<Arc<str>>,
        prefix: impl Into<Arc<str>>,
        read_only: bool,
    ) -> Self {
        Self {
            store,
            container: container.into(),
            prefix: prefix.into(),
            read_only,
        }
    }

    pub(super) fn container(&self) -> &str {
        &self.container
    }

    pub(super) fn prefix(&self) -> &str {
        &self.prefix
    }

    pub(super) fn permit_write(&self, verb: &'static str) -> Result<(), StoreError> {
        if self.read_only {
            record(|call| call.refusal = Some(Refusal::ReadOnly));
            return Err(StoreError::Refused {
                verb,
                reason: "the connection binding is read-only",
            });
        }
        Ok(())
    }

    pub(super) fn path(&self, author_key: &str) -> Result<ObjectPath, StoreError> {
        let resolved =
            confinement::resolve_key(&self.prefix, author_key).map_err(StoreError::Confinement)?;
        ObjectPath::new(&resolved).map_err(|_| StoreError::Confinement(KeyRefusal::InvalidSegment))
    }

    fn raw_mutation_path(&self, author_key: &str) -> Result<ObjectPath, StoreError> {
        // A reserved segment in either part takes priority over key validation.
        permit_raw_key(&self.prefix, "raw mutation")?;
        permit_raw_key(author_key, "raw mutation")?;
        self.path(author_key)
    }

    pub(super) async fn put(&self, author_key: &str, body: Vec<u8>) -> Result<(), StoreError> {
        self.permit_write("put")?;
        let path = self.raw_mutation_path(author_key)?;
        record(|call| call.dispatched = true);
        self.store.put(&path, body).await.map_err(backend)
    }

    pub(super) async fn get_range(
        &self,
        author_key: &str,
        start: u64,
        end: u64,
        permit_read: impl Future<Output = Result<(), StoreError>>,
    ) -> Result<Vec<u8>, StoreError> {
        let path = self.path(author_key)?;
        permit_raw_key(path.as_ref(), "get")?;
        record(|call| call.dispatched = true);
        let meta = self.store.head(&path).await.map_err(|error| match error {
            error if error.is_not_found() => StoreError::NoSuchObject,
            error => backend(error),
        })?;
        let to = end.saturating_add(1).min(meta.size);
        if start >= to {
            return Ok(Vec::new());
        }
        let observed = usize::try_from(to - start).unwrap_or(usize::MAX);
        if observed > MAX_OBJECT_BYTES {
            return Err(StoreError::Intake(IntakeError::TooLarge {
                limit: MAX_OBJECT_BYTES,
                observed,
            }));
        }
        permit_read.await?;
        self.store
            .get_range(&path, start..to)
            .await
            .map(Vec::from)
            .map_err(|error| {
                record(|call| call.lost = Some(error.type_()));
                StoreError::ResponseLost(error.into_source())
            })
    }

    pub(super) async fn has(&self, author_key: &str) -> Result<bool, StoreError> {
        let path = self.path(author_key)?;
        permit_raw_key(path.as_ref(), "has")?;
        record(|call| call.dispatched = true);
        match self.store.head(&path).await {
            Ok(_) => Ok(true),
            Err(error) if error.is_not_found() => {
                record(|call| call.absent = true);
                Ok(false)
            }
            Err(error) => Err(backend(error)),
        }
    }

    pub(super) async fn delete(&self, author_key: &str) -> Result<(), StoreError> {
        self.permit_write("delete")?;
        let path = self.raw_mutation_path(author_key)?;
        record(|call| call.dispatched = true);
        match self.store.delete(&path).await {
            Ok(()) => Ok(()),
            Err(error) if error.is_not_found() => {
                record(|call| call.absent = true);
                Ok(())
            }
            Err(error) => Err(backend(error)),
        }
    }

    pub(super) async fn head(&self, author_key: &str) -> Result<ObjectHead, StoreError> {
        let path = self.path(author_key)?;
        permit_raw_key(path.as_ref(), "head")?;
        record(|call| call.dispatched = true);
        match self.store.head(&path).await {
            Ok(meta) => Ok(ObjectHead {
                size: meta.size,
                last_modified_unix_nanos: meta
                    .last_modified
                    .timestamp_nanos_opt()
                    .unwrap_or_default()
                    .unsigned_abs(),
            }),
            Err(error) if error.is_not_found() => Err(StoreError::NoSuchObject),
            Err(error) => Err(backend(error)),
        }
    }

    pub(super) async fn clear<F>(
        &self,
        permit: impl Fn(&'static str) -> F,
    ) -> Result<(), StoreError>
    where
        F: Future<Output = Result<(), StoreError>>,
    {
        self.permit_write("clear")?;
        permit("list").await?;
        let keys = self.collect_keys(usize::MAX).await?;
        record(|call| call.requested = Some(keys.len()));
        for key in keys {
            permit("delete").await?;
            self.delete(&key).await?;
            record(|call| call.completed += 1);
        }
        Ok(())
    }

    pub(super) async fn list(&self) -> Result<Vec<String>, StoreError> {
        self.collect_keys(MAX_LIST_NAME_BYTES).await
    }

    async fn collect_keys(&self, limit: usize) -> Result<Vec<String>, StoreError> {
        use futures_util::TryStreamExt as _;

        let trimmed = self.prefix.trim_end_matches('/');
        let scope = (!trimmed.is_empty())
            .then(|| ObjectPath::new(trimmed))
            .transpose()
            .map_err(|_| StoreError::Confinement(KeyRefusal::InvalidSegment))?;
        let strip = scope
            .as_ref()
            .map_or_default(|path| format!("{}/", path.as_ref()));
        record(|call| call.dispatched = true);
        let mut entries = self.store.list(scope.as_ref(), None);
        let mut keys = Vec::new();
        let mut observed = 0usize;
        while let Some(meta) = entries.try_next().await.map_err(backend)? {
            let full = meta.location.as_ref();
            if is_file_key(full) {
                continue;
            }
            let key = full.strip_prefix(&strip).unwrap_or(full);
            observed = observed.saturating_add(key.len());
            if observed > limit {
                return Err(StoreError::ListingTooLarge);
            }
            keys.push(key.to_owned());
        }
        keys.sort_unstable();
        Ok(keys)
    }
}

impl BoundContainer {
    async fn permit_connection(&self, verb: &'static str) -> Result<(), StoreError> {
        self.authority
            .permit(verb, &mut ConnectionSource::Pool)
            .await
    }

    /// The bound container's name. The only container this component can see.
    pub fn container(&self) -> &str {
        self.objects.container()
    }

    /// Write `body` at the caller's key, overwriting any existing object.
    ///
    /// The caller supplies the key. A retry at the same key overwrites the object.
    ///
    /// # Errors
    ///
    /// Confinement or backend failure. The drain tests that the body is
    /// complete before it reaches here.
    pub async fn put(&self, author_key: &str, body: Vec<u8>) -> Result<(), StoreError> {
        self.permit_connection("put").await?;
        self.objects.put(author_key, body).await
    }

    /// Read an inclusive byte range up to the object size.
    ///
    /// # Errors
    ///
    /// Returns an intake error if the resulting range exceeds [`MAX_OBJECT_BYTES`].
    pub async fn get_range(
        &self,
        author_key: &str,
        start: u64,
        end: u64,
    ) -> Result<Vec<u8>, StoreError> {
        self.permit_connection("get").await?;
        self.objects
            .get_range(author_key, start, end, self.permit_connection("get"))
            .await
    }

    /// Whether an object exists at the caller's key.
    ///
    /// # Errors
    ///
    /// Returns an error if the key is refused or the store fails.
    /// Returns `Ok(false)` if the object is absent.
    pub async fn has(&self, author_key: &str) -> Result<bool, StoreError> {
        self.permit_connection("has").await?;
        self.objects.has(author_key).await
    }

    /// Delete the object at the caller's key.
    ///
    /// Deleting an absent object succeeds, as the contract requires.
    ///
    /// # Errors
    ///
    /// Confinement or backend failure.
    pub async fn delete(&self, author_key: &str) -> Result<(), StoreError> {
        self.permit_connection("delete").await?;
        self.objects.delete(author_key).await
    }

    /// Metadata for the object at the caller's key.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NoSuchObject`] if the object is absent.
    /// Returns an error if the key is refused or the store fails.
    pub async fn head(&self, author_key: &str) -> Result<ObjectHead, StoreError> {
        self.permit_connection("head").await?;
        self.objects.head(author_key).await
    }

    /// Remove every author object under the bound prefix.
    ///
    /// Native file objects stay in the store.
    ///
    /// # Errors
    ///
    /// Backend failure.
    pub async fn clear(&self) -> Result<(), StoreError> {
        self.permit_connection("clear").await?;
        self.objects
            .clear(|verb| self.permit_connection(verb))
            .await
    }

    /// List author object keys relative to the bound prefix.
    ///
    /// Native file objects are omitted.
    ///
    /// # Errors
    ///
    /// The backend failed or the relative names exceeded the listing byte limit.
    pub async fn list(&self) -> Result<Vec<String>, StoreError> {
        self.permit_connection("list").await?;
        self.objects.list().await
    }
}

#[cfg(test)]
mod tests {
    use std::future::ready;

    use object_store::{ObjectStore, ObjectStoreExt as _, memory::InMemory, path::Path};

    use super::*;

    fn unavailable(store: Arc<dyn ObjectStore>, container: &str, prefix: &str) -> BoundContainer {
        let postgres = Arc::new(
            wamn_postgres::WamnPostgres::from_host_config(
                std::collections::BTreeMap::new(),
                std::path::PathBuf::new(),
                wamn_app::MAX_HOST_CALL_MS,
                wamn_postgres::default_guest_pool_size(),
            )
            .unwrap(),
        );
        let facts = wamn_connection::connection_facts::ConnectionFacts::new(
            Arc::new(
                wamn_connection::connection_credentials::ConnectionCredentials::for_org(
                    &"acme".parse().unwrap(),
                    None,
                ),
            ),
            &postgres,
            &"acme--dev--project-a".parse().unwrap(),
            &"project-a".parse().unwrap(),
            &"dev".parse().unwrap(),
        );
        BoundContainer {
            objects: ContainerObjects::new(Objects::new(store), container, prefix, false),
            authority: ConnectionAuthority {
                facts: Arc::new(facts),
                id: uuid::Uuid::new_v4(),
                generation: 1,
            },
        }
    }

    fn bound(prefix: &str) -> (ContainerObjects, Arc<InMemory>) {
        let store = Arc::new(InMemory::new());
        let objects = ContainerObjects::new(
            Objects::new(Arc::clone(&store) as Arc<dyn ObjectStore>),
            "wamn-labels",
            prefix,
            false,
        );
        (objects, store)
    }

    #[test]
    fn recognized_backend_failures_keep_their_categories() {
        let missing = object_store::Error::NotFound {
            path: "item".into(),
            source: "missing".into(),
        };
        let denied = object_store::Error::PermissionDenied {
            path: "item".into(),
            source: "denied".into(),
        };
        for (error, expected) in [
            (missing, ObjectErrorType::NotFound),
            (denied, ObjectErrorType::AccessDenied),
        ] {
            let StoreError::Backend(error) = backend(error.into()) else {
                panic!("expected a backend error");
            };
            assert_eq!(error.type_, expected);
        }
    }

    #[tokio::test]
    async fn unavailable_connection_refuses_every_store_call() {
        let container = unavailable(Arc::new(InMemory::new()), "wamn-labels", "p");
        assert!(matches!(
            container.put("item", vec![]).await,
            Err(StoreError::Refused { .. })
        ));
        assert!(matches!(
            container.get_range("item", 0, u64::MAX).await,
            Err(StoreError::Refused { .. })
        ));
        assert!(matches!(
            container.has("item").await,
            Err(StoreError::Refused { .. })
        ));
        assert!(matches!(
            container.head("item").await,
            Err(StoreError::Refused { .. })
        ));
        assert!(matches!(
            container.delete("item").await,
            Err(StoreError::Refused { .. })
        ));
        assert!(matches!(
            container.clear().await,
            Err(StoreError::Refused { .. })
        ));
        assert!(matches!(
            container.list().await,
            Err(StoreError::Refused { .. })
        ));
    }

    #[tokio::test]
    async fn put_get_delete_list_round_trip() {
        let (container, _store) = bound("org-a/labels");

        assert!(!container.has("a.zpl").await.expect("has succeeds"));
        container
            .put("a.zpl", b"^XA^XZ".to_vec())
            .await
            .expect("put");
        assert!(container.has("a.zpl").await.expect("has succeeds"));
        assert_eq!(
            container
                .get_range("a.zpl", 0, u64::MAX, ready(Ok(())))
                .await
                .expect("get"),
            b"^XA^XZ"
        );
        assert_eq!(
            container
                .get_range("a.zpl", 1, 2, ready(Ok(())))
                .await
                .unwrap(),
            b"XA"
        );
        assert!(
            container
                .get_range("a.zpl", 10, 20, ready(Ok(())))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            container.list().await.expect("list"),
            vec!["a.zpl".to_string()]
        );

        container.delete("a.zpl").await.expect("delete");
        assert!(!container.has("a.zpl").await.expect("has succeeds"));
        assert!(container.list().await.expect("list").is_empty());
    }

    /// A repeated write at the same key overwrites the object.
    #[tokio::test]
    async fn a_redelivery_overwrites_rather_than_duplicating() {
        let (container, _store) = bound("p");

        container
            .put("widget/W-42.zpl", b"first".to_vec())
            .await
            .expect("put");
        container
            .put("widget/W-42.zpl", b"second".to_vec())
            .await
            .expect("redelivery");

        assert_eq!(
            container.list().await.expect("list"),
            vec!["widget/W-42.zpl".to_string()],
            "a redelivery under the same key must not create a second object"
        );
        assert_eq!(
            container
                .get_range("widget/W-42.zpl", 0, u64::MAX, ready(Ok(())))
                .await
                .expect("get"),
            b"second"
        );
    }

    #[tokio::test]
    async fn listing_returns_author_relative_keys_and_never_the_prefix() {
        let (container, _store) = bound("org-a/labels");
        container.put("a.zpl", b"x".to_vec()).await.expect("put");
        container
            .put("deep/b.zpl", b"x".to_vec())
            .await
            .expect("put");

        let keys = container.list().await.expect("list");
        assert_eq!(keys, vec!["a.zpl".to_string(), "deep/b.zpl".to_string()]);
        for key in &keys {
            assert!(
                !key.contains("org-a/labels"),
                "listing leaked the bound prefix in {key:?}"
            );
        }
    }

    #[tokio::test]
    async fn listed_keys_address_the_original_objects() {
        let (container, _) = bound("/p");
        let limit = "é".repeat((confinement::MAX_KEY_BYTES - "p/".len()) / "é".len());
        let keys = ["%", "%25", &limit];
        for key in keys {
            container
                .put(key, key.as_bytes().to_vec())
                .await
                .expect("put");
        }

        let listed = container.list().await.expect("list");
        assert_eq!(listed, keys);
        for key in listed {
            assert_eq!(
                container.head(&key).await.expect("head").size,
                key.len() as u64
            );
            assert_eq!(
                container
                    .get_range(&key, 0, u64::MAX, ready(Ok(())))
                    .await
                    .expect("get"),
                key.as_bytes()
            );
        }
        container.clear(|_| ready(Ok(()))).await.expect("clear");
        assert!(container.list().await.expect("list").is_empty());
    }

    #[test]
    fn keys_with_empty_or_dot_segments_are_refused() {
        let (container, _) = bound("p");
        for key in ["a/", "a//b", "a/./b"] {
            assert!(matches!(
                container.path(key),
                Err(StoreError::Confinement(KeyRefusal::InvalidSegment))
            ));
        }
    }

    #[tokio::test]
    async fn listing_limits_the_combined_bytes_of_relative_names() {
        const NAME_BYTES: usize = 512;
        let (container, _) = bound("org-a/labels");
        for index in 0..MAX_LIST_NAME_BYTES / NAME_BYTES {
            let key = format!("{index:0NAME_BYTES$}");
            container.put(&key, Vec::new()).await.expect("put");
        }
        container.list().await.expect("exactly at the limit");

        container.put("a", Vec::new()).await.expect("put");
        assert!(matches!(
            container.list().await,
            Err(StoreError::ListingTooLarge)
        ));

        container
            .clear(|_| ready(Ok(())))
            .await
            .expect("clear above the listing limit");
        assert!(container.list().await.expect("list").is_empty());
    }

    #[tokio::test]
    async fn a_traversal_key_is_refused_before_the_store_is_touched() {
        let (container, store) = bound("org-a");
        // An object belonging to another project, planted directly.
        store
            .put(&Path::from("org-b/secret"), b"theirs".to_vec().into())
            .await
            .expect("plant");

        let error = container
            .get_range("../org-b/secret", 0, u64::MAX, ready(Ok(())))
            .await
            .expect_err("must refuse");
        assert!(matches!(
            error,
            StoreError::Confinement(KeyRefusal::ParentTraversal)
        ));
        assert!(
            container.list().await.expect("list").is_empty(),
            "the neighbour's object must not be visible to this binding"
        );
    }

    /// Deleting an absent object succeeds, as the contract requires.
    #[tokio::test]
    async fn deleting_an_absent_object_succeeds() {
        let (container, _store) = bound("p");
        container
            .delete("never-existed")
            .await
            .expect("delete is idempotent");
    }

    #[tokio::test]
    async fn getting_an_absent_object_is_no_such_object() {
        let (container, _store) = bound("p");
        let error = container
            .get_range("absent", 0, u64::MAX, ready(Ok(())))
            .await
            .expect_err("must fail");
        assert!(matches!(error, StoreError::NoSuchObject));
    }

    /// Two bindings on one store cannot see each other's objects.
    #[tokio::test]
    async fn two_prefixes_on_one_store_are_isolated() {
        let store = Arc::new(InMemory::new()) as Arc<dyn ObjectStore>;
        let a = ContainerObjects::new(
            Objects::new(Arc::clone(&store)),
            "wamn-labels",
            "org-a",
            false,
        );
        let b = ContainerObjects::new(
            Objects::new(Arc::clone(&store)),
            "wamn-labels",
            "org-b",
            false,
        );

        a.put("shared-name.zpl", b"a's".to_vec())
            .await
            .expect("put");
        b.put("shared-name.zpl", b"b's".to_vec())
            .await
            .expect("put");

        assert_eq!(
            a.get_range("shared-name.zpl", 0, u64::MAX, ready(Ok(())))
                .await
                .expect("get"),
            b"a's"
        );
        assert_eq!(
            b.get_range("shared-name.zpl", 0, u64::MAX, ready(Ok(())))
                .await
                .expect("get"),
            b"b's"
        );
        assert_eq!(
            a.list().await.expect("list"),
            vec!["shared-name.zpl".to_string()]
        );
    }

    #[tokio::test]
    async fn head_reports_size_and_a_real_timestamp() {
        let (container, _store) = bound("p");
        container.put("a.bin", vec![7; 42]).await.expect("put");

        let head = container.head("a.bin").await.expect("head");
        assert_eq!(head.size, 42);
        assert!(
            head.last_modified_unix_nanos > 0,
            "the timestamp must come from the store, not a fabricated zero"
        );
        assert!(matches!(
            container.head("absent").await,
            Err(StoreError::NoSuchObject)
        ));
    }

    /// Clearing removes only author objects under the bound prefix.
    #[tokio::test]
    async fn clear_leaves_author_objects_in_another_prefix() {
        let store = Arc::new(InMemory::new()) as Arc<dyn ObjectStore>;
        let mine = ContainerObjects::new(
            Objects::new(Arc::clone(&store)),
            "wamn-labels",
            "org-a",
            false,
        );
        let theirs = ContainerObjects::new(
            Objects::new(Arc::clone(&store)),
            "wamn-labels",
            "org-b",
            false,
        );

        mine.put("x.zpl", b"mine".to_vec()).await.expect("put");
        mine.put("deep/y.zpl", b"mine".to_vec()).await.expect("put");
        theirs.put("x.zpl", b"theirs".to_vec()).await.expect("put");

        mine.clear(|_| ready(Ok(()))).await.expect("clear");

        assert!(mine.list().await.expect("list").is_empty());
        assert_eq!(
            theirs.list().await.expect("list"),
            vec!["x.zpl".to_string()],
            "clearing one binding must not touch a neighbour sharing the container"
        );
        assert_eq!(
            theirs
                .get_range("x.zpl", 0, u64::MAX, ready(Ok(())))
                .await
                .expect("get"),
            b"theirs"
        );
    }

    #[tokio::test]
    async fn read_binding_reads_but_refuses_every_mutation() {
        let (container, store) = bound("p");
        container.put("item", b"original".to_vec()).await.unwrap();
        let reader = ContainerObjects::new(
            Objects::new(store),
            container.container(),
            container.prefix(),
            true,
        );
        assert!(reader.put("item", b"changed".to_vec()).await.is_err());
        assert!(reader.delete("item").await.is_err());
        assert!(reader.clear(|_| ready(Ok(()))).await.is_err());
        assert_eq!(
            reader
                .get_range("item", 0, u64::MAX, ready(Ok(())))
                .await
                .unwrap(),
            b"original"
        );
        assert!(reader.has("item").await.unwrap());
        assert_eq!(reader.head("item").await.unwrap().size, 8);
        assert_eq!(reader.list().await.unwrap(), vec!["item"]);
    }

    /// Debug must hide the store handle because it can carry credentials.
    #[test]
    fn debug_does_not_render_the_store_handle() {
        let private = "private-backend-marker";
        let store = object_store::prefix::PrefixStore::new(InMemory::new(), private);
        let container = unavailable(Arc::new(store), "labels", "p");
        assert!(!format!("{container:?}").contains(private));
    }
}
