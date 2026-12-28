//! Server-authorized application Jobs and bounded Kubernetes observations.

use serde_json::{Value, json};
pub(crate) use wamn_env::env::worker::{Operation, Request};
use wamn_identity_protocol::PrincipalId;
use wamn_platform_install::worker_job::worker_job;
use wamn_routes::host_wire::{AppDeployResult, DeclaredRefusal, EnvOperationStatusResult};
use wamn_routes::{HostAttachment, HostOperation, host_operations as routes};

use super::{ControlRoutes, Refusal, invalid_input, parse_route};

type Answer = fn(AppDeployResult) -> serde_json::Result<Value>;

fn release_digest(release: String) -> Result<wamn_digest::Digest, Refusal> {
    release.try_into().map_err(|_| invalid_input("release"))
}

impl ControlRoutes<'_> {
    fn decode_job(
        host_operation: HostOperation,
        payload: &Value,
    ) -> Result<(Request, Option<(Operation, Answer)>), Refusal> {
        Ok(match host_operation {
            HostOperation::AppDeploy => {
                let request = parse_route(&routes::APP_DEPLOY, payload)?;
                (
                    Request {
                        release: Some(release_digest(request.release)?),
                        app: Some(request.app),
                        ..worker_request(request.project, request.env)
                    },
                    Some((Operation::Deploy, |result| {
                        routes::APP_DEPLOY.answer(result)
                    })),
                )
            }
            HostOperation::SchemaApply => {
                let request = parse_route(&routes::SCHEMA_APPLY, payload)?;
                (
                    Request {
                        release: Some(release_digest(request.release)?),
                        app: Some(request.app),
                        ..worker_request(request.project, request.env)
                    },
                    Some((Operation::Apply, |result| {
                        routes::SCHEMA_APPLY.answer(result)
                    })),
                )
            }
            HostOperation::AppRollback => {
                let request = parse_route(&routes::APP_ROLLBACK, payload)?;
                (
                    Request {
                        app: Some(request.app),
                        revision: request.revision,
                        ..worker_request(request.project, request.env)
                    },
                    Some((Operation::Rollback, |result| {
                        routes::APP_ROLLBACK.answer(result)
                    })),
                )
            }
            HostOperation::AppStop => {
                let request = parse_route(&routes::APP_STOP, payload)?;
                (
                    Request {
                        app: Some(request.app),
                        ..worker_request(request.project, request.env)
                    },
                    Some((Operation::Stop, |result| routes::APP_STOP.answer(result))),
                )
            }
            HostOperation::SchemaDiff => {
                let request = parse_route(&routes::SCHEMA_DIFF, payload)?;
                (
                    Request {
                        app: Some(request.app),
                        release: request.release.map(release_digest).transpose()?,
                        ..worker_request(request.project, request.env)
                    },
                    Some((Operation::Diff, |result| routes::SCHEMA_DIFF.answer(result))),
                )
            }
            HostOperation::SchemaReset => {
                let request = parse_route(&routes::SCHEMA_RESET, payload)?;
                (
                    worker_request(request.project, request.env),
                    Some((Operation::Reset, |result| {
                        routes::SCHEMA_RESET.answer(result)
                    })),
                )
            }
            HostOperation::CaptureGapRecover => {
                let request = parse_route(&routes::CAPTURE_GAP_RECOVER, payload)?;
                (
                    worker_request(request.project, request.env),
                    Some((Operation::Recover, |result| {
                        routes::CAPTURE_GAP_RECOVER.answer(result)
                    })),
                )
            }
            HostOperation::CaptureGapClose => {
                let request = parse_route(&routes::CAPTURE_GAP_CLOSE, payload)?;
                (
                    worker_request(request.project, request.env),
                    Some((Operation::Close, |result| {
                        routes::CAPTURE_GAP_CLOSE.answer(result)
                    })),
                )
            }
            HostOperation::OperationStatus => {
                let request = parse_route(&routes::OPERATION_STATUS, payload)?;
                (
                    Request {
                        job: Some(request.job),
                        ..worker_request(request.project, request.env)
                    },
                    None,
                )
            }
            _ => {
                return Err(Refusal::Delivery(
                    wamn_app::native_routes::DeliveryError::SourceNotFound,
                ));
            }
        })
    }

    pub(super) async fn operation_job(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &Value,
        command: Option<&crate::platform_event::Command>,
        started: &mut bool,
        authorization: Result<(), Refusal>,
    ) -> Result<Value, Refusal> {
        let parsed = Self::decode_job(attachment.route.operation, payload);
        if parsed.is_ok() {
            self.begin_command(command, started).await?;
        }
        authorization?;
        let (request, operation) = parsed?;
        wamn_registry::name::validate_project_env(self.org, &request.project, &request.env)
            .map_err(anyhow::Error::from)?;
        let coordinate = wamn_registry::name::project_env_resource_name(
            self.org,
            &request.project,
            &request.env,
        );
        // Repeat authority in the write transaction before contacting Kubernetes.
        let mut writer = self.writer.lock().await?;
        let mut transaction = self
            .begin_in(
                &mut writer,
                attachment,
                caller,
                super::Admission::Envs(&request.project, &request.env, None),
            )
            .await?;
        let triple = wamn_registry::Triple::new(
            self.org.clone(),
            request.env.clone(),
            request.project.clone(),
        );
        if operation.is_some() {
            self.execution
                .require_active_env(&mut transaction, &request.env)
                .await?;
            if wamn_env::registry::configuration::read(&mut transaction, &triple)
                .await
                .map_err(anyhow::Error::from)?
                .is_none()
            {
                return Err(Refusal::from(DeclaredRefusal::EnvNotFound {
                    field: json!("env"),
                }));
            }
        }
        let namespace =
            wamn_env::registry::deployment::namespace(&mut transaction, self.org, &request.env)
                .await
                .map_err(anyhow::Error::from)?
                .ok_or_else(|| {
                    Refusal::from(DeclaredRefusal::EnvNotFound {
                        field: json!("env"),
                    })
                })?;
        transaction.commit().await.map_err(anyhow::Error::from)?;
        drop(writer);

        let mut api = self.execution.handlers.kubernetes.clone();
        api.namespace = namespace;
        let Some((operation, answer)) = operation else {
            let name = request.job.as_deref().ok_or_else(|| invalid_input("job"))?;
            let result = wamn_kubernetes::job::observe(
                &api,
                name,
                &coordinate,
                &Operation::ALL.map(Operation::command),
            )
            .await
            .map_err(super::operation_refusal)?;
            let result: EnvOperationStatusResult =
                serde_json::from_value(result).map_err(anyhow::Error::from)?;
            return Ok(routes::OPERATION_STATUS
                .answer(result)
                .map_err(anyhow::Error::from)?);
        };
        let name = format!("op-{}", uuid::Uuid::new_v4());
        let account = wamn_registry::name::project_operation_account(
            &triple.org,
            &triple.project,
            &triple.env,
        );
        let mut job = worker_job(
            &name,
            &self.execution.handlers.worker,
            &api.namespace,
            &coordinate,
            operation.command(),
            &account,
            self.execution.handlers.registry_token_metadata,
            &self.execution.handlers.worker_tracing,
        );
        let input = json!(wamn_env::env::worker::Task::ProjectOperation { operation, request });
        let result = crate::platform::submit(&api, &mut job, &input, command).await?;
        let result = serde_json::from_value(result).map_err(anyhow::Error::from)?;
        Ok(answer(result).map_err(anyhow::Error::from)?)
    }
}

