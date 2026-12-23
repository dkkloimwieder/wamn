//! The connection facts of a call, from the connection memory and from
//! Postgres (docs/architecture/execution.md#connection-memory).
//!

use std::sync::Arc;

use anyhow::Context as _;

use crate::connection_credentials::{ConnectionCredentials, Secret};
use crate::connection_memory::{ConnectionFact, EnvConnections};
use crate::project_connections::store::{ConnectionGeneration, ConnectionStore};
use wamn_authority::connection_authority::{
    AuthorityError, HttpConnectionAuthority, parse_http_definition,
};
use wamn_connection_type::http_auth::{ApiKeyLocation, AuthType};
use wamn_connection_type::{BlobstoreDefinition, ConnectionDefinitionError, RequirementType};
use wamn_postgres::WamnPostgres;

/// One live permission check, never retained in connection memory.
#[derive(Debug)]
pub struct EdgeConnection {
    pub id: uuid::Uuid,
    pub integration: String,
    pub active: bool,
    pub allowed: bool,
    pub user: wamn_identity_protocol::PrincipalId,
    pub log_level: wamn_log_event::Severity,
}

/// The active connection facts and their generation.
#[derive(Debug)]
pub struct ConnectionAnswer {
    pub fact: ConnectionFact,
    pub generation: Arc<ConnectionGeneration>,
    pub definition: ConnectionDefinition,
}

/// Parsed parameters for a host connection.
#[derive(Debug)]
pub enum ConnectionDefinition {
    Http {
        authority: Result<HttpConnectionAuthority, AuthorityError>,
        auth: Result<AuthType, serde_json::Error>,
    },
    Blobstore(Result<BlobstoreDefinition, Arc<ConnectionDefinitionError>>),
    Other,
}

impl ConnectionAnswer {
    /// Return the configured HTTP credential header or the error that prevented parsing the settings.
    pub fn credential_header(&self) -> Result<Option<&str>, &serde_json::Error> {
        let ConnectionDefinition::Http { auth, .. } = &self.definition else {
            return Ok(None);
        };
        Ok(match auth.as_ref()? {
            AuthType::ApiKey(ApiKeyLocation::Header(header)) | AuthType::Hmac { header } => {
                Some(header.as_header_name().as_str())
            }
            _ => None,
        })
    }

    pub fn new(fact: ConnectionFact, generation: ConnectionGeneration) -> Self {
        let parameters = &generation.parameters;
        let definition = match RequirementType::for_integration(&generation.integration_type) {
            Some(RequirementType::Http) => ConnectionDefinition::Http {
                authority: parse_http_definition(parameters),
                auth: AuthType::parse(&generation.auth_type, parameters.get("auth")),
            },
            Some(RequirementType::Blobstore) => ConnectionDefinition::Blobstore(
                BlobstoreDefinition::parse_for(parameters, &generation.integration_type)
                    .map_err(Arc::new),
            ),
            None => ConnectionDefinition::Other,
        };
        Self {
            fact,
            generation: Arc::new(generation),
            definition,
        }
    }
}

/// Access to the host's cache for connection answers.
/// Answers have a fixed 60-second lifetime, even when `revocation_seconds` is zero.
pub trait ConnectionCache: std::fmt::Debug + Send + Sync {
    fn get(
        &self,
        project: &wamn_registry::ProjectEnvKey,
        id: &uuid::Uuid,
    ) -> Option<Arc<ConnectionAnswer>>;
    fn insert(
        &self,
        project: &wamn_registry::ProjectEnvKey,
        id: uuid::Uuid,
        answer: Arc<ConnectionAnswer>,
    );
    fn invalidate(&self, project: &wamn_registry::ProjectEnvKey, id: &uuid::Uuid);
}

/// Selects where to read connection rows.
#[derive(Debug)]
pub enum ConnectionSource<'a> {
    /// Read through the project platform pool.
    Pool,
    /// A platform session for the same project, with no open transaction.
    Session(&'a mut sqlx::PgConnection),
}

/// Project-owned connection reader, also used by incoming authentication and file routes.
#[derive(Debug)]
pub struct ConnectionFacts {
    oauth_encryption: Option<Arc<wamn_envelope::encryption::Envelope>>,
    reader: ConnectionCredentials,
    project_env_key: wamn_registry::ProjectEnvKey,
    project: wamn_registry::ProjectId,
    env: wamn_registry::EnvName,
    cache: Option<Arc<dyn ConnectionCache>>,
    app: Option<Arc<wamn_app::app_config::AppConfig>>,
}

