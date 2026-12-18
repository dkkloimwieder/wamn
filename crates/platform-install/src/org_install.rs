//! Kubernetes operations for installing an org.

use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeSet, net::IpAddr, path::PathBuf, time::Duration};
use wamn_kubernetes::{Target, helm, job, org_resources};
use wamn_kubernetes_client::client::{ready, resource, wait_named};
use wamn_postgres::database::ConnectionConfig;
use wamn_registry::{EnvName, OrgId, name};

use crate::{
    env_install::EnvSqlStep,
    org::{OrgInputs, SYSTEM_DATABASE_CA, control_image, field},
    provision_org::{
        CONTROL_AUDIENCE, INVITATION_ACCOUNT, OAUTH_STATE_SECRET, OrgActivity, SQL_ACCOUNT,
    },
};

pub(crate) const PLATFORM: &str = "platform";
const ORG_INPUTS: &str = "wamn-org-inputs";
/// The release that owns the org namespace.
pub const ORG_RELEASE: &str = "wamn-org";
/// The ConfigMap that supplies the system SQL Job configuration.
pub(crate) const SYSTEM_SQL_CONFIG: &str = "wamn-system-sql";
pub(crate) const PROVISION_JOB: &str = "wamn-provision-org";
/// Path to the mounted system database configuration.
pub const SQL_CONFIG_PATH: &str = "/etc/wamn/system-sql/database.json";
pub(crate) const DEADLINE: Duration = Duration::from_secs(300);

/// The org chart and the cluster selected by the administrator.
#[derive(Debug)]
pub struct OrgInstaller {
    chart: PathBuf,
    target: Target,
}

impl OrgInstaller {
    /// Stop compute before closing admission, or restore it after opening admission.
    ///
    /// # Errors
    /// Returns an error if the cluster inputs cannot be read or the Job fails.
    pub async fn set_activity(org: &OrgId, activity: OrgActivity) -> anyhow::Result<()> {
        let target = Target::developer(PLATFORM).await?;
        let (inputs, config) = tokio::try_join!(
            org_resources::config_map(&target, PLATFORM, ORG_INPUTS),
            org_resources::config_map(&target, PLATFORM, SYSTEM_SQL_CONFIG),
        )?;
        let image = control_image(&inputs["data"])?;
        let database = serde_json::from_str(field(&config["data"], "database.json")?)
            .context("decode the platform SQL Job connection")?;
        let stop = matches!(activity, OrgActivity::Inactive);
        let verb = if stop {
            "deactivate-org"
        } else {
            "activate-org"
        };
        let manifest = sql_job(org, image, &database, verb);
        let set_flag =
            || job::run_exclusive(&target, &manifest, DEADLINE + Duration::from_secs(30));
        if !stop {
            set_flag().await?;
        }

        let mut envs = BTreeSet::new();
        let mut listing = crate::rollout::compute_envs(
            &target,
            image,
            &database,
            org,
            stop.then_some(true),
            &mut envs,
        )
        .await;
        let mut failed = BTreeSet::new();
        for env in &envs {
            if let Err(error) = crate::worker_job::run_env(
                &target,
                image,
                org,
                env,
                &inputs["data"],
                crate::worker_job::EnvTask::Compute { stop },
            )
            .await
            {
                eprintln!("Compute Job for {org}/{env} failed: {error:#}");
                failed.insert(env.to_string());
            }
        }
        if stop {
            // A failed listing or stop must never leave admission open.
            set_flag().await?;
            // Include late deployments and repeat the inspection even if admission was already closed.
            let inspection = crate::rollout::compute_envs(
                &target,
                image,
                &database,
                org,
                Some(false),
                &mut envs,
            )
            .await;
            listing = listing.and(inspection);
            for env in &envs {
                if let Err(error) = target.require_compute_stopped(org, env).await {
                    eprintln!("Compute shutdown for {org}/{env} failed: {error:#}");
                    failed.insert(env.to_string());
                }
            }
        }
        if failed.is_empty() && listing.is_ok() {
            return Ok(());
        }
        let incomplete = if listing.is_err() {
            " The environment list is incomplete."
        } else {
            ""
        };
        let failures = failed.into_iter().collect::<Vec<_>>().join(", ");
        let problem = if failures.is_empty() {
            String::new()
        } else if stop {
            format!(" Compute still runs or failed to stop in these environments: {failures}.")
        } else {
            format!(" Compute restoration failed in these environments: {failures}.")
        };
        let message = if stop {
            format!(
                "Org {org} is inactive.{incomplete}{problem} Run `wamn org activate {org}`, correct the environments, then deactivate again."
            )
        } else {
            format!("Org {org} is active.{incomplete}{problem}")
        };
        match listing {
            Err(error) => Err(error.context(message)),
            Ok(()) => anyhow::bail!(message),
        }
    }

