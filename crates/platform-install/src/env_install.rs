//! Provision an environment with the platform operator's kubeconfig.

use anyhow::{Context as _, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};
use wamn_digest::Digest;
use wamn_identity_protocol::nats::ENV_USERS;
use wamn_kubernetes::deployment_components::{
    POSTGRES_SETTINGS_CONFIG_MAP, POSTGRES_SETTINGS_KEY, PlatformBackup, PostgresBackupSettings,
    PostgresSettings,
};
use wamn_kubernetes::{Target, env_resources, helm, job};
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_postgres::advisory_lock::wait_env_lock;
use wamn_registry::{EnvName, OrgId, name};

use crate::{
    org::{OrgInputs, Provider, control_image, field, gcp_metadata_destinations, org_values},
    org_install::{
        DEADLINE, ENV_SQL_COMPONENT, ENV_SQL_RESULT_PATH, PLATFORM, env_provision_job,
        env_sql_account, provisioning_inputs, require_oauth_key,
    },
    platform_database::lock_env_login,
    provision_org::{
        APPLY_SECRET, OAUTH_ENCRYPTION_INPUT, OAUTH_SECRET, create_env_worker_login,
        has_applied_projects, record_env,
    },
    provision_system::connect_system_database,
    release_chart::bundle::{self, SelectedChart},
};

/// The ServiceAccount used for environment-wide Jobs.
pub use wamn_registry::name::ENV_WORKER_ACCOUNT as ENV_ACCOUNT;

/// Optional file in the platform SQL Job's mounted ConfigMap.
pub const ENV_DEFAULT_CPU_MILLICORES_FILE: &str = "env-default-cpu-millicores";

/// Hash the data map of the wamn-org-inputs ConfigMap.
pub fn inputs_digest(data: &Value) -> Digest {
    wamn_digest::canonical_json_sha256(data)
}

