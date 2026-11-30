//! SQL operations on the caller's open project administration transaction.

use std::collections::HashMap;

use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{Connection as _, PgConnection, Postgres, Row as _, Transaction};
use uuid::Uuid;
use wamn_connection::administration::{ConnectionError, refuse};
use wamn_connection::project_connections::store::CredentialReference;
use wamn_connection::project_connections::{ConnectionEvent, EventOutcome, EventType};
use wamn_identity_protocol::PrincipalId;
use wamn_registry::{EnvName, OrgId, platform_domain::PlatformDomain};

use crate::connections::administration::StoredCredential;

/// Whether administration needs to hold the row until transaction end.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Lookup {
    Read,
    Lock,
}

/// Data for a new connection before its first generation is written.
#[derive(Debug)]
pub(crate) struct ConnectionInsert {
    pub(crate) id: Uuid,
    pub(crate) integration: String,
    pub(crate) auth: String,
    pub(crate) external: Option<Uuid>,
    pub(crate) target: Uuid,
    pub(crate) resource: Option<String>,
    pub(crate) authority: Option<String>,
}

/// How a credential or parameter change affects the current token.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TokenChange {
    Keep,
    Delete,
    Expire,
}

/// Parameters and immutable coordinates read from the copy source.
#[derive(Debug)]
pub(crate) struct CopySource {
    pub(crate) integration_type: String,
    pub(crate) auth_type: String,
    pub(crate) parameters: Value,
    pub(crate) authority: Option<String>,
}

/// Connection data projected from the project database for the control wire adapter.
#[derive(Debug)]
pub(crate) struct ConnectionRow {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) integration_type: String,
    pub(crate) auth_type: String,
    pub(crate) external_system_id: Option<Uuid>,
    pub(crate) target_id: Uuid,
    pub(crate) resource_key: Option<String>,
    pub(crate) authority: Option<String>,
    pub(crate) active_generation: i64,
    pub(crate) service_principal_id: Uuid,
    pub(crate) active: bool,
    pub(crate) parameters: Value,
    pub(crate) credential_created_at: Option<String>,
    pub(crate) credential_created_by: Option<Uuid>,
    pub(crate) refresh_status: Option<String>,
    pub(crate) expires_at: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ConnectionState {
    pub(crate) id: Uuid,
    pub(crate) generation: i64,
    pub(crate) active: bool,
}