fn worker_request(project: wamn_registry::ProjectId, env: wamn_registry::EnvName) -> Request {
    Request {
        project,
        env,
        app: None,
        release: None,
        job: None,
        revision: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{ControlRoutes, DeclaredRefusal, HostOperation, Operation, Refusal, worker_job};
    use wamn_kubernetes::job::Worker;
    use wamn_postgres::database::DATABASE_DIR;
    use wamn_registry::Triple;

    #[test]
    fn deploy_refuses_a_malformed_release_as_invalid_input() {
        let payload = serde_json::json!({
            "project":"widgets", "env":"dev", "app":"billing", "release":"bad"
        });
        let Err(Refusal::Declared(error)) =
            ControlRoutes::decode_job(HostOperation::AppDeploy, &payload)
        else {
            panic!("expected a declared refusal");
        };
        assert!(
            matches!(*error, DeclaredRefusal::InvalidInput { field, .. } if field == "release")
        );
    }

    #[test]
    fn operation_job_keeps_work_and_database_staging_writable() -> anyhow::Result<()> {
        let triple = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
        let worker = Worker {
            image: "registry.example/control".into(),
            configuration: "control-settings".into(),
            service_account: "worker".into(),
        };
        let namespace = wamn_registry::name::env_key(&triple.org, &triple.env);
        let account = wamn_registry::name::project_operation_account(
            &triple.org,
            &triple.project,
            &triple.env,
        );
        let job = worker_job(
            "op-test",
            &worker,
            &namespace,
            "billing-dev",
            Operation::Deploy.command(),
            &account,
            false,
            &wamn_platform_install::org::TraceSettings {
                endpoint: "http://collector.example:4317".into(),
                sampler: "always_on".into(),
                sampling_ratio: "1".into(),
            },
        );
        assert_eq!(job["metadata"]["namespace"], namespace);
        let pod = &job["spec"]["template"]["spec"];
        let mounts = pod["containers"][0]["volumeMounts"]
            .as_array()
            .expect("worker mounts");
        let volumes = pod["volumes"].as_array().expect("worker volumes");
        for (path, medium) in [("/work", None), (DATABASE_DIR, Some("Memory"))] {
            let mount = mounts
                .iter()
                .find(|mount| mount["mountPath"] == path)
                .unwrap_or_else(|| panic!("missing {path} mount"));
            assert!(!mount["readOnly"].as_bool().unwrap_or(false), "{path}");
            let volume = volumes
                .iter()
                .find(|volume| volume["name"] == mount["name"])
                .unwrap_or_else(|| panic!("missing {path} volume"));
            assert!(volume["emptyDir"].is_object(), "{path} needs an emptyDir");
            assert_eq!(volume["emptyDir"]["medium"].as_str(), medium, "{path}");
        }
        Ok(())
    }
}
