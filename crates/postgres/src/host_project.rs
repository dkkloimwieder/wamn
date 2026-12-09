//! Project login configuration and its mounted credentials.
use crate::{
    WamnPostgres,
    connection_options::read_password,
    database::credential_directory,
    pool::{
        ClassCredentials, CredentialProvider, HOST_PLATFORM_POOL_MAX_SIZE, ProjectConfig,
        ResolvedCredential, StaticCredentialProvider, validate_credential,
    },
};
use anyhow::Context as _;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use wamn_identity_protocol::AuthorityClass;

/// Default number of guest connections per host and project.
pub const fn default_guest_pool_size() -> i32 {
    16
}

const HOST_WAIT_TIMEOUT_MS: u64 = 2_000;
const HOST_STATEMENT_TIMEOUT_MS: u32 = 5_000;

/// Public database coordinates and mounted login references for one host project.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostProject {
    host: String,
    port: u16,
    database: String,
    logins: BTreeMap<String, String>,
    #[serde(skip)]
    pub(super) binding: tokio::sync::RwLock<()>,
}

pub(super) struct HostCredentials {
    provider: RwLock<StaticCredentialProvider>,
    credential_root: PathBuf,
    max_timeout_ms: u64,
    guest_pool_size: usize,
}

#[async_trait::async_trait]
impl CredentialProvider for HostCredentials {
    async fn resolve(
        &self,
        project: &wamn_registry::ProjectId,
        class: AuthorityClass,
        key: Option<&wamn_registry::ProjectEnvKey>,
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        let selected = self
            .provider
            .read()
            .map_err(|_| anyhow::anyhow!("host credentials lock poisoned"))?
            .select(project, class)?;
        validate_credential(selected, project, class, key).await
    }
}

impl WamnPostgres {
    /// Validate host-owned project locations without reading credentials or building pools.
    ///
    /// Each project uses the environment's guest pool size.
    /// The caller's timeout caps pool waits and SQL statements for these projects.
    /// If the caller passes zero, both timeouts use 1 ms.
    ///
    /// # Errors
    /// Returns an error if a project has invalid login configuration.
    pub fn from_host_config(
        projects: BTreeMap<wamn_registry::ProjectId, HostProject>,
        credential_root: PathBuf,
        max_timeout_ms: u64,
        guest_pool_size: i32,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(guest_pool_size > 0, "guest_pool_size must be positive");
        let guest_pool_size = usize::try_from(guest_pool_size)?;
        for config in projects.values() {
            anyhow::ensure!(!config.logins.is_empty(), "project has no database logins");
            for (class, secret) in &config.logins {
                anyhow::ensure!(
                    AuthorityClass::ALL
                        .iter()
                        .any(|entry| entry.as_str() == class),
                    "unknown database authority class"
                );
                credential_directory(&credential_root, secret)?;
            }
        }
        let credentials = Arc::new(HostCredentials {
            provider: RwLock::default(),
            credential_root,
            max_timeout_ms: max_timeout_ms.max(1),
            guest_pool_size,
        });
        let mut postgres =
            Self::with_provider(Arc::clone(&credentials) as Arc<dyn CredentialProvider>);
        postgres.host_projects = projects;
        postgres.host_credentials = Some(credentials);
        Ok(postgres)
    }