    pub(crate) fn from_bundle(
        target: Target,
        bundle: &crate::release_chart::bundle::SelectedChart,
    ) -> Self {
        Self {
            chart: bundle.directory().join("platform/org"),
            target,
        }
    }

    pub(crate) async fn require_oauth_state_key(&self, org: &OrgId) -> anyhow::Result<()> {
        require_oauth_key(&self.target, org.as_str(), OAUTH_STATE_SECRET).await
    }

    pub(crate) async fn install_release(
        &self,
        org: &OrgId,
        inputs: &Value,
        values: &mut Value,
    ) -> anyhow::Result<()> {
        if inputs.get("objectStore").is_some()
            && let Some(store) = log_store(&self.target).await?
        {
            crate::org::configure_log_store(values, inputs, &store)?;
        }
        let storage = helm::org_release_namespace(org.as_str());
        if org_resources::namespace_exists(&self.target, &storage).await? {
            helm::recover_pending(&self.target, &storage, ORG_RELEASE, helm::Wait::None).await?;
        }
        self.upgrade_release(&storage, values).await
    }

    async fn upgrade_release(&self, storage: &str, values: &Value) -> anyhow::Result<()> {
        let values_file =
            tempfile::NamedTempFile::new().context("create a file for public org values")?;
        serde_json::to_writer(values_file.as_file(), values).context("write public org values")?;

        helm::upgrade(
            &self.target,
            storage,
            &self.chart,
            ORG_RELEASE,
            &[values_file.path()],
            helm::Wait::None,
            helm::Install::CreateNamespace,
        )
        .await
    }

    pub(crate) async fn provision_logins(
        &self,
        org: &OrgId,
        image: &str,
        database: &ConnectionConfig,
    ) -> anyhow::Result<String> {
        job::run_exclusive(
            &self.target,
            &provision_job(org, image, database),
            DEADLINE + Duration::from_secs(30),
        )
        .await
    }

    pub(crate) async fn wait_for_trust(&self, org: &OrgId) -> anyhow::Result<()> {
        wait_for_trust(&self.target, org.as_str()).await
    }

    pub(crate) async fn wait_for_public_certificate(&self, org: &OrgId) -> anyhow::Result<()> {
        let certificates = resource(
            self.target.client.client(),
            "hosts",
            "cert-manager.io",
            "v1",
            "Certificate",
            "certificates",
        );
        wait_named(
            &certificates,
            &name::control_resource(org),
            DEADLINE,
            |certificate| Ok(certificate.filter(ready).map(drop)),
        )
        .await
    }

    pub(crate) async fn reload_control(
        &self,
        org: &OrgId,
        values: &Value,
        sql_job_uid: &str,
    ) -> anyhow::Result<()> {
        // Control reads the mounted login at startup.
        let mut values = values.clone();
        values["control"]["credentialJobUid"] = sql_job_uid.into();
        let storage = helm::org_release_namespace(org.as_str());
        self.upgrade_release(&storage, &values).await?;
        org_resources::wait_control_rollout(&self.target, org, sql_job_uid, DEADLINE).await
    }

    pub(crate) async fn invite_owner(
        &self,
        org: &OrgId,
        image: &str,
        owner: &str,
    ) -> anyhow::Result<()> {
        job::run(
            &self.target,
            org.as_str(),
            &invitation_job(org, image, owner),
            DEADLINE + Duration::from_secs(30),
            || format!("start invitation Job in {org}"),
        )
        .await?;
        Ok(())
    }
}

