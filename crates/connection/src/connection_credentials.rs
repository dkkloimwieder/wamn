//! Connection credentials read through the project platform login.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use moka::sync::Cache;
use tokio::sync::OnceCell;
use uuid::Uuid;
use wamn_envelope::encryption::{Encrypted, Envelope, Plaintext};
use wamn_registry::ProjectEnvKey;

use crate::connection_facts::ConnectionSource;
use crate::connection_memory::{ConnectionFact, bounded};
use crate::project_connections::store::ConnectionGeneration;

/// Credential material omitted from debug output.
pub struct Secret(Plaintext);

impl Secret {
    pub fn expose(&self) -> &str {
        std::str::from_utf8(self.0.expose()).expect("credential was checked when decrypted")
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(..)")
    }
}

/// Bind each encrypted credential to its immutable identifier.
pub fn credential_context(id: Uuid) -> Vec<u8> {
    serde_json::to_vec(&("connection-credential", id)).expect("serialize credential context")
}

/// Read the encrypted value of a credential through a platform login.
pub async fn read_encrypted_credential(
    connection: &mut sqlx::PgConnection,
    id: Uuid,
) -> sqlx::Result<Option<Encrypted>> {
    let row = sqlx::query_as::<_, (Vec<u8>, Vec<u8>, Vec<u8>, String)>(
        "SELECT ciphertext, nonce, wrapped_key, key_id FROM platform.credential_value
         WHERE credential_id=$1",
    )
    .bind(id)
    .fetch_optional(connection)
    .await?;
    Ok(
        row.map(|(ciphertext, nonce, wrapped_key, key_id)| Encrypted {
            ciphertext,
            nonce,
            wrapped_key,
            key_id,
        }),
    )
}

/// Decrypt a credential after releasing the database transaction.
pub async fn decrypt_credential(
    envelope: &Envelope,
    id: Uuid,
    encrypted: &Encrypted,
) -> anyhow::Result<Secret> {
    let plaintext = envelope.decrypt(encrypted, &credential_context(id)).await?;
    std::str::from_utf8(plaintext.expose()).context("credential is not UTF-8")?;
    Ok(Secret(plaintext))
}

/// The credential value is absent from the project database.
#[derive(Debug)]
pub struct MissingCredential;

impl fmt::Display for MissingCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("credential unavailable")
    }
}

impl std::error::Error for MissingCredential {}

type Key = (ProjectEnvKey, Uuid);
type Read = OnceCell<Result<Arc<Secret>, Arc<ReadError>>>;

#[derive(Debug)]
struct ReadError {
    key: Key,
    source: anyhow::Error,
}

impl fmt::Display for ReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "read credential {} for {}: {}",
            self.key.1, self.key.0, self.source
        )
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// The host's shared reader and bounded cache of credential values.
pub struct CredentialReader {
    envelope: Arc<Envelope>,
    values: Cache<Key, Arc<Secret>>,
    pending: Mutex<HashMap<Key, Arc<Read>>>,
}

impl fmt::Debug for CredentialReader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CredentialReader")
            .finish_non_exhaustive()
    }
}

impl CredentialReader {
    pub fn new(envelope: Arc<Envelope>) -> Self {
        Self {
            envelope,
            values: bounded(),
            pending: Mutex::default(),
        }
    }

    async fn read<F>(
        &self,
        key: Key,
        rejected: Option<&Arc<Secret>>,
        borrowed_session: bool,
        load: impl FnOnce() -> F,
    ) -> anyhow::Result<Arc<Secret>>
    where
        F: Future<Output = anyhow::Result<Secret>>,
    {
        if rejected.is_none()
            && let Some(value) = self.values.get(&key)
        {
            return Ok(value);
        }
        let read = {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(value) = self.values.get(&key) {
                if rejected.is_none_or(|old| !Arc::ptr_eq(old, &value)) {
                    return Ok(value);
                }
                self.values.invalidate(&key);
            }
            if borrowed_session {
                None
            } else {
                Some(Arc::clone(pending.entry(key.clone()).or_default()))
            }
        };
        let Some(read) = read else {
            // A borrowed session cannot wait for a shared read that needs a checkout.
            let value = match Box::pin(load()).await {
                Ok(value) => Arc::new(value),
                Err(source) => return Err(ReadError { key, source }.into()),
            };
            self.values.insert(key, Arc::clone(&value));
            return Ok(value);
        };
        let pending = PendingRead {
            reader: self,
            key,
            read,
        };
        pending
            .read
            .get_or_init(|| async {
                Box::pin(load()).await.map(Arc::new).map_err(|source| {
                    Arc::new(ReadError {
                        key: pending.key.clone(),
                        source,
                    })
                })
            })
            .await
            .as_ref()
            .map(Arc::clone)
            .map_err(|error| anyhow::Error::new(Arc::clone(error)))
    }
}

struct PendingRead<'a> {
    reader: &'a CredentialReader,
    key: Key,
    read: Arc<Read>,
}