    pub async fn bind_host_project(
        &self,
        project: &wamn_registry::ProjectId,
        key: &wamn_registry::ProjectEnvKey,
    ) -> anyhow::Result<()> {
        let Some(credentials) = &self.host_credentials else {
            return Ok(());
        };
        let config = self
            .host_projects
            .get(project)
            .context("host has no logins for project")?;
        let binding = config.binding.write().await;
        let mut urls = ClassCredentials::default();
        for class in AuthorityClass::ALL {
            let Some(secret) = config.logins.get(class.as_str()) else {
                continue;
            };
            let directory = credential_directory(&credentials.credential_root, secret)?;
            let username: wamn_role::LoginName = match class {
                AuthorityClass::GuestSql => wamn_role::APP_LOGIN,
                AuthorityClass::Platform => wamn_role::PLATFORM_LOGIN,
            }
            .parse()?;
            let mut url = url::Url::parse("postgres://localhost")?;
            url.set_host(Some(&config.host))
                .map_err(|_| anyhow::anyhow!("invalid project database host"))?;
            url.set_port(Some(config.port))
                .map_err(|()| anyhow::anyhow!("invalid project database port"))?;
            url.set_path(&config.database);
            url.set_username(username.as_str())
                .map_err(|()| anyhow::anyhow!("invalid database username"))?;
            url.query_pairs_mut()
                .append_pair("sslrootcert", &directory.join("ca.crt").to_string_lossy());
            let credential_exists = async |path: &std::path::Path| {
                tokio::fs::try_exists(path)
                    .await
                    .with_context(|| format!("inspect database credential {}", path.display()))
            };
            let cert = directory.join("tls.crt");
            let key = directory.join("tls.key");
            let has_cert = credential_exists(&cert).await?;
            let has_key = credential_exists(&key).await?;
            if !has_cert && !has_key {
                let password = read_password(&directory, &username).await?;
                url.set_password(Some(&password))
                    .map_err(|()| anyhow::anyhow!("invalid database password"))?;
            } else {
                anyhow::ensure!(
                    has_cert && has_key && !credential_exists(&directory.join("password")).await?,
                    "database credential {} requires tls.crt and tls.key together without a password file",
                    directory.display()
                );
                url.query_pairs_mut()
                    .append_pair("sslcert", &cert.to_string_lossy())
                    .append_pair("sslkey", &key.to_string_lossy());
            }
            urls = urls.with_class(class, String::from(url));
        }
        let max_timeout_ms = credentials.max_timeout_ms;
        let next = ProjectConfig {
            credentials: urls,
            guest_pool_max_size: credentials.guest_pool_size,
            platform_pool_max_size: HOST_PLATFORM_POOL_MAX_SIZE,
            wait_timeout_ms: HOST_WAIT_TIMEOUT_MS.min(max_timeout_ms),
            statement_timeout_ms: HOST_STATEMENT_TIMEOUT_MS
                .min(u32::try_from(max_timeout_ms).unwrap_or(u32::MAX)),
        };
        let retired: Vec<_> = {
            let mut provider = credentials
                .provider
                .write()
                .map_err(|_| anyhow::anyhow!("host credentials lock poisoned"))?;
            let changed = provider
                .project_credentials(project)
                .is_some_and(|previous| previous != &next.credentials);
            provider.insert(project.clone(), next);
            if changed {
                let mut pools = self
                    .pools
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let keys: Vec<_> = pools
                    .keys()
                    .filter(|key| key.project == *project)
                    .cloned()
                    .collect();
                keys.into_iter()
                    .filter_map(|key| pools.remove(&key))
                    .collect()
            } else {
                Vec::new()
            }
        };
        drop(binding);
        for pool in retired {
            pool.pool.close().await;
        }
        for class in AuthorityClass::ALL {
            if config.logins.contains_key(class.as_str()) {
                self.ensure_pool(class, project, Some(key))
                    .await
                    .map_err(|_| anyhow::anyhow!("build project login pool"))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wamn_registry::name;

    #[tokio::test]
    async fn host_builds_the_requested_guest_pool() -> anyhow::Result<()> {
        let key: wamn_registry::ProjectEnvKey = "acme--dev--reports".parse()?;
        let triple = key.triple();
        let namespace = name::env_key(&triple.org, &triple.env);
        let database = name::project_env_database_name(
            &triple.org,
            &triple.project,
            &triple.env,
            &"abcd1234".parse()?,
        );
        let root = tempfile::tempdir()?;
        let login = root.path().join("application-login");
        std::fs::create_dir(&login)?;
        // SQLx builds an idle pool without opening the certificate files.
        for file in ["tls.crt", "tls.key"] {
            std::fs::File::create(login.join(file))?;
        }
        for (size, expected) in [(default_guest_pool_size(), 16), (32, 32)] {
            let projects = serde_json::from_value(json!({
                triple.project.as_str(): {
                    "host": name::project_database_host(&database, &namespace),
                    "port": 5432,
                    "database": database,
                    "logins": {"guest-sql": "application-login"}
                }
            }))?;
            let postgres =
                WamnPostgres::from_host_config(projects, root.path().to_owned(), 5000, size)?;
            postgres.bind_host_project(&triple.project, &key).await?;
            let pool = postgres
                .ensure_pool(AuthorityClass::GuestSql, &triple.project, Some(&key))
                .await?;
            assert_eq!(pool.pool.options().get_max_connections(), expected);
        }
        Ok(())
    }
}