/// Read the collector's public settings only when the platform enables logs.
/// Disabling collection leaves the previous collector release in place.
pub async fn log_store(target: &Target) -> anyhow::Result<Option<Value>> {
    let output = helm::run(&[
        "--kube-context".as_ref(),
        target.context.as_ref(),
        "--namespace".as_ref(),
        PLATFORM.as_ref(),
        "get".as_ref(),
        "values".as_ref(),
        crate::platform_install::PLATFORM_RELEASE.as_ref(),
        "--output".as_ref(),
        "json".as_ref(),
    ])
    .await?;
    let values: Value =
        serde_json::from_slice(&output).context("decode platform release values")?;
    if !crate::install::logs_enabled(&values)? {
        return Ok(None);
    }
    let mut environment =
        org_resources::config_map(target, crate::install::LOGS, "wamn-logs-environment").await?;
    Ok(Some(environment["data"].take()))
}

pub(crate) async fn provisioning_inputs(target: &Target) -> anyhow::Result<OrgInputs> {
    let (inputs, database_config, api_server) = tokio::try_join!(
        org_resources::config_map(target, PLATFORM, ORG_INPUTS),
        org_resources::config_map(target, PLATFORM, SYSTEM_SQL_CONFIG),
        async { api_destinations(org_resources::api_addresses(target.client.client()).await?) },
    )?;
    let database: ConnectionConfig =
        serde_json::from_str(field(&database_config["data"], "database.json")?)
            .context("decode the platform SQL Job connection")?;
    Ok(OrgInputs {
        values: inputs,
        database,
        api_server,
    })
}

pub(crate) async fn wait_for_trust(target: &Target, namespace: &str) -> anyhow::Result<()> {
    tokio::try_join!(
        org_resources::wait_for_public_root(target, namespace, "identity-ca", DEADLINE),
        org_resources::wait_for_public_root(target, namespace, "nats-ca", DEADLINE),
        org_resources::wait_for_public_root(target, namespace, SYSTEM_DATABASE_CA, DEADLINE),
    )?;
    Ok(())
}

/// Build NetworkPolicy destinations from the Kubernetes API addresses.
pub fn api_destinations(destinations: BTreeSet<(IpAddr, i32)>) -> anyhow::Result<Vec<Value>> {
    ensure!(
        !destinations.is_empty(),
        "no Kubernetes API address for NetworkPolicy"
    );
    Ok(destinations
        .into_iter()
        .map(|(ip, port)| {
            let mask = if ip.is_ipv4() { 32 } else { 128 };
            json!({"cidr": format!("{ip}/{mask}"), "port": port})
        })
        .collect())
}

/// Build the platform Job that provisions an org's database logins.
pub fn provision_job(org: &OrgId, image: &str, database: &ConnectionConfig) -> Value {
    let mut sql = sql_job(org, image, database, "provision-org");
    sql["spec"]["template"]["spec"]["automountServiceAccountToken"] = true.into();
    sql
}

pub(crate) const ENV_SQL_COMPONENT: &str = "wamn-env-sql";
pub(crate) const ENV_SQL_RESULT_PATH: &str = "/dev/termination-log";

pub(crate) fn env_sql_account(namespace: &str) -> String {
    format!("{ENV_SQL_COMPONENT}-{namespace}")
}

/// Build one of the platform Jobs that provision an env.
pub fn env_provision_job(
    org: &OrgId,
    env: &EnvName,
    prod: bool,
    image: &str,
    database: &ConnectionConfig,
    step: EnvSqlStep,
) -> Value {
    let verb = match step {
        EnvSqlStep::Record => "provision-env",
        EnvSqlStep::PublishWorker => "provision-env-worker",
    };
    let mut args = vec![verb, org.as_str(), env.as_str()];
    if prod {
        args.push("--prod");
    }
    let account = match step {
        EnvSqlStep::Record => None,
        EnvSqlStep::PublishWorker => Some(env_sql_account(&name::env_key(org, env))),
    };
    platform_sql_result_job(
        ENV_SQL_COMPONENT,
        image,
        database,
        &args,
        account.as_deref(),
    )
}

pub(crate) fn platform_sql_result_job(
    component: &str,
    image: &str,
    database: &ConnectionConfig,
    args: &[&str],
    account: Option<&str>,
) -> Value {
    let mut job = platform_sql_job(component, image, database, args);
    job["metadata"]["namespace"] = PLATFORM.into();
    let spec = &mut job["spec"]["template"]["spec"];
    spec["serviceAccountName"] = account.unwrap_or("default").into();
    spec["containers"][0]["terminationMessagePath"] = ENV_SQL_RESULT_PATH.into();
    spec["automountServiceAccountToken"] = account.is_some().into();
    job
}

