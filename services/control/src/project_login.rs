//! The `wamn_platform` login of each project environment, built at login from
//! `registry.project_env`. Control reads the login certificate and server CA
//! from one Secret and keeps the PEM bytes in memory only.

use anyhow::Context as _;
use k8s_openapi::api::core::v1::Secret;
use kube::Api;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_kubernetes_client::client::{KubernetesApi, REQUEST_TIMEOUT};
use wamn_registry::{EnvName, OrgId, ProjectId, Triple, instance_suffix::InstanceSuffix};

/// Control's reads of its project logins in its org.
#[derive(Debug)]
pub(crate) struct ProjectLogins {
    kubernetes: KubernetesApi,
    control: sqlx::PgPool,
    org: OrgId,
}

impl ProjectLogins {
    pub(crate) fn new(kubernetes: KubernetesApi, control: sqlx::PgPool, org: OrgId) -> Self {
        Self {
            kubernetes,
            control,
            org,
        }
    }

    pub(crate) fn system(&self) -> (&sqlx::PgPool, &OrgId) {
        (&self.control, &self.org)
    }

    /// The login of one recorded project environment.
    pub(crate) async fn options(
        &self,
        project: &ProjectId,
        env: &EnvName,
    ) -> anyhow::Result<PgConnectOptions> {
        let triple = Triple::new(self.org.clone(), env.clone(), project.clone());
        let instance = wamn_env::registry::deployment::instance_suffix(
            &mut *self.control.acquire().await?,
            &triple,
        )
        .await?
        .with_context(|| format!("project deployment {triple} is absent"))?;
        self.login(&triple, &instance).await
    }

    /// The login of one project environment generation.
    pub(crate) async fn login(
        &self,
        triple: &Triple,
        instance: &InstanceSuffix,
    ) -> anyhow::Result<PgConnectOptions> {
        let namespace = self.namespace(&triple.env).await?;
        self.login_in(triple, instance, &namespace).await
    }

    pub(crate) async fn namespace(&self, env: &EnvName) -> anyhow::Result<String> {
        let mut connection = self.control.acquire().await?;
        wamn_env::registry::deployment::namespace(&mut connection, &self.org, env)
            .await?
            .with_context(|| format!("env {}/{env} is not provisioned", self.org))
    }

    pub(crate) async fn oauth_key(
        &self,
        namespace: &str,
    ) -> anyhow::Result<wamn_envelope::encryption::Envelope> {
        let secrets = Api::<Secret>::namespaced(self.kubernetes.client(), namespace);
        let secret = tokio::time::timeout(
            REQUEST_TIMEOUT,
            secrets.get(wamn_platform_install::provision_org::OAUTH_SECRET),
        )
        .await??;
        let key = secret
            .data
            .and_then(|mut data| data.remove("key"))
            .context("environment OAuth Secret has no key")?;
        let bytes = zeroize::Zeroizing::new(key.0);
        Ok(wamn_key::from_secret(&bytes)?)
    }

    pub(crate) async fn login_in(
        &self,
        triple: &Triple,
        instance: &InstanceSuffix,
        namespace: &str,
    ) -> anyhow::Result<PgConnectOptions> {
        let platform_login = WorkloadRoleFamily::Platform.login_name().parse()?;
        let config = wamn_postgres::database::connection_for(triple, instance, namespace)
            .with_login(platform_login);
        let secrets = Api::<Secret>::namespaced(self.kubernetes.client(), namespace);
        let login = tokio::time::timeout(REQUEST_TIMEOUT, secrets.get(&config.credentials.name))
            .await
            .with_context(|| format!("read the login of {triple}"))?
            .with_context(|| format!("read the login of {triple}"))?;
        let mut login = login
            .data
            .with_context(|| format!("Secret {} has no data", config.credentials.name))?;
        let mut entry = |key: &str| {
            login
                .remove(key)
                .map(|bytes| bytes.0)
                .with_context(|| format!("Secret {} has no {key}", config.credentials.name))
        };
        let (certificate, key, ca) = (entry("tls.crt")?, entry("tls.key")?, entry("ca.crt")?);
        Ok(PgConnectOptions::new_without_pgpass()
            .host(&config.host)
            .port(config.port)
            .database(&config.database)
            .username(config.username.as_str())
            .ssl_mode(PgSslMode::VerifyFull)
            .ssl_root_cert_from_pem(ca)
            .ssl_client_cert_from_pem(certificate)
            .ssl_client_key_from_pem(key))
    }
}