/// Set or clear the applied bundle and inputs in the caller's provisioning transaction.
///
/// # Errors
/// Returns an error if the environment is missing or the update fails.
pub async fn record_applied_bundle(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: &OrgId,
    env: &EnvName,
    digests: Option<(Digest, Digest)>,
) -> anyhow::Result<()> {
    let (digest, inputs) = digests.unzip();
    sqlx::query_scalar::<_, i32>(
        "UPDATE registry.env SET applied_bundle_digest=$3, applied_inputs_digest=$4
         WHERE org=$1 AND env=$2 RETURNING 1",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(digest.map(|digest| digest.to_string()))
    .bind(inputs.map(|digest| digest.to_string()))
    .fetch_one(&mut **transaction)
    .await
    .with_context(|| format!("record the applied bundle for {org}/{env}"))?;
    Ok(())
}

/// Provision the env mapping, quota, worker login and Kubernetes boundary.
///
/// # Errors
/// Returns an error if SQL refuses the request or installation fails.
/// Retry with the same prod choice to finish a partial installation.
pub async fn create(
    org: &OrgId,
    env: &EnvName,
    prod: bool,
    registry_auth_file: Option<&Path>,
    registry_ca_paths: &[PathBuf],
) -> anyhow::Result<()> {
    let target = Target::developer(PLATFORM).await?;
    let inputs = provisioning_inputs(&target).await?;
    let bundle = select_bundle(&inputs, registry_auth_file, registry_ca_paths).await?;
    create_in(&target, &inputs, &bundle, org, env, prod).await
}

pub(crate) async fn select_bundle(
    inputs: &OrgInputs,
    registry_auth_file: Option<&Path>,
    registry_ca_paths: &[PathBuf],
) -> anyhow::Result<SelectedChart> {
    let chart_reference = field(&inputs.values["data"], "appChart")?;
    bundle::select(
        Path::new(chart_reference),
        registry_auth_file,
        registry_ca_paths,
        None,
    )
    .await
    .context("load the platform's pinned chart bundle")
}

pub(crate) async fn create_in(
    target: &Target,
    inputs: &OrgInputs,
    bundle: &SelectedChart,
    org: &OrgId,
    env: &EnvName,
    prod: bool,
) -> anyhow::Result<()> {
    validate_names(org, env)?;
    let OrgInputs {
        values,
        database,
        api_server,
    } = inputs;
    let inputs = &values["data"];
    let encryption: Value = serde_json::from_str(field(inputs, OAUTH_ENCRYPTION_INPUT)?)
        .context("decode the platform OAuth encryption configuration")?;
    let namespace = name::env_key(org, env);
    if encryption["provider"] == "local" {
        require_oauth_key(target, &namespace, OAUTH_SECRET).await?;
    }
    let mut values = chart_inputs(org, env, inputs, database, api_server)?;
    let chart = bundle.directory().join("platform/env-boundary");
    let image = control_image(inputs)?;
    crate::google::Gcloud::default()
        .environment(inputs, &encryption, org, env)
        .await?;
    let sql_job = env_provision_job(org, env, prod, image, database, EnvSqlStep::Record);
    let EnvSqlResult::Recorded(committed, login) = run_sql_job(target, &sql_job)
        .await
        .with_context(|| format!("provision env {org}/{env} in the platform SQL Job"))?
    else {
        bail!("expected the env record Job result");
    };
    let namespace = namespace.as_str();
    async {
        set_chart_settings(&mut values, &committed, &login)?;
        let values_file =
            tempfile::NamedTempFile::new().context("create a file for env chart values")?;
        serde_json::to_writer(values_file.as_file(), &values).context("write env chart values")?;
        let storage = helm::org_release_namespace(org.as_str());
        let release = boundary_release(env);
        helm::recover_pending(target, &storage, &release, helm::Wait::None).await?;
        // Helm records a pending release before it changes the boundary.
        helm::upgrade(
            target,
            &storage,
            &chart,
            &release,
            &[values_file.path()],
            helm::Wait::None,
            helm::Install::ExistingNamespace,
        )
        .await?;
        crate::org_install::wait_for_trust(target, namespace).await?;
        let worker_job = env_provision_job(
            org,
            env,
            committed.prod,
            image,
            database,
            EnvSqlStep::PublishWorker,
        );
        let EnvSqlResult::WorkerPublished { has_applied_projects } =
            run_sql_job(target, &worker_job).await?
        else {
            bail!("expected the worker login publication Job result");
        };
        if has_applied_projects {
            crate::worker_job::run_env(
                target,
                image,
                org,
                env,
                inputs,
                crate::worker_job::EnvTask::Refresh {
                    inputs_digest: inputs_digest(inputs),
                },
            )
            .await?;
        }
        Ok::<(), anyhow::Error>(())
    }
    .await
    .with_context(|| format!("env {org}/{env} is recorded. Run env create again to continue"))
}

async fn run_sql_job(target: &Target, manifest: &Value) -> anyhow::Result<EnvSqlResult> {
    let result = job::run_with_termination_message(target, manifest, DEADLINE).await?;
    match serde_json::from_str(&result).context("decode the env provisioning result")? {
        EnvSqlResult::Refused(message) => bail!("{message}"),
        result => Ok(result),
    }
}

/// Name the boundary release in the org's Helm storage namespace.
pub fn boundary_release(env: &EnvName) -> String {
    format!("env-boundary-{env}")
}

/// Prepare the environment chart values that come from the platform.
///
/// # Errors
/// Returns an error if the platform inputs lack a valid worker setting.
pub fn chart_inputs(
    org: &OrgId,
    env: &EnvName,
    inputs: &Value,
    database: &wamn_postgres::database::ConnectionConfig,
    api_server: &[Value],
) -> anyhow::Result<Value> {
    let namespace = name::env_key(org, env);
    let provider = Provider::from_inputs(inputs)?;
    let mut values = org_values(inputs, provider, database, org, api_server)?;
    if provider == Provider::Gcp {
        values["networkPolicy"]["gcpMetadata"] = Value::Array(gcp_metadata_destinations().into());
    }
    let base = field(inputs, "base")?.parse()?;
    let apply_host = field(inputs, "applyDatabaseHost")?;
    let transaction_host = field(inputs, "applyTransactionDatabaseHost")?;
    let mut configuration = values["control"]["configuration"].take();
    let worker = configuration
        .as_object_mut()
        .context("missing worker settings")?;
    worker.remove("database");
    worker.remove("push_identity");
    let logs_enabled = worker.remove("log_store").is_some();
    configuration["public_origin"] =
        format!("https://{}", name::management_host(org, &base)).into();
    if inputs.get("objectStore").is_some() {
        configuration["object_store"] = serde_json::from_str(field(inputs, "objectStore")?)
            .context("decode objectStore from wamn-org-inputs")?;
        configuration["object_store"]["logsEnabled"] = logs_enabled.into();
    }
    configuration["apply_transaction_host"] = transaction_host.into();
    configuration["apply_database"] = json!({
        "host": apply_host,
        "port": database.port,
        "database": database.database,
        "credential_root": wamn_postgres::database::DATABASE_DIR,
        "credentials": {"namespace": namespace, "name": APPLY_SECRET},
        "server_ca": {"namespace": namespace, "name": crate::org::SYSTEM_DATABASE_CA},
    });
    let nats_user_secrets: Vec<_> = ENV_USERS
        .into_iter()
        .map(|(purpose, _)| purpose)
        .chain(["cdc"])
        .map(|purpose| name::env_nats_secret(org, env, purpose))
        .collect();
    let postgres = PostgresSettings {
        image: field(inputs, "postgresImage")?.to_owned(),
        backup: inputs
            .get("postgresBackup")
            .map(|_| {
                let backup: PlatformBackup = serde_json::from_str(field(inputs, "postgresBackup")?)
                    .map_err(|_| anyhow::anyhow!("invalid postgres.backup"))?;
                Ok::<_, anyhow::Error>(PostgresBackupSettings {
                    bucket: crate::install::resolve_bucket(
                        &backup,
                        &configuration["object_store"],
                        &namespace,
                    )?,
                    storage: backup.storage,
                })
            })
            .transpose()?,
    };
    Ok(json!({
        "org": org,
        "provider": provider,
        "namespace": namespace,
        "storageNamespace": helm::org_release_namespace(&namespace),
        "platformNamespace": PLATFORM,
        "hostGroup": name::env_host_name(org, env),
        "natsUserSecrets": nats_user_secrets,
        "workerAccount": ENV_ACCOUNT,
        "databaseAccount": name::DATABASE_ACCOUNT,
        "controlAccount": name::control_service_account(org),
        "oauthSecret": OAUTH_SECRET,
        "sqlRole": ENV_SQL_COMPONENT,
        "sqlAccount": env_sql_account(&namespace),
        "workerSettingsName": name::control_settings(org),
        "workerSettings": configuration,
        "postgresSettingsName": POSTGRES_SETTINGS_CONFIG_MAP,
        "postgresSettings": {POSTGRES_SETTINGS_KEY: serde_json::to_string(&postgres)?},
        "poolers": [service_name(apply_host)?, service_name(transaction_host)?],
        "databasePort": database.port,
        "networkPolicy": values["networkPolicy"].take(),
    }))
}

/// Add the values that the environment SQL Job committed.
///
/// # Errors
/// Returns an error if SQL returns a different namespace or the quota cannot be encoded.
pub fn set_chart_settings(
    values: &mut Value,
    settings: &EnvSettings,
    login: &wamn_role::LoginName,
) -> anyhow::Result<()> {
    ensure!(
        values["namespace"] == settings.namespace,
        "SQL Job returned another env namespace"
    );
    values["prod"] = settings.prod.into();
    values["quota"] = serde_json::to_value(&settings.quota)?;
    values["workerSettings"]["apply_database"]["username"] = login.as_str().into();
    Ok(())
}

fn validate_names(org: &OrgId, env: &EnvName) -> anyhow::Result<()> {
    let namespace = name::env_key(org, env);
    let storage = helm::org_release_namespace(&namespace);
    for name in [namespace.as_str(), storage.as_ref()] {
        ensure!(
            name.len() <= name::MAX_NAMESPACE_LEN,
            "namespace {name} exceeds the {}-byte limit",
            name::MAX_NAMESPACE_LEN,
        );
    }
    // Use the shortest project slug. Actual projects check their own names on apply.
    wamn_registry::name::validate_project_env_cdc(org, &"p".parse()?, env).with_context(|| {
        format!("env {org}/{env} leaves no room for a project in the database or CDC names")
    })?;
    Ok(())
}

fn service_name(host: &str) -> anyhow::Result<&str> {
    host.split('.')
        .next()
        .filter(|name| !name.is_empty())
        .context("database host has no service name")
}

/// Read the initial environment CPU request from the platform SQL configuration.
///
/// A missing file leaves the database column default in effect.
///
/// # Errors
/// Returns an error if the file cannot be read or does not contain a positive integer.
pub async fn read_env_default_cpu_millicores(database: &Path) -> anyhow::Result<Option<i64>> {
    let path = database.with_file_name(ENV_DEFAULT_CPU_MILLICORES_FILE);
    let value = match tokio::fs::read_to_string(&path).await {
        Ok(value) => value,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let millicores: i64 = value
        .trim()
        .parse()
        .with_context(|| format!("read CPU millicores from {}", path.display()))?;
    ensure!(
        millicores > 0,
        "CPU millicores must be positive in {}",
        path.display()
    );
    Ok(Some(millicores))
}

/// The two platform SQL Jobs that provision an env.
#[derive(Debug, Clone, Copy)]
pub enum EnvSqlStep {
    /// Record the environment before Helm installs its boundary chart.
    Record,
    /// Complete the worker login and Secret after the boundary chart runs.
    PublishWorker,
}

/// Run one env provisioning step and return its result to the operator.
///
/// The CPU request override applies only when the Job creates the quota row.
pub async fn provision_in_cluster(
    database: &str,
    org: &OrgId,
    env: &EnvName,
    prod: bool,
    default_cpu_millicores: Option<i64>,
    step: EnvSqlStep,
) -> anyhow::Result<()> {
    validate_names(org, env)?;
    let mut connection = connect_system_database(database).await?;
    let result = match step {
        EnvSqlStep::Record => record_env(&mut connection, org, env, prod, default_cpu_millicores)
            .await
            .map(|(login, settings)| EnvSqlResult::Recorded(settings, login)),
        EnvSqlStep::PublishWorker => {
            publish_worker(&mut connection, org, env, prod, default_cpu_millicores).await
                .map(|has_applied_projects| EnvSqlResult::WorkerPublished { has_applied_projects })
        }
    };
    let result = match result {
        Ok(result) => result,
        Err(error) => match error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
        {
            Some(database)
                if matches!(
                    database.constraint(),
                    Some("env_one_prod_per_org" | "env_prod_immutable")
                ) =>
            {
                EnvSqlResult::Refused(database.message().to_owned())
            }
            _ => return Err(error),
        },
    };
    drop(connection);
    tokio::fs::write(ENV_SQL_RESULT_PATH, serde_json::to_vec(&result)?)
        .await
        .context("publish the env provisioning Job result")
}

async fn publish_worker(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    env: &EnvName,
    prod: bool,
    default_cpu_millicores: Option<i64>,
) -> anyhow::Result<bool> {
    let mut api = KubernetesApi::in_cluster()?;
    api.namespace = name::env_key(org, env);
    // The Job closes this session after publication, which releases both locks.
    wait_env_lock(connection, org, env)
        .await
        .with_context(|| format!("lock environment {org}/{env} for worker login publication"))?;
    let login = lock_env_login(connection, org, env).await?;
    let (has_credentials, resource_version) = api
        .secret_key_presence(APPLY_SECRET, &["username", "password"])
        .await
        .context("read the worker Secret keys and resource version")?;
    if worker_login_needs_publication(connection, &login, has_credentials).await? {
        // Leave the password key absent if the Job stops before publication.
        let resource_version =
            env_resources::patch_login_password(&api, APPLY_SECRET, &resource_version, None).await?;
        let worker =
            create_env_worker_login(connection, org, env, prod, default_cpu_millicores).await?;
        env_resources::patch_login_password(
            &api,
            APPLY_SECRET,
            &resource_version,
            Some(&worker.password),
        )
        .await
        .context("publish the worker password. Run env create again to continue")?;
    }
    has_applied_projects(connection, org, env)
        .await
        .context("find applied projects before refreshing the environment")
}

async fn worker_login_needs_publication(
    connection: &mut sqlx::PgConnection,
    login: &wamn_role::LoginName,
    has_credentials: bool,
) -> anyhow::Result<bool> {
    if !has_credentials {
        return Ok(true);
    }
    sqlx::query_scalar("SELECT NOT EXISTS (SELECT FROM pg_roles WHERE rolname=$1 AND rolcanlogin)")
        .bind(login.as_str())
        .fetch_one(connection)
        .await
        .context("find the environment worker login")
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum EnvSqlResult {
    Recorded(EnvSettings, wamn_role::LoginName),
    WorkerPublished { has_applied_projects: bool },
    Refused(String),
}

/// The Namespace and admission settings recorded at env provisioning.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EnvSettings {
    pub(crate) namespace: String,
    pub(crate) prod: bool,
    pub(crate) quota: Quota,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Quota {
    pods: i32,
    jobs: i32,
    persistent_volume_claims: i32,
    secrets: i32,
    config_maps: i32,
    services: i32,
    clusters: i32,
    workload_deployments: i32,
    storage_bytes: i64,
    cpu_millicores: i64,
    memory_request_bytes: i64,
    memory_limit_bytes: i64,
    default_cpu_millicores: i64,
    default_memory_request_bytes: i64,
    default_memory_limit_bytes: i64,
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wamn_postgres::database::{ConnectionConfig, DATABASE_DIR, SecretRef};

    use super::*;

    #[test]
    fn env_names_leave_room_for_helm_and_a_project_database() -> anyhow::Result<()> {
        let org: OrgId = "a".repeat(30).parse()?;
        validate_names(&org, &"b".repeat(9).parse()?)?;
        assert!(validate_names(&org, &"b".repeat(10).parse()?).is_err());
        assert!(validate_names(&org, &"b".repeat(23).parse()?).is_err());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn worker_login_publication_requires_a_missing_login_or_key() -> anyhow::Result<()> {
        let system = wamn_test_infrastructure::database::system().await?;
        let mut admin = system.admin().await?;
        let org = "acme".parse()?;
        let env = "dev".parse()?;

        let login = lock_env_login(&mut admin, &org, &env).await?;
        let mut observer =
            wamn_test_infrastructure::database::observer(&system.postgres, &system.database).await?;
        assert!(worker_login_needs_publication(&mut observer, &login, true).await?);
        create_env_worker_login(&mut admin, &org, &env, false, None).await?;
        assert!(!worker_login_needs_publication(&mut observer, &login, true).await?);
        assert!(worker_login_needs_publication(&mut observer, &login, false).await?);
        Ok(())
    }

    #[test]
    fn env_sql_uses_the_platform_job() -> anyhow::Result<()> {
        let org: OrgId = "acme".parse()?;
        let env = "dev".parse()?;
        let credentials = SecretRef {
            namespace: PLATFORM.into(),
            name: "database-login".into(),
        };
        let database = ConnectionConfig {
            host: "database".into(),
            port: 5432,
            database: "system".into(),
            username: "postgres".parse()?,
            credential_root: DATABASE_DIR.into(),
            server_ca: credentials.clone(),
            credentials,
        };
        let image = "registry.example/control";
        let record_job = env_provision_job(&org, &env, true, image, &database, EnvSqlStep::Record);
        let record_pod = &record_job["spec"]["template"]["spec"];
        assert_eq!(record_job["metadata"]["namespace"], PLATFORM);
        assert_eq!(record_pod["automountServiceAccountToken"], false);
        assert_eq!(record_pod["containers"][0]["args"][0], "provision-env");
        assert!(
            record_pod["containers"][0]["args"]
                .as_array()
                .unwrap()
                .contains(&json!("--prod"))
        );
        let env_job = env_provision_job(
            &org,
            &env,
            true,
            image,
            &database,
            EnvSqlStep::PublishWorker,
        );
        let org_job = crate::org_install::provision_job(&org, image, &database);
        let env_pod = &env_job["spec"]["template"]["spec"];
        let org_pod = &org_job["spec"]["template"]["spec"];
        let env_container = &env_pod["containers"][0];
        let org_container = &org_pod["containers"][0];
        assert_eq!(env_job["metadata"]["namespace"], PLATFORM);
        assert_eq!(env_pod["securityContext"], org_pod["securityContext"]);
        for field in ["image", "securityContext", "resources"] {
            assert_eq!(env_container[field], org_container[field]);
        }
        assert_eq!(env_pod["volumes"][1], org_pod["volumes"][1]);
        assert_eq!(env_container["terminationMessagePath"], ENV_SQL_RESULT_PATH);
        Ok(())
    }
}
