//! The bound object contract exposed to the host plugin.

use std::sync::Arc;

use wamn_connection::connection_facts::{ConnectionFacts, ConnectionSource};
use wamn_connection::connection_memory::ConnectionStatus;
pub use wamn_storage::store::ObjectErrorType;
use wamn_storage::store::{ObjectError, ObjectPath, Objects};

use crate::confinement::{self, KeyRefusal};
use crate::files::{is_file_key, permit_raw_key};
use crate::intake::{IntakeError, MAX_OBJECT_BYTES};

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
    /// The object does not exist.
    NoSuchObject,
    /// The backend refused or failed.
    Backend(BackendError),
    /// The store answered and its body did not arrive.
    ///
    /// Distinct from [`StoreError::Backend`] because the store found the object
    /// and began the read. The remedy is to
    /// re-read, never to write again (`wamn-b2m6.3`).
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
/// The bucket is fixed by the binding — this type never names another — and
/// every key is resolved under `prefix`.
pub struct BoundContainer {
    pub(super) store: Objects,
    container: Arc<str>,
    prefix: Arc<str>,
    read_only: bool,
    authority: ConnectionAuthority,
}

impl Clone for BoundContainer {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            container: Arc::clone(&self.container),
            prefix: Arc::clone(&self.prefix),
            read_only: self.read_only,
            authority: self.authority.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) enum ConnectionAuthority {
    Live {
        facts: Arc<ConnectionFacts>,
        id: uuid::Uuid,
        generation: i64,
    },
}

