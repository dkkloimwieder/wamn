//! Read-only candidate testing under the connection writer's authority.

use serde_json::{Value, json};
use std::time::Duration;
use wamn_connection::administration::validates;
use wamn_identity_protocol::PrincipalId;
use wamn_routes::HostAttachment;
use wamn_routes::host_wire::ConnectionTest;
use wamn_routes::host_wire::DeclaredRefusal;

use crate::connections::{
    administration,
    credentials::KubernetesStore,
    project::{Administration, required_connection_version},
};

use super::{ControlRoutes, ProjectTarget, Refusal, integration::connection_refusal, parse};

impl ControlRoutes<'_> {
    pub(super) async fn connection_test(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &str,
    ) -> Result<Value, Refusal> {
        match tokio::time::timeout(
            Duration::from_secs(10),
            self.connection_test_in(attachment, caller, payload),
        )
        .await
        {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error @ Refusal::Delivery(_))) => Err(error),
            Ok(Err(Refusal::Declared(error))) => {
                if matches!(*error, DeclaredRefusal::ConnectionInactive { .. }) {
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
        payload: &str,
    ) -> Result<Value, Refusal> {
        let invalid = |field| {
            Refusal::from(DeclaredRefusal::InvalidInput {
                field: json!(field),
            })
        };
        let mut request: Value = serde_json::from_str(payload).map_err(|_| invalid("value"))?;
        administration::validate_request("connection.test", &request)
            .map_err(connection_refusal)?;
        let credential = request
            .as_object_mut()
            .unwrap()
            .remove("credential")
            .filter(|value| !value.is_null());
        let project: wamn_registry::ProjectId = request["project"]
            .as_str()
            .unwrap()
            .parse()
            .map_err(|_| invalid("project"))?;
        let target: ProjectTarget = parse(payload)?;
        let env = target
            .env
            .as_ref()
            .expect("connection request requires an environment");
        let (context, facts) = {
            let mut writer = self.writer.lock().await?;
            let mut authorized = self
                .begin_in(&mut writer, attachment, caller, Some(&project))
                .await?;
            let pin = required_connection_version(
                &mut authorized,
                self.org,
                env,
                request["name"].as_str().expect("validated name"),
            )
            .await
            .map_err(connection_refusal)?;
            authorized.commit().await.map_err(anyhow::Error::from)?;
            let login = self.login(&project, env).await?;
            let mut client = wamn_postgres::connect(login).await?;
            let mut facts = administration::read_system_facts(
                &mut writer,
                &mut client,
                *caller,
                self.org,
                env,
                "connection.test",
                &request,
            )
            .await
            .map_err(connection_refusal)?;
            facts.required_version = pin;
            let mut transaction =
                wamn_identity::identity::transaction::read_connection(&mut client, caller)
                    .await
                    .map_err(anyhow::Error::from)?;
            let mut database = Administration::new(&mut transaction);
            let administration::Outcome::Test(context) =
                administration::configure(&mut database, &facts, "connection.test", &request)
                    .await
                    .map_err(connection_refusal)?
            else {
                unreachable!("connection.test always returns health context");
            };
            transaction.rollback().await.map_err(anyhow::Error::from)?;
            (context, facts)
        };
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
            &request["parameters"],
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
        let requested = request["version"]
            .as_i64()
            .and_then(|version| i32::try_from(version).ok());
        if let Some(pin) = pin.filter(|pin| requested.is_some_and(|requested| requested != *pin)) {
            administration::validate_version_parameters(
                &request["parameters"],
                &version(pin)?.parameter_schema,
            )
            .map_err(connection_refusal)?;
        }
        let selected = requested
            .or(pin)
            .or_else(|| versions.last().map(|version| version.version))
            .ok_or_else(|| invalid("version"))?;
        administration::validate_version_parameters(
            &request["parameters"],
            &version(selected)?.parameter_schema,
        )
        .map_err(connection_refusal)?;
        let auth = &context.auth_type;
        let credential = match credential {
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| invalid("credential"))?
                    .to_owned(),
            ),
            None => match context.credential() {
                Some((reference, version)) => {
                    let namespace = self.logins.namespace(env).await?;
                    let bytes = KubernetesStore::in_namespace(&namespace)
                        .read(reference, version)
                        .await
                        .map_err(|_| invalid("credential"))?;
                    Some(String::from_utf8(bytes).map_err(|_| invalid("credential"))?)
                }
                None => None,
            },
        };
        if let Some(value) = &credential {
            let value: Value = serde_json::from_str(value).map_err(|_| invalid("credential"))?;
            if auth == "none" || !validates(&value, &metadata.credential_schema) {
                return Err(invalid("credential"));
            }
        } else if auth != "none" {
            return Err(invalid("credential"));
        }
        let integration_type = context
            .integration_type
            .parse::<wamn_registry::integration_code::IntegrationCode>()
            .map_err(|_| invalid("integration_type"))?;
        let parameters = &request["parameters"];
        let credential = credential.as_deref();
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
    Ok(serde_json::to_value(ConnectionTest {
        ok: result.is_ok(),
        error: result.err(),
    })
    .map_err(anyhow::Error::from)?)
}
