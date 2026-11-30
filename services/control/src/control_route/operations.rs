//! Server-authorized application Jobs and bounded Kubernetes observations.

use anyhow::Context as _;
use serde::Deserialize as _;
use serde_json::{Value, json};
pub(crate) use wamn_env::env::worker::{Operation, Request};
use wamn_identity_protocol::PrincipalId;
use wamn_routes::HostAttachment;
use wamn_routes::host_wire::DeclaredRefusal;

use super::{ControlRoutes, Refusal};

use crate::platform::worker_job;

fn invalid(field: &'static str) -> Refusal {
    Refusal::from(DeclaredRefusal::InvalidInput {
        field: json!(field),
    })
}

impl ControlRoutes<'_> {
    pub(super) async fn operation_job(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &Value,
        command: Option<&crate::platform_event::Command>,
    ) -> Result<Value, Refusal> {
        let request = Request::deserialize(payload).map_err(|_| invalid("value"))?;
        wamn_registry::name::validate_project_env(self.org, &request.project, &request.env)
            .map_err(anyhow::Error::from)?;
        let coordinate = wamn_registry::name::project_env_resource_name(
            self.org,
            &request.project,
            &request.env,
        );
        let operation = if attachment.route.operation == "operation.status" {
            None
        } else {
            let operation = Operation::parse(attachment.route.operation)
                .context("unknown operation Job route")?;
            validate(operation, &request)?;
            Some(operation)
        };
        // Repeat authority in the write transaction before contacting Kubernetes.
        let mut writer = self.writer.lock().await?;
        let mut transaction = self
            .begin_in(&mut writer, attachment, caller, Some(&request.project))
            .await?;
        let triple = wamn_registry::Triple::new(
            self.org.clone(),
            request.env.clone(),
            request.project.clone(),
        );
        if operation.is_some()
            && wamn_env::registry::configuration::read(&mut transaction, &triple)
                .await
                .map_err(anyhow::Error::from)?
                .is_none()
        {
            return Err(Refusal::from(DeclaredRefusal::EnvNotFound {
                field: json!("env"),
            }));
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

        let mut api = self.execution.handlers.operation_jobs.clone();
        api.namespace = namespace;
        let Some(operation) = operation else {
            if request.app.is_some() || request.release.is_some() || request.revision.is_some() {
                return Err(invalid("value"));
            }
            let name = request.job.as_deref().ok_or_else(|| invalid("job"))?;
            return wamn_kubernetes::job::observe(
                &api,
                name,
                &coordinate,
                &Operation::ALL.map(Operation::command),
            )
            .await
            .map_err(super::operation_refusal);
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
        );
        let input = json!(wamn_env::env::worker::Task::ProjectOperation { operation, request });
        crate::platform::submit(&api, &mut job, &input, command)
            .await
            .map_err(Refusal::from)
    }
}

fn validate(operation: Operation, request: &Request) -> Result<(), Refusal> {
    if request.job.is_some() {
        return Err(invalid("job"));
    }
    if request.revision.is_some() && !matches!(operation, Operation::Rollback) {
        return Err(invalid("revision"));
    }
    if request.release.is_some() && matches!(operation, Operation::Rollback) {
        return Err(invalid("release"));
    }
    match operation {
        Operation::Deploy | Operation::Apply if request.release.is_none() => {
            return Err(invalid("release"));
        }
        Operation::Deploy
        | Operation::Rollback
        | Operation::Stop
        | Operation::Apply
        | Operation::Diff
            if request.app.is_none() =>
        {
            return Err(invalid("app"));
        }
        Operation::Reset | Operation::Recover | Operation::Close
            if request.app.is_some() || request.release.is_some() =>
        {
            return Err(invalid("app"));
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Operation, worker_job};
    use wamn_kubernetes::job::Worker;
    use wamn_postgres::database::DATABASE_DIR;
    use wamn_registry::Triple;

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

    #[test]
    fn project_operation_jobs_keep_their_cpu_limit() -> anyhow::Result<()> {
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
        );
        let containers = job["spec"]["template"]["spec"]["containers"]
            .as_array()
            .expect("project Job containers");
        assert!(!containers.is_empty());
        for container in containers {
            assert_eq!(container["resources"]["limits"]["cpu"], "2");
        }
        Ok(())
    }
}
