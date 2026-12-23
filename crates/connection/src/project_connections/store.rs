//! PostgreSQL reads of connection facts and generations.

use serde_json::Value;
use sqlx::Row as _;
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::connection_memory::{ConnectionFact, ConnectionStatus};

/// One generation of a connection, apart from its secret.
#[derive(Clone, Debug)]
pub struct ConnectionGeneration {
    pub name: String,
    pub integration_type: wamn_registry::integration_code::IntegrationCode,
    pub auth_type: String,
    pub external_system: Option<String>,
    pub parameters: Value,
}

struct ConnectionGenerationRow {
    name: String,
    integration_type: String,
    auth_type: String,
    external_system: Option<String>,
    parameters: Value,
}

pub(crate) struct ConnectionStore<'a> {
    connection: &'a mut sqlx::PgConnection,
}

impl<'a> ConnectionStore<'a> {
    pub(crate) fn new(connection: &'a mut sqlx::PgConnection) -> Self {
        Self { connection }
    }

    pub(crate) async fn edge_connection(
        &mut self,
        name: &str,
        app: &str,
    ) -> Result<Option<crate::connection_facts::EdgeConnection>, sqlx::Error> {
        let Some(row) = sqlx::query(
            "SELECT c.id, c.integration_type, c.active, c.service_principal_id, c.log_level,
                    EXISTS (SELECT FROM platform.connection_app a
                            WHERE a.connection = c.id AND a.app = $2) AS allowed
             FROM platform.connection c WHERE c.name = $1",
        )
        .bind(name)
        .bind(app)
        .fetch_optional(&mut *self.connection)
        .await?
        else {
            return Ok(None);
        };
        Ok(Some(crate::connection_facts::EdgeConnection {
            id: row.try_get("id")?,
            integration: row.try_get("integration_type")?,
            active: row.try_get("active")?,
            user: row.try_get::<Uuid, _>("service_principal_id")?.into(),
            log_level: row
                .try_get::<&str, _>("log_level")?
                .parse()
                .map_err(|error: &str| sqlx::Error::Decode(error.into()))?,
            allowed: row.try_get("allowed")?,
        }))
    }

    pub(crate) async fn fact(&mut self, id: &Uuid) -> Result<Option<ConnectionFact>, sqlx::Error> {
        let Some(row) = sqlx::query("SELECT c.active_generation,c.active,g.credential_id,c.service_principal_id,c.authority,c.log_level,c.log_payload FROM platform.connection c JOIN platform.connection_generation g ON (g.connection_id,g.generation)=(c.id,c.active_generation) WHERE c.id=$1")
        .bind(id).fetch_optional(&mut *self.connection).await? else { return Ok(None); };
        Ok(Some(ConnectionFact {
            active_generation: row.try_get("active_generation")?,
            log_level: row
                .try_get::<&str, _>("log_level")?
                .parse()
                .map_err(|error: &str| sqlx::Error::Decode(error.into()))?,
            log_payload: row.try_get("log_payload")?,
            status: if row.try_get::<bool, _>("active")? {
                ConnectionStatus::Active
            } else {
                ConnectionStatus::Disabled
            },
            credential_id: row.try_get("credential_id")?,
            authority: row.try_get("authority")?,
            service_principal_id: row.try_get::<Uuid, _>("service_principal_id")?.into(),
        }))
    }

    pub(crate) async fn generation(
        &mut self,
        id: &Uuid,
        generation: i64,
    ) -> Result<Option<ConnectionGeneration>, sqlx::Error> {
        let Some(row)=sqlx::query("SELECT c.name,c.integration_type,c.auth_type,c.external_system_id::text AS external_system,g.parameters FROM platform.connection c JOIN platform.connection_generation g ON g.connection_id=c.id WHERE c.id=$1 AND g.generation=$2").bind(id).bind(generation).fetch_optional(&mut *self.connection).await? else{return Ok(None)};
        let row = ConnectionGenerationRow {
            name: row.try_get("name")?,
            integration_type: row.try_get("integration_type")?,
            auth_type: row.try_get("auth_type")?,
            external_system: row.try_get("external_system")?,
            parameters: row.try_get("parameters")?,
        };
        Ok(Some(ConnectionGeneration {
            name: row.name,
            integration_type: wamn_postgres::decode_text(row.integration_type, "integration_type")?,
            auth_type: row.auth_type,
            external_system: row.external_system,
            parameters: row.parameters,
        }))
    }

    pub(super) async fn env(&mut self) -> Result<BTreeMap<String, Uuid>, sqlx::Error> {
        Ok(sqlx::query_as::<_, (String, Uuid)>(
            "SELECT name,id FROM platform.connection ORDER BY name",
        )
        .fetch_all(&mut *self.connection)
        .await?
        .into_iter()
        .collect())
    }
}
