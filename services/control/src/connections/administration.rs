//! Connection administration in one project database, with system-owned type metadata.

use std::{borrow::Cow, fmt};

use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection, Postgres};
use uuid::Uuid;
use wamn_connection::project_connections::store::CredentialReference;
use wamn_identity_protocol::PrincipalId;
use wamn_registry::{EnvName, OrgId, ProjectId};
use wamn_routes::host_wire::ConnectionTestRequest;
use wamn_routes::{HostOperation, host_operations as routes};

use wamn_connection::administration::{
    ConnectionError, refuse, validate_required_fields, validates,
};
use wamn_connection::project_connections::EventType;
use wamn_kubernetes_client::kubernetes::CredentialSecret;

use crate::control_route::{decode_route, invalid_input};
use wamn_app::native_routes::Refusal;

use super::credentials::{StoreVersion, WriteCredentials};
use super::project::{
    Administration, ConnectionInsert, ConnectionRow, ConnectionState, CopySource, EventRow,
    IntegrationFacts, Lookup, SystemFacts, TestContext, TokenChange, connection_types,
    integration_metadata, required_version, target, versions,
};

pub(crate) fn store_error(source: anyhow::Error) -> ConnectionError {
    ConnectionError::with_source("store_error", "credential", source)
}

/// The project databases selected by a parsed integration request.
pub(crate) struct RequestTarget {
    pub(crate) project: ProjectId,
    pub(crate) env: Option<EnvName>,
    pub(crate) source_env: Option<EnvName>,
    pub(crate) name: Option<String>,
    pub(crate) before: Option<String>,
    pub(crate) write: WriteFields,
}

#[derive(Default)]
pub(crate) struct WriteFields {
    creation: Option<CreationFields>,
    pub(crate) credential: Option<String>,
}

struct CreationFields {
    authority: Option<String>,
    parameters: Value,
    integration_type: String,
    auth_type: String,
    external_system: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct ConnectionLookup<'a> {
    pub(crate) name: Option<&'a str>,
    pub(crate) creation_types: Option<(&'a str, &'a str)>,
}

