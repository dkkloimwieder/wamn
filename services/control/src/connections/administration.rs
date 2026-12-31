//! Connection administration in one project database, with system-owned type metadata.

use std::fmt;

use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection, Postgres};
use uuid::Uuid;
use wamn_identity_protocol::PrincipalId;
use wamn_log_event::Severity;
use wamn_registry::{EnvName, OrgId, ProjectId};
use wamn_routes::host_wire::ConnectionTestRequest;
use wamn_routes::{HostOperation, host_operations as routes};

use wamn_connection::administration::{
    ConnectionError, refuse, validate_required_fields, validates,
};
use wamn_connection::connection_credentials::credential_context;
use wamn_connection::project_connections::EventType;
use wamn_envelope::encryption::{Encrypted, Envelope};
use zeroize::Zeroizing;

use crate::control_route::invalid_input;
use wamn_app::native_routes::{Refusal, parse_route};

use super::project::{
    Administration, ConnectionInsert, ConnectionRow, ConnectionState, CopySource, EventRow,
    IntegrationFacts, Lookup, SystemFacts, TestContext, TokenChange, connection_types,
    integration_metadata, required_version, target, versions,
};

/// The project databases selected by a parsed integration request.
pub(crate) struct RequestTarget {
    pub(crate) project: ProjectId,
    pub(crate) env: Option<EnvName>,
    pub(crate) source_env: Option<EnvName>,
    pub(crate) name: Option<String>,
    pub(crate) before: Option<String>,
    pub(crate) write: WriteFields,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct LoggingSettings {
    pub(crate) level: Option<Severity>,
    pub(crate) payload: Option<bool>,
}

#[derive(Default)]
pub(crate) struct WriteFields {
    logging: LoggingSettings,
    creation: Option<CreationFields>,
    pub(crate) credential: Option<String>,
}

pub(crate) struct CreationFields {
    expected_generation: Option<i64>,
    authority: Option<String>,
    parameters: Value,
    integration_type: String,
    auth_type: String,
    external_system: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct ConnectionLookup<'a> {
    pub(crate) name: Option<&'a str>,
    pub(crate) creation: Option<&'a CreationFields>,
}

impl WriteFields {
    pub(crate) fn lookup<'a>(&'a self, name: Option<&'a str>) -> ConnectionLookup<'a> {
        ConnectionLookup {
            name,
            creation: self.creation.as_ref(),
        }
    }
}

/// Read the database coordinates and check the connection name.
pub(crate) fn request_target(
    operation: HostOperation,
    request: Value,
) -> Result<RequestTarget, Refusal> {
    let mut write = WriteFields::default();
    let mut before = None;
    let (project, env, name, source_env) = match operation {
        HostOperation::IntegrationTypeList => {
            let request = parse_route(&routes::INTEGRATION_TYPE_LIST, request)?;
            (request.project, None, None, None)
        }
        HostOperation::ExternalSystemList | HostOperation::ConnectionList => {
            let request = if operation == HostOperation::ExternalSystemList {
                parse_route(&routes::EXTERNAL_SYSTEM_LIST, request)?
            } else {
                parse_route(&routes::CONNECTION_LIST, request)?
            };
            (request.project, Some(request.env), None, None)
        }
        HostOperation::ExternalSystemWrite | HostOperation::ExternalSystemDelete => {
            let route = match operation {
                HostOperation::ExternalSystemWrite => &routes::EXTERNAL_SYSTEM_WRITE,
                _ => &routes::EXTERNAL_SYSTEM_DELETE,
            };
            let request = parse_route(route, request)?;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionAuthorize => {
            let request = parse_route(&routes::CONNECTION_AUTHORIZE, request)?;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionGet => {
            let request = parse_route(&routes::CONNECTION_GET, request)?;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionDeactivate => {
            let request = parse_route(&routes::CONNECTION_DEACTIVATE, request)?;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionEvents => {
            let request = parse_route(&routes::CONNECTION_EVENTS, request)?;
            before = request.before;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionWrite => {
            let request = parse_route(&routes::CONNECTION_WRITE, request)?;
            if request.expected_generation.is_some_and(|number| number < 0) {
                return Err(invalid_input("expected_generation"));
            }
            if request.integration_type == "edge" {
                return Err(crate::control_route::integration::connection_refusal(
                    refuse("edge_device", "integration_type"),
                ));
            }
            if request.integration_type.is_empty() {
                return Err(invalid_input("integration_type"));
            }
            if request.auth_type.is_empty() {
                return Err(invalid_input("auth_type"));
            }
            if !request.parameters.is_object() {
                return Err(invalid_input("parameters"));
            }
            write = WriteFields {
                logging: LoggingSettings {
                    level: request
                        .log_level
                        .as_deref()
                        .map(str::parse)
                        .transpose()
                        .map_err(|_| invalid_input("log_level"))?,
                    payload: request.log_payload,
                },
                creation: Some(CreationFields {
                    expected_generation: request.expected_generation,
                    authority: request.authority,
                    parameters: request.parameters,
                    integration_type: request.integration_type,
                    auth_type: request.auth_type,
                    external_system: request.external_system,
                }),
                credential: request.credential,
            };
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionCopy => {
            let request = parse_route(&routes::CONNECTION_COPY, request)?;
            (
                request.project,
                Some(request.env),
                Some(request.name),
                Some(request.source_env),
            )
        }
        HostOperation::ConnectionSetCredential => {
            let request = parse_route(&routes::CONNECTION_SET_CREDENTIAL, request)?;
            write.credential = Some(request.credential);
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionActivate => {
            let request = parse_route(&routes::CONNECTION_ACTIVATE, request)?;
            write.credential = request.credential;
            (request.project, Some(request.env), Some(request.name), None)
        }
        _ => return Err(invalid_input("operation")),
    };
    if name.as_deref().is_some_and(|name| {
        !wamn_registry::name::valid_env_connection_name(name)
            && (matches!(
                operation,
                HostOperation::ExternalSystemWrite | HostOperation::ExternalSystemDelete
            ) || !wamn_registry::identifiers::api_service_name_is_valid(name))
    }) {
        return Err(invalid_input("name"));
    }
    Ok(RequestTarget {
        project,
        env,
        source_env,
        name,
        before,
        write,
    })
}

/// Check the candidate version, connection name, and parameters.
pub(crate) fn validate_test_request(request: &ConnectionTestRequest) -> Result<(), Refusal> {
    if request.version.is_some_and(|version| version <= 0) {
        return Err(invalid_input("version"));
    }
    if !wamn_registry::name::valid_env_connection_name(&request.name)
        && !wamn_registry::identifiers::api_service_name_is_valid(&request.name)
    {
        return Err(invalid_input("name"));
    }
    if !request.parameters.is_object() {
        return Err(invalid_input("parameters"));
    }
    Ok(())
}

/// Read the system data needed by a connection operation before its project transaction.
pub(crate) fn read_system_facts<'a, 'connection>(
    system: impl Acquire<'connection, Database = Postgres> + Send + 'a,
    project: &'a mut PgConnection,
    caller: PrincipalId,
    org: &'a OrgId,
    env: &'a EnvName,
    operation: HostOperation,
    lookup: ConnectionLookup<'a>,
) -> impl Future<Output = Result<SystemFacts, ConnectionError>> + Send + 'a {
    let ConnectionLookup { name, creation } = lookup;
    async move {
        let mut facts = SystemFacts::default();
        let connection = match operation {
            HostOperation::ConnectionWrite
            | HostOperation::ConnectionGet
            | HostOperation::ConnectionCopy
            | HostOperation::ConnectionActivate
            | HostOperation::ConnectionSetCredential
            | HostOperation::ConnectionTest => {
                let name = name.expect("validated name");
                Some((name, connection_types(project, name, &caller).await?))
            }
            HostOperation::ConnectionList => None,
            _ => return Ok(facts),
        };
        let mut system = system.acquire().await.map_err(|source| {
            ConnectionError::with_source("database_error", "connection", source.into())
        })?;
        let system = &mut *system;
        let Some((name, existing)) = connection else {
            facts.read_versions(system, None).await?;
            return Ok(facts);
        };
        let new = existing.is_none();
        let (integration, auth) = match (existing, creation) {
            (Some(types), _) => types,
            (None, Some(request)) => (
                request.integration_type.clone(),
                request.auth_type.clone(),
            ),
            (None, None) => return Err(refuse("not_found", "connection")),
        };
        if operation == HostOperation::ConnectionGet {
            facts.read_versions(system, Some(&integration)).await?;
            return Ok(facts);
        }
        let expected = creation.and_then(|request| request.expected_generation);
        if integration == "edge"
            && operation != HostOperation::ConnectionActivate
            && expected.is_none()
        {
            return Err(refuse("edge_device", "integration_type"));
        }
        if new && !wamn_registry::name::valid_env_connection_name(name) {
            return Err(refuse("invalid_input", "name"));
        }
        let testing = operation == HostOperation::ConnectionTest;
        let metadata = integration_metadata(system, &integration, &auth, operation.name()).await?;
        if new && let Some(metadata) = &metadata {
            facts.target = Some(
                target(
                    system,
                    caller,
                    operation.name(),
                    org,
                    Some(env.as_str()),
                    metadata.local_only,
                )
                .await,
            );
            facts.platform_domain =
                Some(wamn_identity::identity::app::service::platform_domain(system).await);
        }
        if !testing {
            facts.required_version =
                required_version(system, caller, operation.name(), org, env, name).await?;
        }
        let versions = versions(system, &integration).await?;
        if !testing && operation != HostOperation::ConnectionActivate {
            facts.read_versions(system, Some(&integration)).await?;
        }
        facts.integration = Some(IntegrationFacts {
            integration,
            auth,
            metadata,
            versions,
        });
        Ok(facts)
    }
}

/// Project row and registry version data for a connection response.
#[derive(Debug)]
pub(crate) struct ConnectionDetails {
    pub(crate) row: ConnectionRow,
    pub(crate) versions: Vec<i32>,
    pub(crate) deprecated_fields: Vec<String>,
}

/// Results passed to the control route for serialization.
#[derive(Debug)]
pub(crate) enum Outcome {
    Events {
        events: Vec<EventRow>,
        next_before: Option<String>,
    },
    Connection(ConnectionDetails),
    List(Vec<ConnectionDetails>),
    ExternalSystems(wamn_routes::host_wire::ExternalSystemListResult),
    Authorize(ConnectionRow),
    Test(TestContext),
    Deactivated {
        id: Uuid,
        name: String,
        principal_id: Uuid,
    },
    Other(Value),
}

/// A prepared write that can process credentials outside the transaction.
pub(crate) struct ConnectionWrite {
    logging: LoggingSettings,
    logging_only: bool,
    expected_generation: Option<i64>,
    expected: Option<ConnectionState>,
    id: Uuid,
    name: String,
    insert: Option<ConnectionInsert>,
    activation_principal: Option<Uuid>,
    credential: Option<String>,
    credential_id: Option<Uuid>,
    token_change: TokenChange,
    parameters: Value,
}

impl fmt::Debug for ConnectionWrite {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConnectionWrite")
            .field("id", &self.id)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn write_conflict(expected_generation: Option<i64>) -> ConnectionError {
    let code = match expected_generation {
        Some(0) => "connection_exists",
        Some(_) => "connection_changed",
        None => "invalid_input",
    };
    refuse(code, "connection")
}

/// Validate a write against the current project and registry state.
pub(crate) async fn prepare_write(
    database: &mut Administration<'_, '_>,
    operation: HostOperation,
    name: String,
    request: WriteFields,
    facts: &mut SystemFacts,
    source: Option<CopySource>,
) -> Result<ConnectionWrite, ConnectionError> {
    let WriteFields {
        logging,
        mut creation,
        credential,
    } = request;
    let requested_parameters = creation
        .as_mut()
        .map(|request| std::mem::take(&mut request.parameters));
    let activating = operation == HostOperation::ConnectionActivate;
    let existing = database.lock_connection(&name).await?;
    let expected_generation = creation
        .as_ref()
        .and_then(|request| request.expected_generation);
    if let Some(number) = expected_generation
        && existing.as_ref().map_or(Some(0), |row| {
            row.state.active.then_some(row.state.generation)
        }) != Some(number)
    {
        return Err(write_conflict(expected_generation));
    }
    if existing.is_none() && operation != HostOperation::ConnectionWrite {
        return Err(refuse("not_found", "connection"));
    }
    let new = existing.is_none();
    let id = existing
        .as_ref()
        .map_or_else(Uuid::new_v4, |row| row.state.id);
    let (integration, auth) = if let Some(row) = &existing {
        (row.integration_type.as_str(), row.auth_type.as_str())
    } else {
        let request = creation
            .as_ref()
            .expect("new connection has request fields");
        (
            request.integration_type.as_str(),
            request.auth_type.as_str(),
        )
    };
    if integration == "edge" && !activating {
        return Err(refuse("edge_device", "integration_type"));
    }
    let types = facts
        .integration
        .as_ref()
        .expect("write reads its integration facts");
    if (types.integration.as_str(), types.auth.as_str()) != (integration, auth) {
        return Err(refuse("immutable_field", "connection"));
    }
    let metadata = types
        .metadata
        .as_ref()
        .ok_or_else(|| refuse("invalid_input", "auth_type"))?;
    let target = if new {
        Some(
            facts
                .target
                .take()
                .ok_or_else(|| refuse("invalid_input", "connection"))??,
        )
    } else {
        None
    };
    let stored_authority = existing.as_ref().and_then(|row| row.authority.as_deref());
    let authority = check_authority(
        operation,
        creation
            .as_ref()
            .and_then(|request| request.authority.as_deref()),
        stored_authority,
        !new,
        &metadata.runtime_type,
    )?;
    let versions = &types.versions;
    let schemas: Vec<&Value> = versions.iter().map(|row| &row.parameter_schema).collect();
    if schemas.is_empty() {
        return Err(refuse("invalid_input", "integration_type"));
    }
    let previous = database
        .previous(id, existing.as_ref().map(|row| row.state.generation))
        .await?;
    let changed_parameters = select_parameters(
        operation,
        requested_parameters,
        source,
        (integration, auth),
        authority,
    )?;
    let parameters = changed_parameters
        .as_ref()
        .unwrap_or_else(|| &previous.as_ref().expect("existing generation").0);
    if metadata.runtime_type == "wasm" && parameters.get("authority").is_some() {
        return Err(refuse("invalid_input", "parameters"));
    }
    validate_connection_parameters(
        parameters,
        previous.as_ref().map(|p| &p.0),
        &schemas,
        &metadata.auth_schema,
    )?;
    if let Some(version) = facts.required_version {
        let published = versions
            .iter()
            .find(|entry| entry.version == version)
            .ok_or_else(|| refuse("invalid_input", "version"))?;
        validate_version_parameters(parameters, &published.parameter_schema)?;
    }
    let external: Option<Uuid> = if let Some(name) = creation
        .as_ref()
        .and_then(|request| request.external_system.as_deref())
    {
        Some(
            database
                .external_system_id(Some(name), Lookup::Read)
                .await?
                .ok_or_else(|| refuse("not_found", "external_system"))?,
        )
    } else {
        None
    };
    if let (Some(request), Some(row)) = (&creation, &existing)
        && (row.integration_type != request.integration_type
            || row.auth_type != request.auth_type
            || row.external_system_id != external)
    {
        return Err(refuse("immutable_field", "connection"));
    }
    let credential_id = if activating {
        None
    } else {
        previous.as_ref().and_then(|p| p.1)
    };
    validate_credential(
        credential.as_deref(),
        credential_id,
        (integration, auth),
        parameters,
        metadata.credential_schema.as_ref(),
    )?;
    let insert = target.map(|target| ConnectionInsert {
        id,
        integration: integration.to_owned(),
        auth: auth.to_owned(),
        external,
        target,
        authority: authority.map(str::to_owned),
    });
    let token_change = token_change(
        activating,
        auth,
        credential.as_deref(),
        previous.as_ref().map(|p| &p.0["auth"]),
        &parameters["auth"],
    );
    let activation_principal = activating.then(|| {
        existing
            .as_ref()
            .expect("existing connection")
            .service_principal_id
    });
    Ok(ConnectionWrite {
        expected_generation,
        logging,
        logging_only: operation == HostOperation::ConnectionWrite
            && (logging.level.is_some() || logging.payload.is_some())
            && credential.is_none()
            && previous
                .as_ref()
                .is_some_and(|(stored, _)| stored == parameters),
        expected: existing.map(|row| row.state),
        id,
        name,
        insert,
        activation_principal,
        credential,
        credential_id,
        token_change,
        parameters: changed_parameters.unwrap_or_else(|| previous.expect("existing generation").0),
    })
}

fn select_parameters(
    operation: HostOperation,
    requested: Option<Value>,
    source: Option<CopySource>,
    (integration, auth): (&str, &str),
    authority: Option<&str>,
) -> Result<Option<Value>, ConnectionError> {
    match operation {
        HostOperation::ConnectionWrite => Ok(requested),
        HostOperation::ConnectionCopy => {
            let source = source.ok_or_else(|| refuse("not_found", "connection"))?;
            if integration != source.integration_type || auth != source.auth_type {
                return Err(refuse("immutable_field", "integration_type"));
            }
            if source.authority.as_deref() != authority {
                return Err(refuse("immutable_field", "authority"));
            }
            Ok(Some(source.parameters))
        }
        HostOperation::ConnectionActivate | HostOperation::ConnectionSetCredential => Ok(None),
        _ => unreachable!("the route selects connection writes"),
    }
}

fn check_authority<'a>(
    operation: HostOperation,
    requested: Option<&'a str>,
    stored_authority: Option<&'a str>,
    existing: bool,
    runtime_type: &str,
) -> Result<Option<&'a str>, ConnectionError> {
    let authority = if operation == HostOperation::ConnectionWrite {
        requested
    } else {
        stored_authority
    };
    if runtime_type == "wasm" {
        wamn_http::wasm_authority::wasm_authority_port(
            authority.ok_or_else(|| refuse("invalid_input", "authority"))?,
        )?;
    } else if authority.is_some() {
        return Err(refuse("invalid_input", "authority"));
    }
    if existing && stored_authority != authority {
        return Err(refuse("immutable_field", "authority"));
    }
    Ok(authority)
}

pub(crate) fn validate_credential(
    credential: Option<&str>,
    credential_id: Option<Uuid>,
    (integration, auth): (&str, &str),
    parameters: &Value,
    schema: Option<&Value>,
) -> Result<(), ConnectionError> {
    let invalid = || refuse("invalid_input", "credential");
    if integration == "http" {
        use wamn_http::CredentialValidationError;

        wamn_http::validate_credential(auth, parameters.get("auth"), credential).map_err(
            |error| match error {
                CredentialValidationError::Parameters => refuse("invalid_input", "parameters.auth"),
                CredentialValidationError::Credential => invalid(),
            },
        )?;
    }
    let absent = credential.is_none() && credential_id.is_none();
    if (auth == "none") != absent {
        return Err(invalid());
    }
    if integration != "http"
        && let Some(value) = credential
    {
        if auth == "google_service_account" {
            wamn_storage::client::validate_gcs_credential(value).map_err(|_| invalid())?;
        }
        let parsed: Value = serde_json::from_str(value).map_err(|_| invalid())?;
        if !validates(&parsed, schema.ok_or_else(invalid)?) {
            return Err(invalid());
        }
    }
    Ok(())
}

fn token_change(
    activating: bool,
    auth: &str,
    credential: Option<&str>,
    previous_auth: Option<&Value>,
    parameters_auth: &Value,
) -> TokenChange {
    if activating
        || previous_auth != Some(parameters_auth)
        || (credential.is_some()
            && matches!(
                auth,
                "oauth2_client_credentials" | "oauth2_client_credentials_jwt" | "oauth2_jwt_bearer"
            ))
    {
        TokenChange::Delete
    } else if credential.is_some() && auth == "oauth2_authorization_code" {
        TokenChange::Expire
    } else {
        TokenChange::Keep
    }
}

impl ConnectionWrite {
    /// Encrypt a new credential after closing the read transaction.
    pub(crate) async fn encrypt_credential(
        &mut self,
        envelope: &Envelope,
    ) -> Result<Option<EncryptedCredential>, ConnectionError> {
        let Some(value) = self.credential.take().map(Zeroizing::new) else {
            return Ok(None);
        };
        let id = Uuid::now_v7();
        let encrypted = envelope
            .encrypt(value.as_bytes(), &credential_context(id))
            .await
            .map_err(|source| {
                ConnectionError::with_source("credential_key_unavailable", "env", source.into())
            })?;
        Ok(Some(EncryptedCredential { id, encrypted }))
    }

    /// Publish the validated write. The caller commits before using the result.
    pub(crate) async fn publish(
        &self,
        database: &mut Administration<'_, '_>,
        env: &EnvName,
        facts: &mut SystemFacts,
        stored: Option<&EncryptedCredential>,
    ) -> Result<Outcome, ConnectionError> {
        // Revocation locks the service first. Check it again after preparation rolled back.
        if let Some(principal) = self.activation_principal
            && facts
                .integration
                .as_ref()
                .is_some_and(|types| types.integration == "edge")
        {
            database.require_active_device(principal).await?;
        }
        let current = database.lock_connection(&self.name).await?;
        if current.as_ref().map(|row| &row.state) != self.expected.as_ref()
            || self
                .activation_principal
                .is_some_and(|id| current.is_none_or(|row| row.service_principal_id != id))
        {
            return Err(write_conflict(self.expected_generation));
        }
        if self.logging_only {
            database.update_logging(self.id, self.logging).await?;
            return Ok(Outcome::Connection(
                details(database, facts, self.id).await?,
            ));
        }
        if let Some(connection) = &self.insert {
            let domain = facts
                .platform_domain
                .take()
                .expect("new connection reads the platform domain")
                .map_err(|source| {
                    ConnectionError::with_source("database_error", "principal_id", source.into())
                })?;
            let principal = database
                .write_service(&domain, &format!("connection-{}", self.id), &self.name)
                .await?;
            database
                .insert_connection(connection, &self.name, principal)
                .await?;
        }
        let generation = database
            .write_generation(
                self.id,
                self.credential_id,
                stored,
                self.token_change,
                self.logging,
                &self.parameters,
            )
            .await?;
        if let Some(principal) = self.activation_principal {
            database.activate_connection(self.id).await?;
            database
                .record_success(self.id, generation, EventType::Activate)
                .await?;
            return Ok(Outcome::Other(json!({
                "id": self.id,
                "name": self.name,
                "env": env,
                "principal_id": principal,
            })));
        }
        if stored.is_some() {
            database
                .record_success(self.id, generation, EventType::CredentialChange)
                .await?;
        }
        Ok(Outcome::Connection(
            details(database, facts, self.id).await?,
        ))
    }
}

#[derive(Debug)]
pub(crate) struct EncryptedCredential {
    pub(crate) id: Uuid,
    pub(crate) encrypted: Encrypted,
}

/// Read connection configuration or change local state in the caller's transaction.
pub(crate) async fn configure(
    database: &mut Administration<'_, '_>,
    facts: &SystemFacts,
    operation: HostOperation,
    name: Option<&str>,
    before: Option<&str>,
) -> Result<Outcome, ConnectionError> {
    if matches!(
        operation,
        HostOperation::ExternalSystemList
            | HostOperation::ExternalSystemWrite
            | HostOperation::ExternalSystemDelete
    ) {
        let value = match operation {
            HostOperation::ExternalSystemList => {
                return database
                    .list_external_systems()
                    .await
                    .map(Outcome::ExternalSystems);
            }
            HostOperation::ExternalSystemWrite => {
                database.insert_external_system(name).await?;
                json!({"name":name})
            }
            HostOperation::ExternalSystemDelete => {
                let id = database
                    .external_system_id(name, Lookup::Lock)
                    .await?
                    .ok_or_else(|| refuse("not_found", "name"))?;
                database.refuse_external_system_references(id).await?;
                database.delete_external_system(id).await?;
                json!({"name":name})
            }
            _ => return Err(refuse("invalid_input", "operation")),
        };
        return Ok(Outcome::Other(value));
    }
    if operation == HostOperation::ConnectionList {
        let ids = database.connection_ids().await?;
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            rows.push(details(database, facts, id).await?);
        }
        return Ok(Outcome::List(rows));
    }
    let lookup = if matches!(
        operation,
        HostOperation::ConnectionTest | HostOperation::ConnectionEvents
    ) {
        Lookup::Read
    } else {
        Lookup::Lock
    };
    let id = database
        .connection_id(name, lookup)
        .await?
        .ok_or_else(|| refuse("not_found", "connection"))?;
    if operation == HostOperation::ConnectionDeactivate {
        let (name, principal_id) = database.deactivate_connection(id).await?;
        return Ok(Outcome::Deactivated {
            id,
            name,
            principal_id,
        });
    }
    if operation == HostOperation::ConnectionGet {
        return Ok(Outcome::Connection(details(database, facts, id).await?));
    }
    if operation == HostOperation::ConnectionEvents {
        const PAGE_SIZE: u16 = 100;
        let before = before
            .map(|value| {
                value
                    .parse::<i64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .ok_or_else(|| refuse("invalid_input", "before"))
            })
            .transpose()?;
        let mut events = database
            .connection_events(id, before, i64::from(PAGE_SIZE) + 1)
            .await?;
        let next_before = if events.len() > usize::from(PAGE_SIZE) {
            events.pop();
            events.last().map(|event| event.id.clone())
        } else {
            None
        };
        return Ok(Outcome::Events {
            events,
            next_before,
        });
    }
    match operation {
        HostOperation::ConnectionAuthorize => {
            let row = database.connection_summary(id).await?;
            if !row.active {
                return Err(refuse("connection_inactive", "connection"));
            }
            if row.auth_type != "oauth2_authorization_code" {
                return Err(refuse("unsupported_auth_type", "auth_type"));
            }
            Ok(Outcome::Authorize(row))
        }
        HostOperation::ConnectionTest => {
            let types = facts
                .integration
                .as_ref()
                .expect("test reads its integration facts");
            Ok(Outcome::Test(database.test_context(id, types).await?))
        }
        _ => Err(refuse("invalid_input", "operation")),
    }
}

async fn details(
    database: &mut Administration<'_, '_>,
    facts: &SystemFacts,
    id: Uuid,
) -> Result<ConnectionDetails, ConnectionError> {
    let row = database.connection_summary(id).await?;
    let (versions, deprecated_fields) = facts.version_summary(&row.integration_type);
    Ok(ConnectionDetails {
        row,
        versions,
        deprecated_fields,
    })
}

/// Validate the fields required by one selected or live version.
pub(crate) fn validate_version_parameters(
    parameters: &Value,
    schema: &Value,
) -> Result<(), ConnectionError> {
    validate_required_fields(parameters, schema)?;
    if let Some(fields) = schema["properties"].as_object() {
        for (field, definition) in fields {
            if let Some(value) = parameters.get(field)
                && !validates(value, definition)
            {
                return Err(refuse("invalid_input", "parameters"));
            }
        }
    }
    Ok(())
}

/// Validate staged fields against the published union and preserve immutable values.
pub(crate) fn validate_connection_parameters(
    parameters: &Value,
    previous: Option<&Value>,
    schemas: &[impl std::borrow::Borrow<Value>],
    auth_schema: &Value,
) -> Result<(), ConnectionError> {
    let values = parameters
        .as_object()
        .ok_or_else(|| refuse("invalid_input", "parameters"))?;
    if !schemas
        .iter()
        .any(|schema| validate_required_fields(parameters, schema.borrow()).is_ok())
    {
        return Err(refuse("invalid_input", "parameters"));
    }
    for (field, value) in values {
        if field == "auth" {
            continue;
        }
        if !schemas
            .iter()
            .filter_map(|schema| schema.borrow()["properties"].get(field))
            .any(|schema| validates(value, schema))
        {
            return Err(refuse("invalid_input", "parameters"));
        }
    }
    if !validates(parameters.get("auth").unwrap_or(&json!({})), auth_schema) {
        return Err(refuse("invalid_input", "parameters.auth"));
    }
    if let Some(previous) = previous.filter(|value| value.is_object()) {
        for schema in schemas {
            if let Some(fields) = schema.borrow()["properties"].as_object() {
                for (field, definition) in fields {
                    if definition["immutable"] == true
                        && previous.get(field) != parameters.get(field)
                    {
                        return Err(refuse("immutable_field", "parameters"));
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_versions_are_optional_positive_integers() {
        let mut request = json!({"project":"one","env":"dev","name":"api","parameters":{}});
        let parse = |payload: &Value| {
            let request = parse_route(&routes::CONNECTION_TEST, payload)?;
            validate_test_request(&request)
        };
        parse(&request).unwrap();
        for version in [Value::Null, json!(1), json!(i32::MAX)] {
            request["version"] = version;
            parse(&request).unwrap();
        }
        for version in [json!(i64::MAX), json!("1")] {
            request["version"] = version;
            assert!(matches!(parse(&request),
                Err(Refusal::Delivery(wamn_app::native_routes::DeliveryError::InvalidPayload(pointer))) if pointer == "/version"
            ));
        }
        for version in [json!(0), json!(-1)] {
            request["version"] = version;
            let error = parse(&request).unwrap_err();
            assert!(matches!(error, Refusal::Declared(refusal) if matches!(
                refusal.as_ref(), wamn_routes::host_wire::DeclaredRefusal::InvalidInput { field, .. }
                    if field == "version"
            )));
        }
    }

    #[test]
    fn parameters_use_the_union_and_immutable_fields_stay_fixed() {
        let schemas = vec![
            json!({"properties":{"bucket":{"type":"string","immutable":true}}}),
            json!({"properties":{"bucket":{"type":"string","immutable":true},"region":{"type":"string"}}}),
        ];
        let before = json!({"bucket":"one"});
        let auth = json!({"type":"object","properties":{},"additionalProperties":false});
        assert!(
            validate_connection_parameters(
                &json!({"bucket":"one","region":"east"}),
                Some(&before),
                &schemas,
                &auth
            )
            .is_ok()
        );
        assert_eq!(
            validate_connection_parameters(
                &json!({"bucket":"two"}),
                Some(&before),
                &schemas,
                &auth
            )
            .unwrap_err()
            .code,
            "immutable_field"
        );
        assert!(
            validate_connection_parameters(
                &json!({"bucket":"one","unknown":1}),
                Some(&before),
                &schemas,
                &auth
            )
            .is_err()
        );
        assert!(
            validate_connection_parameters(
                &json!({"bucket":"one","auth":{"key":"secret"}}),
                Some(&before),
                &schemas,
                &auth
            )
            .is_err()
        );
    }
}
