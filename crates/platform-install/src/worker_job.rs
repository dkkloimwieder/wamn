//! Build operation Jobs and run environment worker Jobs from the CLI.

use std::time::Duration;

use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use wamn_kubernetes::Target;
use wamn_kubernetes::job::{
    self, ENV_OPERATION, JOB_TTL, OPERATION_ANNOTATION, RECOVER_OPERATION, TARGET_ANNOTATION,
    Worker,
};
use wamn_registry::{EnvName, OrgId, name};

use crate::org::{Provider, TraceSettings, trace_settings};

const ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
const SAMPLER: &str = "OTEL_TRACES_SAMPLER";
const SAMPLING_RATIO: &str = "OTEL_TRACES_SAMPLER_ARG";

/// Read the trace settings that control passes to Jobs and environment hosts.
pub fn read_trace_environment() -> anyhow::Result<TraceSettings> {
    let read = |name: &str| {
        let value = std::env::var(name).with_context(|| format!("read {name}"))?;
        ensure!(!value.is_empty(), "{name} is empty");
        Ok(value)
    };
    Ok(TraceSettings {
        endpoint: read(ENDPOINT)?,
        sampler: read(SAMPLER)?,
        sampling_ratio: read(SAMPLING_RATIO)?,
    })
}

fn trace_environment(settings: &TraceSettings) -> [(&str, &str); 6] {
    [
        (ENDPOINT, &settings.endpoint),
        (SAMPLER, &settings.sampler),
        (SAMPLING_RATIO, &settings.sampling_ratio),
        ("OTEL_SERVICE_NAME", "wamn-control"),
        ("OTEL_LOGS_EXPORTER", "none"),
        ("OTEL_METRICS_EXPORTER", "none"),
    ]
}

/// Build an operation Job with the mounted worker inputs.
pub fn worker_job(
    name: &str,
    worker: &Worker,
    namespace: &str,
    coordinate: &str,
    operation: &str,
    account: &str,
    registry_token_metadata: bool,
    tracing: &TraceSettings,
) -> Value {
    let mut job = wamn_kubernetes::job::manifest(
        name,
        &worker.image,
        &["/usr/local/bin/wamn-control"],
        &["worker"],
    );
    job["metadata"]["namespace"] = namespace.into();
    job["metadata"]["annotations"] =
        json!({TARGET_ANNOTATION: coordinate, OPERATION_ANNOTATION: operation});
    job["spec"]["ttlSecondsAfterFinished"] = JOB_TTL.into();
    job["spec"]["template"]["spec"]["serviceAccountName"] = account.into();
    job["spec"]["template"]["spec"]["automountServiceAccountToken"] = true.into();
    job["spec"]["template"]["spec"]["volumes"] = json!([
        {"name":"configuration","configMap":{"name":worker.configuration}},
        {"name":"work","emptyDir":{}}
    ]);
    let container = wamn_kubernetes::job::container(&mut job);
    container["volumeMounts"] = json!([
        {"name":"configuration","mountPath":"/etc/wamn/control","readOnly":true},
        {"name":"work","mountPath":"/work"}
    ]);
    if operation != ENV_OPERATION {
        container["resources"]["limits"]["cpu"] = "2".into();
    }
    if matches!(operation, ENV_OPERATION | RECOVER_OPERATION) {
        wamn_kubernetes::worker_mounts::mount_broker_ca(&mut job);
        wamn_kubernetes::worker_mounts::mount_identity_worker_token(
            &mut job,
            std::path::Path::new(wamn_identity_client::IDENTITY_CA),
            std::path::Path::new(wamn_identity_client::TOKEN_PATH),
            wamn_identity_client::TOKEN_AUDIENCE,
        );
    }
    super::worker_mounts::mount_database_files(&mut job);
    wamn_kubernetes::worker_mounts::mount_registry(&mut job, registry_token_metadata);
    job::environment(&mut job, &trace_environment(tracing));
    job
}

pub(crate) enum EnvTask {
    Refresh { inputs_digest: wamn_digest::Digest },
    Compute { stop: bool },
}

/// Submit an environment Job with the operator's Kubernetes client and wait for its result.
pub(crate) async fn run_env(
    target: &Target,
    image: &str,
    org: &OrgId,
    env: &EnvName,
    inputs: &Value,
    task: EnvTask,
) -> anyhow::Result<()> {
    let provider = Provider::from_inputs(inputs)?;
    let tracing = trace_settings(inputs)?;
    let mut api = target.client.clone();
    api.namespace = name::env_key(org, env);
    let command_id = uuid::Uuid::new_v4();
    let job_name = format!("op-{command_id}");
    let mut manifest = refresh_manifest(&job_name, image, org, &api.namespace, provider, &tracing);
    let request = match task {
        EnvTask::Refresh { inputs_digest } => json!({
            "type":"env.refresh", "env":env, "command_id":command_id,
            "inputs_digest":inputs_digest,
        }),
        EnvTask::Compute { stop } => {
            json!({"type":"env.compute","env":env,"command_id":command_id,"stop":stop})
        }
    }
    .to_string();
    job::submit(&api, &mut manifest, &request).await?;
    if let Err(error) = job::wait_submitted(&api, &job_name, Duration::from_mins(16)).await {
        let status = job::observe(&api, &job_name, &api.namespace, &[ENV_OPERATION]).await;
        if let Ok(status) = status
            && let Some(log) = status["log"].as_str().filter(|log| !log.is_empty())
        {
            return Err(error.context(log.to_owned()));
        }
        return Err(error);
    }
    Ok(())
}

fn refresh_manifest(
    job_name: &str,
    image: &str,
    org: &OrgId,
    namespace: &str,
    provider: Provider,
    tracing: &TraceSettings,
) -> Value {
    let worker = Worker {
        image: image.to_owned(),
        configuration: name::control_settings(org),
        service_account: name::ENV_WORKER_ACCOUNT.to_owned(),
    };
    worker_job(
        job_name,
        &worker,
        namespace,
        namespace,
        ENV_OPERATION,
        &worker.service_account,
        provider.registry_token_metadata(),
        tracing,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_mounts_the_registry_credentials_for_the_provider() -> anyhow::Result<()> {
        let org = "acme".parse()?;
        let namespace = name::env_key(&org, &"dev".parse()?);
        let tracing = TraceSettings {
            endpoint: "http://collector.example:4317".into(),
            sampler: "always_on".into(),
            sampling_ratio: "1".into(),
        };
        for (provider, config_map, secret) in [
            (Provider::Gcp, Some("wamn-registry-helper"), None),
            (Provider::Kind, None, Some(name::REGISTRY_PULL)),
        ] {
            let manifest = refresh_manifest(
                "op-test",
                "registry.example/control",
                &org,
                &namespace,
                provider,
                &tracing,
            );
            let pod = &manifest["spec"]["template"]["spec"];
            let mount = pod["containers"][0]["volumeMounts"]
                .as_array()
                .expect("worker mounts")
                .iter()
                .find(|mount| mount["mountPath"] == "/credentials/registry")
                .expect("registry mount");
            let volume = pod["volumes"]
                .as_array()
                .expect("worker volumes")
                .iter()
                .find(|volume| volume["name"] == mount["name"])
                .expect("registry volume");
            assert_eq!(
                volume["configMap"]["name"].as_str(),
                config_map,
                "{provider:?}"
            );
            assert_eq!(
                volume["secret"]["secretName"].as_str(),
                secret,
                "{provider:?}"
            );
        }
        Ok(())
    }
}