impl ConnectionFacts {
    pub fn new(
        reader: Arc<ConnectionCredentials>,
        database: &Arc<WamnPostgres>,
        project_env_key: &wamn_registry::ProjectEnvKey,
        project: &wamn_registry::ProjectId,
        env: &wamn_registry::EnvName,
    ) -> Self {
        let database = Arc::downgrade(database);
        Self {
            oauth_encryption: None,
            reader: Arc::unwrap_or_clone(reader).with_project_database(database, project, env),
            project_env_key: project_env_key.to_owned(),
            project: project.to_owned(),
            env: env.to_owned(),
            cache: None,
            app: None,
        }
    }
    pub fn with_cache(
        mut self,
        cache: Arc<dyn ConnectionCache>,
        app: Arc<wamn_app::app_config::AppConfig>,
    ) -> Self {
        self.cache = Some(cache);
        self.app = Some(app);
        self
    }
    pub fn with_oauth_encryption(
        mut self,
        envelope: Option<Arc<wamn_envelope::encryption::Envelope>>,
    ) -> Self {
        self.oauth_encryption = envelope;
        self
    }
    pub fn oauth_encryption(&self) -> Option<Arc<wamn_envelope::encryption::Envelope>> {
        self.oauth_encryption.as_ref().map(Arc::clone)
    }
    pub fn env(&self) -> &wamn_registry::EnvName {
        &self.env
    }
    pub fn project(&self) -> &wamn_registry::ProjectId {
        &self.project
    }
    pub fn project_env_key(&self) -> &wamn_registry::ProjectEnvKey {
        &self.project_env_key
    }
    pub fn reader(&self) -> &ConnectionCredentials {
        &self.reader
    }
    pub async fn edge_connection(
        &self,
        name: &str,
        app: &wamn_registry::AppName,
    ) -> anyhow::Result<Option<EdgeConnection>> {
        let pools = self.reader.project_connections(&self.project, &self.env)?;
        crate::project_connections::edge_connection(&pools, &self.project, name, app.as_str()).await
    }

    /// Read the live connection fact before reusing cached generation metadata.
    pub async fn answer(&self, id: &uuid::Uuid) -> anyhow::Result<Option<Arc<ConnectionAnswer>>> {
        self.answer_from(id, &mut ConnectionSource::Pool).await
    }

    /// Read live connection metadata from the selected project session or pool.
    pub async fn answer_from(
        &self,
        id: &uuid::Uuid,
        source: &mut ConnectionSource<'_>,
    ) -> anyhow::Result<Option<Arc<ConnectionAnswer>>> {
        let fact = match source {
            ConnectionSource::Pool => {
                self.reader
                    .connection_fact(&self.project, &self.env, id)
                    .await?
            }
            ConnectionSource::Session(connection) => ConnectionStore::new(connection)
                .fact(id)
                .await
                .context("read connection fact")?,
        };
        let Some(fact) = fact else {
            return Ok(None);
        };
        if let Some(answer) = self
            .cache
            .as_ref()
            .and_then(|cache| cache.get(&self.project_env_key, id))
            .filter(|answer| answer.fact == fact)
        {
            return Ok(Some(answer));
        }
        let generation = match source {
            ConnectionSource::Pool => {
                self.reader
                    .connection_generation(&self.project, &self.env, id, fact.active_generation)
                    .await?
            }
            ConnectionSource::Session(connection) => ConnectionStore::new(connection)
                .generation(id, fact.active_generation)
                .await
                .context("read connection generation")?,
        }
        .context("connection generation unavailable")?;
        let answer = Arc::new(ConnectionAnswer::new(fact, generation));
        if answer.fact.status == crate::connection_memory::ConnectionStatus::Active
            && let Some(cache) = &self.cache
        {
            cache.insert(&self.project_env_key, *id, Arc::clone(&answer));
        }
        Ok(Some(answer))
    }
    pub async fn connection(&self, id: &uuid::Uuid) -> anyhow::Result<Option<ConnectionFact>> {
        Ok(self.answer(id).await?.map(|answer| answer.fact.clone()))
    }
    pub async fn read_again(
        &self,
        id: &uuid::Uuid,
    ) -> anyhow::Result<Option<Arc<ConnectionAnswer>>> {
        if let Some(cache) = &self.cache {
            cache.invalidate(&self.project_env_key, id);
        }
        self.answer(id).await
    }
    pub async fn env_connections(&self) -> anyhow::Result<EnvConnections> {
        Ok(EnvConnections {
            connections: self
                .reader
                .env_connections(&self.project, &self.env)
                .await?,
        })
    }
    /// The bound runtime type from the workload's declaration.
    pub fn runtime_type(&self, id: &uuid::Uuid) -> Option<wamn_connection_type::RuntimeType> {
        let connection_id = id.to_string();
        self.app
            .as_ref()?
            .components
            .iter()
            .flat_map(|component| &component.connections)
            .find(|binding| binding.connection_id == connection_id)
            .map(|binding| binding.runtime_type)
    }
    /// Read the credential selected by a connection fact.
    pub async fn secret(
        &self,
        id: uuid::Uuid,
        rejected: Option<&Arc<Secret>>,
    ) -> anyhow::Result<Arc<Secret>> {
        self.secret_from(id, rejected, &mut ConnectionSource::Pool)
            .await
    }

    /// Read a credential using the selected source for its encrypted value.
    pub async fn secret_from(
        &self,
        id: uuid::Uuid,
        rejected: Option<&Arc<Secret>>,
        source: &mut ConnectionSource<'_>,
    ) -> anyhow::Result<Arc<Secret>> {
        self.reader
            .credential_value(
                &self.project_env_key,
                &self.project,
                &self.env,
                id,
                rejected,
                source,
            )
            .await
    }
}