impl core::fmt::Debug for BoundContainer {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // The store handle can carry credentials; it is never rendered.
        formatter
            .debug_struct("BoundContainer")
            .field("container", &self.container)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl BoundContainer {
    /// Bind a component to one container and prefix.
    pub(super) fn new(
        store: Objects,
        container: impl Into<Arc<str>>,
        prefix: impl Into<Arc<str>>,
        authority: ConnectionAuthority,
    ) -> Self {
        Self {
            store,
            container: container.into(),
            prefix: prefix.into(),
            read_only: false,
            authority,
        }
    }

    pub(super) fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub(super) async fn permit_connection(&self, verb: &'static str) -> Result<(), StoreError> {
        self.permit_connection_from(verb, &mut ConnectionSource::Pool)
            .await
    }

    pub(super) async fn permit_connection_from(
        &self,
        verb: &'static str,
        source: &mut ConnectionSource<'_>,
    ) -> Result<(), StoreError> {
        let ConnectionAuthority::Live {
            facts,
            id,
            generation,
        } = &self.authority;
        if !facts
            .answer_from(id, source)
            .await
            .ok()
            .flatten()
            .is_some_and(|answer| {
                answer.fact.status == ConnectionStatus::Active
                    && answer.fact.active_generation == *generation
            })
        {
            return Err(StoreError::Refused {
                verb,
                reason: "the connection is disabled, unavailable, or its generation changed",
            });
        }
        Ok(())
    }

    pub(super) fn permit_write(&self, verb: &'static str) -> Result<(), StoreError> {
        if self.read_only {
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
        Ok(ObjectPath::new(&resolved))
    }

    fn raw_mutation_path(&self, author_key: &str) -> Result<ObjectPath, StoreError> {
        // A reserved segment in either part takes priority over key validation.
        permit_raw_key(&self.prefix, "raw mutation")?;
        permit_raw_key(author_key, "raw mutation")?;
        self.path(author_key)
    }
}

impl BoundContainer {
    /// The bound container's name. The only container this component can see.
    pub fn container(&self) -> &str {
        &self.container
    }

    pub(super) fn generation(&self) -> i64 {
        let ConnectionAuthority::Live { generation, .. } = &self.authority;
        *generation
    }

    pub(super) fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Write `body` at the caller's key, overwriting any existing object.
    ///
    /// The caller supplies the key and this never generates one, so a
    /// redelivery of the same logical write lands on the same object — an
    /// idempotent overwrite rather than a duplicate.
    ///
    /// # Errors
    ///
    /// Confinement or backend failure. The drain tests that the body is
    /// complete before it reaches here.
    pub async fn put(&self, author_key: &str, body: Vec<u8>) -> Result<(), StoreError> {
        self.permit_connection("put").await?;
        self.permit_write("put")?;
        let path = self.raw_mutation_path(author_key)?;
        self.store.put(&path, body).await.map_err(backend)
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
        let path = self.path(author_key)?;
        permit_raw_key(path.as_ref(), "get")?;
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
        self.permit_connection("get").await?;
        self.store
            .get_range(&path, start..to)
            .await
            .map(Vec::from)
            .map_err(|error| StoreError::ResponseLost(error.into_source()))
    }

    /// Whether an object exists at the caller's key.
    ///
    /// # Errors
    ///
    /// Returns an error if the key is refused or the store fails.
    /// Returns `Ok(false)` if the object is absent.
    pub async fn has(&self, author_key: &str) -> Result<bool, StoreError> {
        self.permit_connection("has").await?;
        let path = self.path(author_key)?;
        permit_raw_key(path.as_ref(), "has")?;
        match self.store.head(&path).await {
            Ok(_) => Ok(true),
            Err(error) if error.is_not_found() => Ok(false),
            Err(error) => Err(backend(error)),
        }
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
        self.permit_write("delete")?;
        let path = self.raw_mutation_path(author_key)?;
        match self.store.delete(&path).await {
            Ok(()) => Ok(()),
            Err(error) if error.is_not_found() => Ok(()),
            Err(error) => Err(backend(error)),
        }
    }

    /// Metadata for the object at the caller's key.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NoSuchObject`] if the object is absent.
    /// Returns an error if the key is refused or the store fails.
    pub async fn head(&self, author_key: &str) -> Result<ObjectHead, StoreError> {
        self.permit_connection("head").await?;
        let path = self.path(author_key)?;
        permit_raw_key(path.as_ref(), "head")?;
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

    /// Remove every author object under the bound prefix.
    ///
    /// Native file objects stay in the store.
    ///
    /// # Errors
    ///
    /// Backend failure.
    pub async fn clear(&self) -> Result<(), StoreError> {
        self.permit_connection("clear").await?;
        self.permit_write("clear")?;
        for key in self.list().await? {
            self.delete(&key).await?;
        }
        Ok(())
    }

    /// List author object keys relative to the bound prefix.
    ///
    /// Native file objects are omitted.
    ///
    /// # Errors
    ///
    /// Backend failure.
    pub async fn list(&self) -> Result<Vec<String>, StoreError> {
        use futures_util::TryStreamExt as _;

        self.permit_connection("list").await?;

        let trimmed = self.prefix.trim_end_matches('/');
        let scope = (!trimmed.is_empty()).then(|| ObjectPath::new(trimmed));
        let strip = scope
            .as_ref()
            .map_or_default(|path| format!("{}/", path.as_ref()));
        let mut keys: Vec<String> = self
            .store
            .list(scope.as_ref())
            .try_filter_map(|meta| {
                let full = meta.location.as_ref();
                let key = (!is_file_key(full))
                    .then(|| full.strip_prefix(&strip).unwrap_or(full).to_owned());
                std::future::ready(Ok(key))
            })
            .try_collect()
            .await
            .map_err(backend)?;
        keys.sort_unstable();
        Ok(keys)
    }
}

#[cfg(test)]
#[path = "../tests/common/connection.rs"]
pub(crate) mod test_binding;

#[cfg(test)]
mod tests {
    use object_store::{ObjectStore, ObjectStoreExt as _, memory::InMemory, path::Path};

    use super::test_binding::ActiveConnection;
    use super::*;

    fn unavailable(store: Arc<dyn ObjectStore>, container: &str, prefix: &str) -> BoundContainer {
        let postgres = Arc::new(
            wamn_postgres::WamnPostgres::from_host_config(
                std::collections::BTreeMap::new(),
                std::path::PathBuf::new(),
                wamn_app::MAX_HOST_CALL_MS,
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
        BoundContainer::new(
            Objects::new(store),
            container,
            prefix,
            ConnectionAuthority::Live {
                facts: Arc::new(facts),
                id: uuid::Uuid::new_v4(),
                generation: 1,
            },
        )
    }
    fn bound(connection: &ActiveConnection, prefix: &str) -> (BoundContainer, Arc<InMemory>) {
        let store = Arc::new(InMemory::new());
        (
            connection.bind(
                Arc::clone(&store) as Arc<dyn ObjectStore>,
                "wamn-labels",
                prefix,
            ),
            store,
        )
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
    #[ignore = "requires: docker, bin:helm"]
    async fn put_get_delete_list_round_trip() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (container, _store) = bound(&connection, "org-a/labels");

        assert!(!container.has("a.zpl").await.expect("has succeeds"));
        container
            .put("a.zpl", b"^XA^XZ".to_vec())
            .await
            .expect("put");
        assert!(container.has("a.zpl").await.expect("has succeeds"));
        assert_eq!(
            container
                .get_range("a.zpl", 0, u64::MAX)
                .await
                .expect("get"),
            b"^XA^XZ"
        );
        assert_eq!(container.get_range("a.zpl", 1, 2).await.unwrap(), b"XA");
        assert!(
            container
                .get_range("a.zpl", 10, 20)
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

    /// The at-least-once rule: the CALLER supplies a deterministic key and put
    /// overwrites, so a redelivery is one object, not two.
    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn a_redelivery_overwrites_rather_than_duplicating() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (container, _store) = bound(&connection, "p");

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
                .get_range("widget/W-42.zpl", 0, u64::MAX)
                .await
                .expect("get"),
            b"second"
        );
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn listing_returns_author_relative_keys_and_never_the_prefix() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (container, _store) = bound(&connection, "org-a/labels");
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
    #[ignore = "requires: docker, bin:helm"]
    async fn a_traversal_key_is_refused_before_the_store_is_touched() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (container, store) = bound(&connection, "org-a");
        // An object belonging to another project, planted directly.
        store
            .put(&Path::from("org-b/secret"), b"theirs".to_vec().into())
            .await
            .expect("plant");

        let error = container
            .get_range("../org-b/secret", 0, u64::MAX)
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
    #[ignore = "requires: docker, bin:helm"]
    async fn deleting_an_absent_object_succeeds() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (container, _store) = bound(&connection, "p");
        container
            .delete("never-existed")
            .await
            .expect("delete is idempotent");
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn getting_an_absent_object_is_no_such_object() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (container, _store) = bound(&connection, "p");
        let error = container
            .get_range("absent", 0, u64::MAX)
            .await
            .expect_err("must fail");
        assert!(matches!(error, StoreError::NoSuchObject));
    }

    /// Two bindings on one store cannot see each other's objects.
    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn two_prefixes_on_one_store_are_isolated() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let store = Arc::new(InMemory::new()) as Arc<dyn ObjectStore>;
        let a = connection.bind(Arc::clone(&store), "wamn-labels", "org-a");
        let b = connection.bind(Arc::clone(&store), "wamn-labels", "org-b");

        a.put("shared-name.zpl", b"a's".to_vec())
            .await
            .expect("put");
        b.put("shared-name.zpl", b"b's".to_vec())
            .await
            .expect("put");

        assert_eq!(
            a.get_range("shared-name.zpl", 0, u64::MAX)
                .await
                .expect("get"),
            b"a's"
        );
        assert_eq!(
            b.get_range("shared-name.zpl", 0, u64::MAX)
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
    #[ignore = "requires: docker, bin:helm"]
    async fn head_reports_size_and_a_real_timestamp() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (container, _store) = bound(&connection, "p");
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
    #[ignore = "requires: docker, bin:helm"]
    async fn clear_leaves_author_objects_in_another_prefix() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let store = Arc::new(InMemory::new()) as Arc<dyn ObjectStore>;
        let mine = connection.bind(Arc::clone(&store), "wamn-labels", "org-a");
        let theirs = connection.bind(Arc::clone(&store), "wamn-labels", "org-b");

        mine.put("x.zpl", b"mine".to_vec()).await.expect("put");
        mine.put("deep/y.zpl", b"mine".to_vec()).await.expect("put");
        theirs.put("x.zpl", b"theirs".to_vec()).await.expect("put");

        mine.clear().await.expect("clear");

        assert!(mine.list().await.expect("list").is_empty());
        assert_eq!(
            theirs.list().await.expect("list"),
            vec!["x.zpl".to_string()],
            "clearing one binding must not touch a neighbour sharing the container"
        );
        assert_eq!(
            theirs.get_range("x.zpl", 0, u64::MAX).await.expect("get"),
            b"theirs"
        );
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn read_binding_reads_but_refuses_every_mutation() {
        let connection = ActiveConnection::start().await.expect("active connection");
        let (container, _) = bound(&connection, "p");
        container.put("item", b"original".to_vec()).await.unwrap();
        let reader = container.with_read_only(true);
        assert!(reader.put("item", b"changed".to_vec()).await.is_err());
        assert!(reader.delete("item").await.is_err());
        assert!(reader.clear().await.is_err());
        assert_eq!(
            reader.get_range("item", 0, u64::MAX).await.unwrap(),
            b"original"
        );
        assert!(reader.has("item").await.unwrap());
        assert_eq!(reader.head("item").await.unwrap().size, 8);
        assert_eq!(reader.list().await.unwrap(), vec!["item"]);
    }

    /// The store handle can carry credentials; Debug must never render it.
    #[test]
    fn debug_does_not_render_the_store_handle() {
        let private = "private-backend-marker";
        let store = object_store::prefix::PrefixStore::new(InMemory::new(), private);
        let container = unavailable(Arc::new(store), "labels", "p");
        assert!(!format!("{container:?}").contains(private));
    }
}
