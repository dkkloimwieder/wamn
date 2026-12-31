//! Read-only candidate testing under the connection writer's authority.

use serde_json::{Value, json};
use std::time::Duration;
use wamn_connection::connection_credentials::read_encrypted_credential;
use wamn_identity_protocol::PrincipalId;
use wamn_routes::host_wire::DeclaredRefusal;
use wamn_routes::host_wire::{ConnectionTest, ConnectionTestRequest};
use wamn_routes::{HostAttachment, HostOperation, host_operations as routes};

use crate::connections::{
    administration::{self, ConnectionLookup},
    project::{Administration, required_connection_version},
};

use super::{ControlRoutes, Refusal, integration::connection_refusal, parse_route};

impl ControlRoutes<'_> {
    pub(super) async fn connection_test(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: Value,
    ) -> Result<Value, Refusal> {
        let request = parse_route(&routes::CONNECTION_TEST, payload)?;
        match tokio::time::timeout(
            Duration::from_secs(10),
            self.connection_test_in(attachment, caller, request),
        )
        .await
        {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error @ Refusal::Delivery(_))) => Err(error),
            Ok(Err(Refusal::Declared(error))) => {
                if matches!(
                    *error,
                    DeclaredRefusal::ConnectionInactive { .. }
                        | DeclaredRefusal::InvalidInput {
                            message: Some(_),
                            ..
                        }
                ) {
                    return Err(Refusal::Declared(error));
                }
                let error = serde_json::to_value(error).map_err(anyhow::Error::from)?;
                let code = error["code"].as_str().unwrap_or("invalid_input");
                let field = error["detail"]["field"].as_str().unwrap_or("value");
                test_outcome(Err(format!("{code}: {field}")))
            }
            Ok(Err(Refusal::Failed(_))) => {
                test_outcome(Err("connection health unavailable".into()))
            }
            Err(_) => test_outcome(Err("connection health timed out".into())),
        }
    }

    async fn connection_test_in(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        request: ConnectionTestRequest,
    ) -> Result<Value, Refusal> {
        let invalid = |field| {
            Refusal::from(DeclaredRefusal::InvalidInput {
                field: json!(field),
                message: None,
            })
        };
        administration::validate_test_request(&request)?;
        let project = request.project;
        let env = request.env;
        let operation = HostOperation::ConnectionTest;
        let (mut client, context, facts) = {
            let mut writer = self.writer.lock().await?;
            let mut authorized = self
                .begin_in(
                    &mut writer,
                    attachment,
                    caller,
                    super::Admission::Envs(&project, &env, None),
                )
                .await?;
            let pin = required_connection_version(&mut authorized, self.org, &env, &request.name)
                .await
                .map_err(connection_refusal)?;
            authorized.commit().await.map_err(anyhow::Error::from)?;
            drop(writer);
            let login = self.login(&project, &env).await?;
            let mut client = wamn_postgres::connect(login).await?;
            let mut facts = administration::read_system_facts(
                self.control,
                &mut client,
                *caller,
                self.org,
                &env,
                operation,
                ConnectionLookup {
                    name: Some(&request.name),
                    creation_types: None,
                },
            )
            .await
            .map_err(connection_refusal)?;
            facts.required_version = pin;
            let mut transaction =
                wamn_identity::identity::transaction::read_connection(&mut client, caller)
                    .await
                    .map_err(anyhow::Error::from)?;
            let mut database = Administration::new(&mut transaction);
            let administration::Outcome::Test(context) = administration::configure(
                &mut database,
                &facts,
                operation,
                Some(&request.name),
                None,
            )
            .await
            .map_err(connection_refusal)?
            else {
                unreachable!("connection.test always returns health context");
            };
            transaction.rollback().await.map_err(anyhow::Error::from)?;
            (client, context, facts)
        };
        if context.integration_type == "http"
            && let Err(error) = wamn_http::check_health_authentication(&context.auth_type)
        {
            return test_outcome(Err(error.to_string()));
        }
        let pin = facts.required_version;
        let integration = facts.integration.expect("test reads its integration facts");
        let metadata = integration
            .metadata
            .ok_or(sqlx::Error::RowNotFound)
            .map_err(anyhow::Error::from)?;
        if matches!(metadata.runtime_type.as_str(), "wasm" | "native") {
            return test_outcome(Err(
                "integration health unavailable outside an application workload".into(),
            ));
        }
        let versions = &integration.versions;
        if versions.is_empty() {
            return Err(invalid("version"));
        }
        let schemas: Vec<_> = versions
            .iter()
            .map(|version| &version.parameter_schema)
            .collect();
        administration::validate_connection_parameters(
            &request.parameters,
            Some(&context.parameters),
            &schemas,
            &metadata.auth_schema,
        )
        .map_err(connection_refusal)?;
        let version = |wanted| {
            versions
                .iter()
                .find(|version| version.version == wanted)
                .ok_or_else(|| invalid("version"))
        };
        let requested = request.version;
        if let Some(pin) = pin.filter(|pin| requested.is_some_and(|requested| requested != *pin)) {
            administration::validate_version_parameters(
                &request.parameters,
                &version(pin)?.parameter_schema,
            )
            .map_err(connection_refusal)?;
        }
        let selected = requested
            .or(pin)
            .or_else(|| versions.last().map(|version| version.version))
            .ok_or_else(|| invalid("version"))?;
        administration::validate_version_parameters(
            &request.parameters,
            &version(selected)?.parameter_schema,
        )
        .map_err(connection_refusal)?;
        let auth = &context.auth_type;
        let encrypted = if request.credential.is_none()
            && let Some(id) = context.credential_id
        {
            let value = read_encrypted_credential(&mut client, id)
                .await
                .map_err(|_| invalid("credential"))?
                .ok_or_else(|| invalid("credential"))?;
            Some((id, value))
        } else {
            None
        };
        drop(client);
        let saved;
        let credential = if let Some((id, encrypted)) = encrypted {
            let envelope = self
                .credential_envelope(&env)
                .await
                .map_err(|_| invalid("credential"))?;
            saved = super::oauth_authorization::decrypt_saved_credential(
                &env, &envelope, id, &encrypted,
            )
            .await
            .map_err(|_| invalid("credential"))?;
            Some(saved.expose())
        } else {
            request.credential.as_deref()
        };
        administration::validate_credential(
            credential,
            None,
            (&context.integration_type, auth),
            &request.parameters,
            metadata.credential_schema.as_ref(),
        )
        .map_err(connection_refusal)?;
        let integration_type = context
            .integration_type
            .parse::<wamn_registry::integration_code::IntegrationCode>()
            .map_err(|_| invalid("integration_type"))?;
        let parameters = &request.parameters;
        let result = self
            .connection_health
            .probe(
                &integration_type,
                &metadata.runtime_type,
                parameters,
                auth,
                credential,
            )
            .await;
        test_outcome(result)
    }
}

fn test_outcome(result: Result<(), String>) -> Result<Value, Refusal> {
    Ok(routes::CONNECTION_TEST
        .answer(ConnectionTest {
            ok: result.is_ok(),
            error: result.err(),
        })
        .map_err(anyhow::Error::from)?)
}