#[derive(Debug)]
pub(crate) struct WriteContext {
    pub(crate) state: ConnectionState,
    pub(crate) integration_type: String,
    pub(crate) auth_type: String,
    pub(crate) authority: Option<String>,
    pub(crate) external_system_id: Option<Uuid>,
    pub(crate) service_principal_id: Uuid,
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct IntegrationMetadata {
    pub(crate) runtime_type: String,
    pub(crate) exclusive: bool,
    pub(crate) resource_key_template: Option<String>,
    pub(crate) auth_schema: Value,
    pub(crate) credential_schema: Value,
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct TypeVersion {
    pub(crate) version: i32,
    pub(crate) parameter_schema: Value,
}

#[derive(Debug, sqlx::FromRow)]
struct CredentialRow {
    reference: String,
    version: String,
}

impl From<CredentialRow> for CredentialReference {
    fn from(row: CredentialRow) -> Self {
        Self {
            reference: row.reference,
            version: row.version,
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct TestContext {
    active: bool,
    pub(crate) integration_type: String,
    pub(crate) auth_type: String,
    pub(crate) parameters: Value,
    reference: Option<String>,
    version: Option<String>,
}

impl TestContext {
    pub(crate) fn credential(&self) -> Option<(&str, &str)> {
        self.reference.as_deref().zip(self.version.as_deref())
    }
}

#[derive(Debug)]
pub(crate) struct IntegrationFacts {
    pub(crate) integration: String,
    pub(crate) auth: String,
    pub(crate) metadata: Option<IntegrationMetadata>,
    pub(crate) versions: Vec<TypeVersion>,
}

#[derive(Debug, Default)]
pub(crate) struct SystemFacts {
    pub(crate) integration: Option<IntegrationFacts>,
    pub(crate) required_version: Option<i32>,
    pub(crate) target: Option<Result<Uuid, ConnectionError>>,
    pub(crate) platform_domain:
        Option<Result<PlatformDomain, wamn_identity::service::ServiceError>>,
    summaries: HashMap<String, (Vec<i32>, Vec<String>)>,
}

impl SystemFacts {
    pub(crate) async fn read_versions(
        &mut self,
        system: &mut PgConnection,
        integration: Option<&str>,
    ) -> Result<(), ConnectionError> {
        self.summaries = sqlx::query_as(
            "SELECT t.code, ARRAY(SELECT version FROM registry.integration_type_version
                          WHERE integration_type=t.code ORDER BY version),
                    ARRAY(SELECT DISTINCT f.key FROM registry.integration_type_version v,
                          jsonb_each(v.parameter_schema->'properties') f
                          WHERE v.integration_type=t.code AND f.value->>'deprecated'='true'
                          ORDER BY f.key)
             FROM registry.integration_type t WHERE $1::text IS NULL OR t.code=$1",
        )
        .bind(integration)
        .fetch_all(system)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|(code, versions, deprecated)| (code, (versions, deprecated)))
        .collect();
        Ok(())
    }

    pub(crate) fn version_summary(&self, integration: &str) -> (Vec<i32>, Vec<String>) {
        self.summaries.get(integration).cloned().unwrap_or_default()
    }
}

/// Read the immutable connection types under the caller's identity.
pub(crate) async fn connection_types(
    project: &mut PgConnection,
    name: &str,
    caller: &PrincipalId,
) -> Result<Option<(String, String)>, ConnectionError> {
    let mut transaction = wamn_identity::identity::transaction::read_connection(project, caller)
        .await
        .map_err(database_error)?;
    let types =
        sqlx::query_as("SELECT integration_type, auth_type FROM platform.connection WHERE name=$1")
            .bind(name)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(database_error)?;
    transaction.rollback().await.map_err(database_error)?;
    Ok(types)
}

/// The project transaction for one authorized administration request.
#[derive(Debug)]
pub(crate) struct Administration<'a, 'session> {
    project: &'a mut Transaction<'session, Postgres>,
}

impl<'a, 'session> Administration<'a, 'session> {
    pub(crate) fn new(project: &'a mut Transaction<'session, Postgres>) -> Self {
        Self { project }
    }

    pub(crate) async fn connection_id(
        &mut self,
        name: Option<&str>,
        lookup: Lookup,
    ) -> Result<Option<Uuid>, ConnectionError> {
        let sql = match lookup {
            Lookup::Read => "SELECT id FROM platform.connection WHERE name=$1",
            Lookup::Lock => "SELECT id FROM platform.connection WHERE name=$1 FOR NO KEY UPDATE",
        };
        sqlx::query_scalar(sql)
            .bind(name)
            .fetch_optional(&mut **self.project)
            .await
            .map_err(database_error)
    }

    pub(crate) async fn lock_connection(
        &mut self,
        name: &str,
    ) -> Result<Option<WriteContext>, ConnectionError> {
        sqlx::query(
            "SELECT id,active_generation,active,integration_type,auth_type,
                    authority,external_system_id,service_principal_id
             FROM platform.connection WHERE name=$1 FOR UPDATE",
        )
        .bind(name)
        .try_map(|row: PgRow| {
            Ok(WriteContext {
                state: ConnectionState {
                    id: row.try_get("id")?,
                    generation: row.try_get("active_generation")?,
                    active: row.try_get("active")?,
                },
                integration_type: row.try_get("integration_type")?,
                auth_type: row.try_get("auth_type")?,
                authority: row.try_get("authority")?,
                external_system_id: row.try_get("external_system_id")?,
                service_principal_id: row.try_get("service_principal_id")?,
            })
        })
        .fetch_optional(&mut **self.project)
        .await
        .map_err(database_error)
    }

    pub(crate) async fn previous(
        &mut self,
        id: Uuid,
        generation: Option<i64>,
    ) -> Result<Option<(Value, Option<Uuid>)>, ConnectionError> {
        sqlx::query_as("SELECT parameters,credential_id FROM platform.connection_generation WHERE connection_id=$1 AND generation=$2")
            .bind(id).bind(generation).fetch_optional(&mut **self.project).await.map_err(database_error)
    }

    pub(crate) async fn external_system_id(
        &mut self,
        name: Option<&str>,
        lookup: Lookup,
    ) -> Result<Option<Uuid>, ConnectionError> {
        let sql = match lookup {
            Lookup::Read => "SELECT id FROM platform.external_system WHERE name=$1",
            Lookup::Lock => "SELECT id FROM platform.external_system WHERE name=$1 FOR UPDATE",
        };
        sqlx::query_scalar(sql)
            .bind(name)
            .fetch_optional(&mut **self.project)
            .await
            .map_err(database_error)
    }

    pub(crate) async fn write_service(
        &mut self,
        domain: &PlatformDomain,
        name: &str,
        connection: &str,
    ) -> Result<PrincipalId, ConnectionError> {
        wamn_identity::identity::app::service::write_connection_service(
            domain,
            self.project,
            name,
            connection,
        )
        .await
        .map_err(|source| {
            ConnectionError::with_source("database_error", "principal_id", source.into())
        })
    }

    pub(crate) async fn resource_value(
        &mut self,
        parameters: &Value,
        field: &str,
    ) -> Result<Option<String>, ConnectionError> {
        sqlx::query_scalar("SELECT $1::jsonb ->> $2::text")
            .bind(parameters)
            .bind(field)
            .fetch_one(&mut **self.project)
            .await
            .map_err(database_error)
    }

    pub(crate) async fn insert_connection(
        &mut self,
        row: &ConnectionInsert,
        name: &str,
        principal: PrincipalId,
    ) -> Result<(), ConnectionError> {
        sqlx::query("INSERT INTO platform.connection(id,name,integration_type,auth_type,external_system_id,target_id,resource_key,active_generation,service_principal_id,authority) VALUES($1,$2,$3,$4,$5,$6,$7,1,$8,$9)")
                .bind(row.id).bind(name).bind(&row.integration).bind(&row.auth).bind(row.external).bind(row.target).bind(row.resource.as_deref()).bind(Uuid::from(principal)).bind(row.authority.as_deref()).execute(&mut **self.project).await.map_err(connection_write_error)?;

        Ok(())
    }

    pub(crate) async fn write_generation(
        &mut self,
        id: Uuid,
        credential_id: Option<Uuid>,
        stored: Option<&StoredCredential>,
        token_change: TokenChange,
        parameters: &Value,
    ) -> Result<i64, ConnectionError> {
        let next: i64=sqlx::query_scalar("SELECT coalesce(max(generation),0)+1 FROM platform.connection_generation WHERE connection_id=$1").bind(id).fetch_one(&mut **self.project).await.map_err(database_error)?;
        if let Some(stored) = stored {
            sqlx::query(
                "INSERT INTO platform.credential(id,connection_id,ref,version) VALUES($1,$2,$3,$4)",
            )
            .bind(stored.id)
            .bind(id)
            .bind(&stored.version.reference)
            .bind(&stored.version.version)
            .execute(&mut **self.project)
            .await
            .map_err(database_error)?;
        }
        match token_change {
            TokenChange::Delete => {
                sqlx::query("DELETE FROM platform.oauth_token WHERE connection_id=$1")
                    .bind(id)
                    .execute(&mut **self.project)
                    .await
                    .map_err(database_error)?;
            }
            TokenChange::Expire => {
                sqlx::query(
                    "UPDATE platform.oauth_token SET expires_at='-infinity' WHERE connection_id=$1",
                )
                .bind(id)
                .execute(&mut **self.project)
                .await
                .map_err(database_error)?;
            }
            TokenChange::Keep => {}
        }
        sqlx::query("DELETE FROM platform.oauth_authorization WHERE connection_id=$1")
            .bind(id)
            .execute(&mut **self.project)
            .await
            .map_err(database_error)?;
        sqlx::query("INSERT INTO platform.connection_generation(connection_id,generation,parameters,credential_id) VALUES($1,$2,$3,$4)")
            .bind(id).bind(next).bind(parameters).bind(credential_id).execute(&mut **self.project).await.map_err(database_error)?;
        sqlx::query("UPDATE platform.connection SET active_generation=$2 WHERE id=$1")
            .bind(id)
            .bind(next)
            .execute(&mut **self.project)
            .await
            .map_err(database_error)?;

        Ok(next)
    }

    pub(crate) async fn list_external_systems(&mut self) -> Result<Value, ConnectionError> {
        sqlx::query_scalar("SELECT jsonb_build_object('external_systems',coalesce(jsonb_agg(to_jsonb(s) ORDER BY name),'[]'::jsonb)) FROM platform.external_system s").fetch_one(&mut **self.project).await.map_err(database_error)
    }

    pub(crate) async fn insert_external_system(
        &mut self,
        name: Option<&str>,
    ) -> Result<(), ConnectionError> {
        sqlx::query(
            "INSERT INTO platform.external_system(name) VALUES($1) ON CONFLICT(name) DO NOTHING",
        )
        .bind(name)
        .execute(&mut **self.project)
        .await
        .map_err(database_error)?;
        Ok(())
    }

    pub(crate) async fn delete_external_system(&mut self, id: Uuid) -> Result<(), ConnectionError> {
        sqlx::query("DELETE FROM platform.external_system WHERE id=$1")
            .bind(id)
            .execute(&mut **self.project)
            .await
            .map_err(database_error)?;
        Ok(())
    }

    /// Refuse deleting an external system that another row references.
    pub(crate) async fn refuse_external_system_references(
        &mut self,
        id: Uuid,
    ) -> Result<(), ConnectionError> {
        super::references::refuse_external_system_references(self.project, id).await
    }

    pub(crate) async fn connection_ids(&mut self) -> Result<Vec<Uuid>, ConnectionError> {
        sqlx::query_scalar("SELECT id FROM platform.connection ORDER BY name")
            .fetch_all(&mut **self.project)
            .await
            .map_err(database_error)
    }

    pub(crate) async fn test_context(
        &mut self,
        id: Uuid,
        facts: &IntegrationFacts,
    ) -> Result<TestContext, ConnectionError> {
        let row: TestContext = sqlx::query_as(
            "SELECT c.active, c.integration_type, c.auth_type, g.parameters,
                    k.ref AS reference, k.version
             FROM platform.connection c
             JOIN platform.connection_generation g
               ON (g.connection_id,g.generation)=(c.id,c.active_generation)
             LEFT JOIN platform.credential k ON k.id=g.credential_id
             WHERE c.id=$1",
        )
        .bind(id)
        .fetch_one(&mut **self.project)
        .await
        .map_err(database_error)?;
        if !row.active {
            return Err(refuse("connection_inactive", "connection"));
        }
        if row.auth_type == "oauth2_authorization_code" {
            return Err(refuse("unsupported_auth_type", "auth_type"));
        }
        if facts.integration != row.integration_type || facts.auth != row.auth_type {
            return Err(refuse("invalid_input", "connection"));
        }
        Ok(row)
    }

    pub(crate) async fn activate_connection(&mut self, id: Uuid) -> Result<(), ConnectionError> {
        sqlx::query("UPDATE platform.connection SET active=true WHERE id=$1")
            .bind(id)
            .execute(&mut **self.project)
            .await
            .map_err(connection_write_error)?;
        Ok(())
    }

    pub(crate) async fn deactivate_connection(
        &mut self,
        id: Uuid,
    ) -> Result<(String, Uuid, Vec<CredentialReference>), ConnectionError> {
        let (name, principal, generation) = sqlx::query_as(
            "UPDATE platform.connection SET active=false WHERE id=$1
             RETURNING name, service_principal_id, active_generation",
        )
        .bind(id)
        .fetch_one(&mut **self.project)
        .await
        .map_err(connection_write_error)?;
        let credentials = sqlx::query_as::<_, CredentialRow>(
            "SELECT ref AS reference, version FROM platform.credential WHERE connection_id=$1",
        )
        .bind(id)
        .fetch_all(&mut **self.project)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(CredentialReference::from)
        .collect();
        sqlx::query("DELETE FROM platform.oauth_token WHERE connection_id=$1")
            .bind(id)
            .execute(&mut **self.project)
            .await
            .map_err(database_error)?;
        sqlx::query("DELETE FROM platform.oauth_authorization WHERE connection_id=$1")
            .bind(id)
            .execute(&mut **self.project)
            .await
            .map_err(database_error)?;
        self.record_success(id, generation, EventType::Deactivate)
            .await?;
        Ok((name, principal, credentials))
    }

    pub(crate) async fn record_success(
        &mut self,
        connection: Uuid,
        generation: i64,
        event_type: EventType,
    ) -> Result<(), ConnectionError> {
        ConnectionEvent {
            connection,
            generation,
            event_type,
            principal: None,
        }
        .append(self.project, EventOutcome::Succeeded)
        .await
        .map_err(database_error)
    }

    pub(crate) async fn connection_events(
        &mut self,
        id: Uuid,
        before: Option<i64>,
        limit: i64,
    ) -> Result<Vec<super::EventRow>, ConnectionError> {
        sqlx::query_as(
            "SELECT id::text AS id, generation, principal_id::text AS principal_id,
                    to_jsonb(occurred_at) #>> '{}' AS occurred_at, event_type, outcome
             FROM platform.connection_event WHERE connection_id=$1
               AND ($2::bigint IS NULL OR (connection_event.occurred_at, connection_event.id) <
                   (SELECT occurred_at, id FROM platform.connection_event WHERE id=$2 AND connection_id=$1))
             ORDER BY connection_event.occurred_at DESC, connection_event.id DESC LIMIT $3",
        )
        .bind(id)
        .bind(before)
        .bind(limit)
        .fetch_all(&mut **self.project)
        .await
        .map_err(database_error)
    }

    pub(crate) async fn connection_summary(
        &mut self,
        id: Uuid,
    ) -> Result<ConnectionRow, ConnectionError> {
        sqlx::query(
            "SELECT c.id,c.name,c.integration_type,c.auth_type,c.external_system_id,
                    c.target_id,c.resource_key,c.authority,c.active_generation,c.service_principal_id,
                    c.active,g.parameters,to_jsonb(k.created_at) #>> '{}' AS credential_created_at,
                    k.created_by AS credential_created_by,
                    (SELECT CASE WHEN r.success THEN 'ok' ELSE 'failing' END
                     FROM platform.connection_event e
                     JOIN platform.connection_event_outcome r ON r.code=e.outcome
                     WHERE e.connection_id=c.id AND e.event_type='token_refresh'
                     ORDER BY e.occurred_at DESC,e.id DESC LIMIT 1) AS refresh_status,
                    to_jsonb(o.expires_at) #>> '{}' AS expires_at
             FROM platform.connection c
             JOIN platform.connection_generation g ON (g.connection_id,g.generation)=(c.id,c.active_generation)
             LEFT JOIN platform.credential k ON k.id=g.credential_id
             LEFT JOIN platform.oauth_token o ON o.connection_id=c.id AND o.updated_at <> '-infinity'
             WHERE c.id=$1",
        )
        .bind(id)
        .try_map(|row: PgRow| Ok(ConnectionRow {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            integration_type: row.try_get("integration_type")?,
            auth_type: row.try_get("auth_type")?,
            external_system_id: row.try_get("external_system_id")?,
            target_id: row.try_get("target_id")?,
            resource_key: row.try_get("resource_key")?,
            authority: row.try_get("authority")?,
            active_generation: row.try_get("active_generation")?,
            service_principal_id: row.try_get("service_principal_id")?,
            active: row.try_get("active")?,
            parameters: row.try_get("parameters")?,
            credential_created_at: row.try_get("credential_created_at")?,
            credential_created_by: row.try_get("credential_created_by")?,
            refresh_status: row.try_get("refresh_status")?,
            expires_at: row.try_get("expires_at")?,
        }))
        .fetch_one(&mut **self.project)
        .await
        .map_err(database_error)
    }
}

pub(crate) async fn integration_metadata(
    system: &mut PgConnection,
    integration: &str,
    auth: &str,
    operation: &str,
) -> Result<Option<IntegrationMetadata>, ConnectionError> {
    sqlx::query_as(
        "SELECT t.runtime_type, t.exclusive, t.resource_key_template,
                a.parameter_schema AS auth_schema, a.credential_schema
         FROM registry.integration_type t CROSS JOIN registry.auth_type a
         WHERE t.code=$1 AND a.code=$2 AND ($3 OR EXISTS (
             SELECT FROM registry.integration_type_auth allowed
             WHERE allowed.integration_type=t.code AND allowed.auth_type=a.code))",
    )
    .bind(integration)
    .bind(auth)
    .bind(operation == "connection.test")
    .fetch_optional(system)
    .await
    .map_err(database_error)
}

pub(crate) async fn target(
    system: &mut PgConnection,
    caller: PrincipalId,
    operation: &str,
    org: &OrgId,
    env: Option<&str>,
    exclusive: bool,
) -> Result<Uuid, ConnectionError> {
    let mut tx = system.begin().await.map_err(database_error)?;
    bind_actor(&mut tx, caller, operation).await?;
    let (target, target_type): (Uuid, String) = sqlx::query_as(
        "SELECT destination.id, destination.type FROM registry.env e \
             JOIN registry.target destination ON destination.id=e.target_id \
             WHERE e.org=$1 AND e.env=$2",
    )
    .bind(org.as_str())
    .bind(env)
    .fetch_optional(&mut *tx)
    .await
    .map_err(database_error)?
    .ok_or_else(|| refuse("invalid_input", "target_id"))?;
    if exclusive && target_type == "cloud" {
        return Err(refuse(
            "exclusive_connection_requires_local_target",
            "integration_type",
        ));
    }
    tx.commit().await.map_err(database_error)?;
    Ok(target)
}

pub(crate) async fn versions(
    system: &mut PgConnection,
    integration: &str,
) -> Result<Vec<TypeVersion>, ConnectionError> {
    sqlx::query_as(
        "SELECT version, parameter_schema FROM registry.integration_type_version
         WHERE integration_type=$1 ORDER BY version",
    )
    .bind(integration)
    .fetch_all(system)
    .await
    .map_err(database_error)
}

pub(crate) async fn required_version(
    system: &mut PgConnection,
    caller: PrincipalId,
    operation: &str,
    org: &OrgId,
    env: &EnvName,
    name: &str,
) -> Result<Option<i32>, ConnectionError> {
    let mut transaction = system.begin().await.map_err(database_error)?;
    bind_actor(&mut transaction, caller, operation).await?;
    let version = required_connection_version(&mut transaction, org, env, name).await?;
    transaction.commit().await.map_err(database_error)?;

    Ok(version)
}

/// Read the source generation in the caller's authorized source transaction.
pub(crate) async fn copy_source(
    source: &mut PgConnection,
    name: &str,
) -> Result<Option<CopySource>, ConnectionError> {
    sqlx::query(
        "SELECT c.integration_type,c.auth_type,g.parameters,c.authority FROM platform.connection c
         JOIN platform.connection_generation g ON (g.connection_id,g.generation)=(c.id,c.active_generation)
         WHERE c.name=$1",
    )
    .bind(name)
    .try_map(|row: PgRow| Ok(CopySource {
        integration_type: row.try_get("integration_type")?,
        auth_type: row.try_get("auth_type")?,
        parameters: row.try_get("parameters")?,
        authority: row.try_get("authority")?,
    }))
    .fetch_optional(source)
    .await
    .map_err(database_error)
}

pub(super) fn database_error(source: sqlx::Error) -> ConnectionError {
    ConnectionError::with_source("database_error", "connection", source.into())
}

fn connection_write_error(error: sqlx::Error) -> ConnectionError {
    if error
        .as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
    {
        refuse("resource_in_use", "resource_key")
    } else {
        database_error(error)
    }
}

async fn bind_actor(
    tx: &mut Transaction<'_, Postgres>,
    caller: PrincipalId,
    operation: &str,
) -> Result<(), ConnectionError> {
    wamn_postgres::bind_transaction_identity(tx, &caller, "", "", Some(operation), None)
        .await
        .map_err(database_error)
}

/// Read the environment's version for a named connection.
pub(crate) async fn required_connection_version(
    system: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    env: &wamn_registry::EnvName,
    name: &str,
) -> Result<Option<i32>, ConnectionError> {
    sqlx::query_scalar(
        "SELECT version FROM registry.env_integration WHERE org=$1 AND env=$2 AND name=$3",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(name)
    .fetch_optional(system)
    .await
    .map_err(database_error)
}

/// Run the registry operation for an integration type.
///
/// # Errors
/// Returns an error if the registry operation fails.
pub(crate) async fn configure_integration_type(
    connection: &mut PgConnection,
    org: &OrgId,
    operation: &str,
    request: &Value,
) -> Result<Value, sqlx::Error> {
    sqlx::query_scalar("SELECT registry.configure_integration_type($1,$2,$3)")
        .bind(org.as_str())
        .bind(operation)
        .bind(request)
        .fetch_one(connection)
        .await
}