impl Drop for PendingRead<'_> {
    fn drop(&mut self) {
        let mut pending = self
            .reader
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !pending
            .get(&self.key)
            .is_some_and(|read| Arc::ptr_eq(read, &self.read))
        {
            return;
        }
        // Publish and detach together so a rejection of the new value starts a new read.
        match self.read.get() {
            Some(Ok(value)) => {
                self.reader
                    .values
                    .insert(self.key.clone(), Arc::clone(value));
            }
            Some(Err(_)) => {}
            // The map and this guard hold the last two references after cancellation.
            None if Arc::strong_count(&self.read) == 2 => {}
            None => return,
        }
        pending.remove(&self.key);
    }
}

#[derive(Clone)]
struct ProjectReader {
    database: std::sync::Weak<wamn_postgres::WamnPostgres>,
    project: wamn_registry::ProjectId,
    env: wamn_registry::EnvName,
}

/// Connection credentials selected through the project platform pool.
pub struct ConnectionCredentials {
    org: Option<wamn_registry::OrgId>,
    secrets: Option<Arc<CredentialReader>>,
    project: Option<ProjectReader>,
}

impl Clone for ConnectionCredentials {
    fn clone(&self) -> Self {
        Self {
            org: self.org.clone(),
            secrets: self.secrets.as_ref().map(Arc::clone),
            project: self.project.clone(),
        }
    }
}

impl std::fmt::Debug for ConnectionCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConnectionCredentials")
            .field("available", &self.project.is_some())
            .finish_non_exhaustive()
    }
}

impl ConnectionCredentials {
    /// Read connection rows without a system database.
    pub fn for_org(org: &wamn_registry::OrgId, secrets: Option<Arc<CredentialReader>>) -> Self {
        Self {
            org: Some(org.to_owned()),
            secrets,
            project: None,
        }
    }

    pub(crate) fn with_project_database(
        mut self,
        database: std::sync::Weak<wamn_postgres::WamnPostgres>,
        project: &wamn_registry::ProjectId,
        env: &wamn_registry::EnvName,
    ) -> Self {
        self.project = Some(ProjectReader {
            database,
            project: project.to_owned(),
            env: env.to_owned(),
        });
        self
    }

    pub(crate) fn project_connections(
        &self,
        project: &wamn_registry::ProjectId,
        env: &wamn_registry::EnvName,
    ) -> anyhow::Result<Arc<wamn_postgres::WamnPostgres>> {
        let target = self
            .project
            .as_ref()
            .context("project database unavailable")?;
        anyhow::ensure!(
            &target.project == project && &target.env == env,
            "connection project mismatch"
        );
        target
            .database
            .upgrade()
            .context("project database was unloaded")
    }

    pub fn connection_name<'a>(&self, handle: &'a str) -> anyhow::Result<&'a str> {
        let (org, name) = wamn_connection_type::parse_org_credential_handle(handle)
            .map_err(anyhow::Error::msg)?;
        let configured_org = self
            .org
            .as_ref()
            .context("connection credentials unavailable")?;
        anyhow::ensure!(configured_org == &org, "credential org mismatch");
        Ok(name)
    }
}

/// The connection memory reads (docs/architecture/execution.md#connection-memory).
/// Connection generations are immutable. Credential values can be deleted.
impl ConnectionCredentials {
    /// The active generation, status, credential, principal and lease coordinates of one
    /// connection of the environment.
    pub async fn connection_fact(
        &self,
        project: &wamn_registry::ProjectId,
        env: &wamn_registry::EnvName,
        id: &uuid::Uuid,
    ) -> anyhow::Result<Option<ConnectionFact>> {
        let database = self.project_connections(project, env)?;
        crate::project_connections::connection_fact(&database, project, id).await
    }

    /// One generation of one connection of the environment.
    pub async fn connection_generation(
        &self,
        project: &wamn_registry::ProjectId,
        env: &wamn_registry::EnvName,
        id: &uuid::Uuid,
        generation: i64,
    ) -> anyhow::Result<Option<ConnectionGeneration>> {
        let database = self.project_connections(project, env)?;
        crate::project_connections::connection_generation(&database, project, id, generation).await
    }

    /// Read and decrypt the value on a cache miss or after a rejection.
    pub(crate) async fn credential_value(
        &self,
        key: &ProjectEnvKey,
        project: &wamn_registry::ProjectId,
        env: &wamn_registry::EnvName,
        credential: Uuid,
        rejected: Option<&Arc<Secret>>,
        source: &mut ConnectionSource<'_>,
    ) -> anyhow::Result<Arc<Secret>> {
        let reader = self
            .secrets
            .as_ref()
            .context("credential reader unavailable")?;
        let borrowed_session = matches!(source, ConnectionSource::Session(_));
        let load = || async move {
            let database = self.project_connections(project, env)?;
            let encrypted = crate::project_connections::encrypted_credential(
                &database, project, credential, source,
            )
            .await?
            .ok_or(MissingCredential)?;
            decrypt_credential(&reader.envelope, credential, &encrypted).await
        };
        reader
            .read(
                (key.to_owned(), credential),
                rejected,
                borrowed_session,
                load,
            )
            .await
    }

    /// The map from integration name to connection id of the environment.
    pub async fn env_connections(
        &self,
        project: &wamn_registry::ProjectId,
        env: &wamn_registry::EnvName,
    ) -> anyhow::Result<std::collections::BTreeMap<String, uuid::Uuid>> {
        let database = self.project_connections(project, env)?;
        crate::project_connections::env_connections(&database, project).await
    }
}