impl WriteFields {
    pub(crate) fn lookup<'a>(&'a self, name: Option<&'a str>) -> ConnectionLookup<'a> {
        ConnectionLookup {
            name,
            creation_types: self.creation.as_ref().map(|request| {
                (
                    request.integration_type.as_str(),
                    request.auth_type.as_str(),
                )
            }),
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
            let request = decode_route(&routes::INTEGRATION_TYPE_LIST, request)?;
            (request.project, None, None, None)
        }
        HostOperation::ExternalSystemList | HostOperation::ConnectionList => {
            let request = if operation == HostOperation::ExternalSystemList {
                decode_route(&routes::EXTERNAL_SYSTEM_LIST, request)?
            } else {
                decode_route(&routes::CONNECTION_LIST, request)?
            };
            (request.project, Some(request.env), None, None)
        }
        HostOperation::ExternalSystemWrite | HostOperation::ExternalSystemDelete => {
            let route = match operation {
                HostOperation::ExternalSystemWrite => &routes::EXTERNAL_SYSTEM_WRITE,
                _ => &routes::EXTERNAL_SYSTEM_DELETE,
            };
            let request = decode_route(route, request)?;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionAuthorize => {
            let request = decode_route(&routes::CONNECTION_AUTHORIZE, request)?;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionGet => {
            let request = decode_route(&routes::CONNECTION_GET, request)?;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionDeactivate => {
            let request = decode_route(&routes::CONNECTION_DEACTIVATE, request)?;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionEvents => {
            let request = decode_route(&routes::CONNECTION_EVENTS, request)?;
            before = request.before;
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionWrite => {
            let request = decode_route(&routes::CONNECTION_WRITE, request)?;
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
                creation: Some(CreationFields {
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
            let request = decode_route(&routes::CONNECTION_COPY, request)?;
            (
                request.project,
                Some(request.env),
                Some(request.name),
                Some(request.source_env),
            )
        }
        HostOperation::ConnectionSetCredential => {
            let request = decode_route(&routes::CONNECTION_SET_CREDENTIAL, request)?;
            write.credential = Some(request.credential);
            (request.project, Some(request.env), Some(request.name), None)
        }
        HostOperation::ConnectionActivate => {
            let request = decode_route(&routes::CONNECTION_ACTIVATE, request)?;
            write.credential = request.credential;
            (request.project, Some(request.env), Some(request.name), None)
        }
        _ => return Err(invalid_input("operation")),
    };
    if name
        .as_deref()
        .is_some_and(|name| !wamn_registry::name::valid_connection_name(name))
    {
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
    if !wamn_registry::name::valid_connection_name(&request.name) {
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
    let ConnectionLookup {
        name,
        creation_types,
    } = lookup;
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
        let (integration, auth) = match (existing, creation_types) {
            (Some(types), _) => types,
            (None, Some((integration, auth))) => (integration.to_owned(), auth.to_owned()),
            (None, None) => return Err(refuse("not_found", "connection")),
        };
        if operation == HostOperation::ConnectionGet {
            facts.read_versions(system, Some(&integration)).await?;
            return Ok(facts);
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
                    metadata.exclusive,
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
    Authorize(ConnectionRow),
    Test(TestContext),
    Deactivated {
        id: Uuid,
        name: String,
        principal_id: Uuid,
        credentials: Vec<CredentialReference>,
    },
    Other(Value),
}

/// A validated write that can stage its Secret after the read transaction ends.
pub(crate) struct ConnectionWrite {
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
        mut creation,
        credential,
    } = request;
    let requested_parameters = creation
        .as_mut()
        .map(|request| std::mem::take(&mut request.parameters));
    let activating = operation == HostOperation::ConnectionActivate;
    let existing = database.lock_connection(&name).await?;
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
    let credential =
        check_credential(credential, credential_id, auth, &metadata.credential_schema)?;
    let insert = if let Some(target) = target {
        let resource = resource_key(
            metadata.resource_key_template.as_deref(),
            authority,
            &schemas,
            parameters,
        )?;
        Some(ConnectionInsert {
            id,
            integration: integration.to_owned(),
            auth: auth.to_owned(),
            external,
            target,
            resource,
            authority: authority.map(str::to_owned),
        })
    } else {
        None
    };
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

fn check_credential(
    credential: Option<String>,
    credential_id: Option<Uuid>,
    auth: &str,
    schema: &Value,
) -> Result<Option<String>, ConnectionError> {
    if (auth == "none") != (credential.is_none() && credential_id.is_none()) {
        return Err(refuse("invalid_input", "credential"));
    }
    match credential {
        Some(value) => {
            let parsed: Value =
                serde_json::from_str(&value).map_err(|_| refuse("invalid_input", "credential"))?;
            if !validates(&parsed, schema) {
                return Err(refuse("invalid_input", "credential"));
            }
            Ok(Some(value))
        }
        None => Ok(None),
    }
}

fn resource_key(
    template: Option<&str>,
    authority: Option<&str>,
    schemas: &[&Value],
    parameters: &Value,
) -> Result<Option<String>, ConnectionError> {
    let Some(template) = template else {
        return Ok(None);
    };
    let mut resource = template.to_owned();
    for part in template.split('{').skip(1) {
        let field = part
            .split_once('}')
            .ok_or_else(|| refuse("invalid_input", "resource_key"))?
            .0;
        if field == "authority"
            && let Some(authority) = authority
        {
            resource = resource.replace("{authority}", authority);
            continue;
        }
        if !schemas
            .iter()
            .any(|schema| schema["properties"][field]["immutable"] == true)
        {
            return Err(refuse("invalid_input", "resource_key"));
        }
        let value = match parameters.get(field) {
            Some(Value::String(value)) => Cow::Borrowed(value.as_str()),
            None | Some(Value::Null) => return Err(refuse("invalid_input", "resource_key")),
            Some(value) => Cow::Owned(value.to_string()),
        };
        resource = resource.replace(&format!("{{{field}}}"), &value);
    }
    Ok(Some(resource))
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
                "oauth2_client_credentials" | "oauth2_client_credentials_jwt"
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
    /// Stage a fresh credential version with no transaction open.
    pub(crate) async fn stage(
        mut self,
        store: &dyn WriteCredentials,
        org: &OrgId,
        project: &ProjectId,
        env: &EnvName,
    ) -> Result<StagedWrite, ConnectionError> {
        let stored = match self.credential.take() {
            Some(value) => Some(store_credential(store, org, project, env, &value).await?),
            None => None,
        };
        Ok(StagedWrite {
            write: self,
            stored,
        })
    }
}

/// A validated write whose new credential, if any, is available in the store.
#[derive(Debug)]
pub(crate) struct StagedWrite {
    write: ConnectionWrite,
    stored: Option<StoredCredential>,
}

impl StagedWrite {
    /// Publish the validated generation. The caller commits before using the result.
    pub(crate) async fn publish(
        &self,
        database: &mut Administration<'_, '_>,
        env: &EnvName,
        facts: &mut SystemFacts,
    ) -> Result<Outcome, ConnectionError> {
        let write = &self.write;
        let current = database.lock_connection(&write.name).await?;
        if current.map(|row| row.state) != write.expected {
            return Err(refuse("invalid_input", "connection"));
        }
        if let Some(connection) = &write.insert {
            let domain = facts
                .platform_domain
                .take()
                .expect("new connection reads the platform domain")
                .map_err(|source| {
                    ConnectionError::with_source("database_error", "principal_id", source.into())
                })?;
            let principal = database
                .write_service(&domain, &format!("connection-{}", write.id), &write.name)
                .await?;
            database
                .insert_connection(connection, &write.name, principal)
                .await?;
        }
        let generation = database
            .write_generation(
                write.id,
                self.stored
                    .as_ref()
                    .map(|credential| credential.id)
                    .or(write.credential_id),
                self.stored.as_ref(),
                write.token_change,
                &write.parameters,
            )
            .await?;
        if let Some(principal) = write.activation_principal {
            database.activate_connection(write.id).await?;
            database
                .record_success(write.id, generation, EventType::Activate)
                .await?;
            return Ok(Outcome::Other(json!({
                "id": write.id,
                "name": write.name,
                "env": env,
                "principal_id": principal,
            })));
        }
        if self.stored.is_some() {
            database
                .record_success(write.id, generation, EventType::CredentialChange)
                .await?;
        }
        Ok(Outcome::Connection(
            details(database, facts, write.id).await?,
        ))
    }

    /// Discard a staged version when publication fails before commit.
    pub(crate) async fn discard(self, store: &dyn WriteCredentials) -> Result<(), ConnectionError> {
        if let Some(stored) = self.stored {
            store
                .destroy(&stored.version.reference, &stored.version.version)
                .await
                .map_err(store_error)?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct StoredCredential {
    pub(crate) id: Uuid,
    pub(crate) version: StoreVersion,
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
            HostOperation::ExternalSystemList => database.list_external_systems().await?,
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
        let (name, principal_id, credentials) = database.deactivate_connection(id).await?;
        return Ok(Outcome::Deactivated {
            id,
            name,
            principal_id,
            credentials,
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

async fn store_credential(
    store: &dyn WriteCredentials,
    org: &OrgId,
    project: &ProjectId,
    env: &EnvName,
    value: &str,
) -> Result<StoredCredential, ConnectionError> {
    let id = Uuid::now_v7();
    let secret = CredentialSecret {
        name: wamn_registry::credential_secret_name(org, project, env),
        org: org.as_str(),
        env: env.as_str(),
        project: project.as_str(),
    };
    let version = store
        .put(secret, id, value.as_bytes())
        .await
        .map_err(store_error)?;
    Ok(StoredCredential { id, version })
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
            let request = decode_route(&routes::CONNECTION_TEST, payload)?;
            validate_test_request(&request)
        };
        parse(&request).unwrap();
        for version in [Value::Null, json!(1), json!(i32::MAX)] {
            request["version"] = version;
            parse(&request).unwrap();
        }
        for version in [json!(0), json!(-1), json!(i64::MAX), json!("1")] {
            request["version"] = version;
            let error = parse(&request).unwrap_err();
            assert!(matches!(error, Refusal::Declared(refusal) if matches!(
                refusal.as_ref(), wamn_routes::host_wire::DeclaredRefusal::InvalidInput { field }
                    if field == "version"
            )));
        }
    }

    #[derive(Debug, Default)]
    struct RecordingStore(std::sync::Mutex<Vec<Vec<u8>>>);

    #[async_trait::async_trait]
    impl WriteCredentials for RecordingStore {
        async fn put(
            &self,
            _target: CredentialSecret<'_>,
            id: uuid::Uuid,
            value: &[u8],
        ) -> anyhow::Result<StoreVersion> {
            self.0.lock().unwrap().push(value.to_vec());
            Ok(StoreVersion {
                reference: format!("reference-{id}"),
                version: "1".into(),
            })
        }
        async fn destroy(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn credential_value_reaches_the_store_with_a_new_reference() {
        let store = RecordingStore::default();
        let value = r#"{"key":"private-1234"}"#;
        let metadata = store_credential(
            &store,
            &"acme".parse().unwrap(),
            &"app".parse().unwrap(),
            &"dev".parse().unwrap(),
            value,
        )
        .await
        .unwrap();
        assert_eq!(*store.0.lock().unwrap(), vec![value.as_bytes()]);
        assert_eq!(
            metadata.version.reference,
            format!("reference-{}", metadata.id)
        );
    }

    #[test]
    fn staged_parameters_use_the_union_and_immutable_fields_stay_fixed() {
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