fn sql_job(org: &OrgId, image: &str, database: &ConnectionConfig, verb: &str) -> Value {
    let mut job = platform_sql_job(SQL_ACCOUNT, image, database, &[verb, org.as_str()]);
    job["metadata"] = json!({"name": PROVISION_JOB});
    job
}

pub(crate) fn platform_sql_job(
    component: &str,
    image: &str,
    database: &ConnectionConfig,
    args: &[&str],
) -> Value {
    let login = &database.credentials.name;
    let mut sql = org_job(component, image, args);
    let spec = &mut sql["spec"]["template"]["spec"];
    spec["volumes"] = json!([
        {"name": "configuration", "configMap": {"name": SYSTEM_SQL_CONFIG}},
        {"name": "database", "projected": {"defaultMode": 256, "sources": [
            {"secret": {"name": login, "items": [
                {"key": "tls.crt", "path": format!("{login}/tls.crt")},
                {"key": "tls.key", "path": format!("{login}/tls.key")},
            ]}},
            {"secret": {"name": database.server_ca.name, "items": [
                {"key": "ca.crt", "path": format!("{login}/ca.crt")},
            ]}},
        ]}},
    ]);
    spec["containers"][0]["volumeMounts"] = json!([
        {"name": "configuration", "mountPath": "/etc/wamn/system-sql", "readOnly": true},
        {"name": "database", "mountPath": database.credential_root, "readOnly": true},
    ]);
    sql
}

/// Build the org Job that sends the first owner's invitation.
pub fn invitation_job(org: &OrgId, image: &str, owner: &str) -> Value {
    let mut invitation = org_job(
        INVITATION_ACCOUNT,
        image,
        &[
            "invite-org-owner",
            org.as_str(),
            &format!("--owner={owner}"),
        ],
    );
    invitation["spec"]["backoffLimit"] = 5.into();
    let spec = &mut invitation["spec"]["template"]["spec"];
    spec["volumes"] = json!([
        {"name": "control-token", "projected": {"defaultMode": 256, "sources": [
            {"serviceAccountToken": {"audience": CONTROL_AUDIENCE, "expirationSeconds": 600, "path": "token"}},
        ]}},
    ]);
    spec["containers"][0]["volumeMounts"] = json!([
        {"name": "control-token", "mountPath": "/var/run/secrets/wamn-control", "readOnly": true},
    ]);
    invitation
}

fn org_job(account: &str, image: &str, args: &[&str]) -> Value {
    let mut manifest = job::manifest(account, image, &[], args);
    manifest["metadata"] = json!({"generateName": format!("{account}-")});
    manifest["spec"]["suspend"] = false.into();
    manifest["spec"]["activeDeadlineSeconds"] = DEADLINE.as_secs().into();
    manifest["spec"]["ttlSecondsAfterFinished"] = job::JOB_TTL.into();
    let template = &mut manifest["spec"]["template"];
    template["metadata"]["labels"]["app.kubernetes.io/component"] = account.into();
    template["spec"]["serviceAccountName"] = account.into();
    job::container(&mut manifest)["name"] = account.into();
    manifest
}

pub(crate) async fn require_oauth_key(
    target: &Target,
    namespace: &str,
    name: &str,
) -> anyhow::Result<()> {
    let mut api = target.client.clone();
    namespace.clone_into(&mut api.namespace);
    let secret = api.secret(name).await.with_context(|| {
        format!("read operator OAuth Secret {namespace}/{name}. Create it with a 32-byte key entry if missing")
    })?;
    let key = secret.data.as_ref().and_then(|data| data.get("key"));
    validate_oauth_key(key.map(|key| key.0.as_slice()), namespace, name)
}

fn validate_oauth_key(key: Option<&[u8]>, namespace: &str, name: &str) -> anyhow::Result<()> {
    ensure!(
        key.is_some_and(|key| key.len() == 32),
        "operator OAuth Secret {namespace}/{name} needs a 32-byte key"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_secret_requires_a_32_byte_key() {
        for key in [None, Some(&[0; 31][..]), Some(&[0; 33][..])] {
            assert!(validate_oauth_key(key, "acme", OAUTH_STATE_SECRET).is_err());
        }
        assert!(validate_oauth_key(Some(&[0; 32]), "acme", OAUTH_STATE_SECRET).is_ok());
    }
}
