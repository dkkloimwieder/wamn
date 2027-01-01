//! Provision an org's control login and registry row.

use anyhow::Context as _;
use ring::rand::{SecureRandom as _, SystemRandom};
use std::fmt;
use wamn_kubernetes::env_resources;
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_postgres::advisory_lock::wait_env_lock;
use wamn_registry::{EnvName, OrgId};
use wamn_role::LoginName;

use crate::{
    env_install::EnvSettings,
    org_install::{PLATFORM, PROVISION_JOB},
    platform_event::{EventType, Outcome, provisioning_command, record},
    provision_system::connect_system_database,
};

pub const CONTROL_SECRET: &str = "wamn-control-db";
pub const APPLY_SECRET: &str = "wamn-apply-db";
/// The local OAuth wrapping key Secret in the environment namespace.
pub const OAUTH_SECRET: &str = "wamn-oauth";
pub const OAUTH_ENCRYPTION_INPUT: &str = "oauthEncryption";
pub const SQL_ACCOUNT: &str = "wamn-org-sql";
pub const INVITATION_ACCOUNT: &str = "wamn-org-invitation";
pub const CONTROL_AUDIENCE: &str = "wamn-control";
pub const CONTROL_TOKEN_PATH: &str = "/var/run/secrets/wamn-control/token";
pub const FIRST_OWNER_PATH: &str = "/internal/first-owner";

/// Provision the org's credentials and record the Job's start and result.
///
/// # Errors
///
/// Returns an error if database access, journal writes or Secret provisioning fail.
/// A Job setup error is recorded after the system database can be reached.
pub async fn provision_org(
    database: &str,
    org: &OrgId,
    setup: anyhow::Result<KubernetesApi>,
) -> anyhow::Result<()> {
    let mut connection = connect_system_database(database)
        .await
        .context("connect to the system database for org provisioning")?;
    let command = provisioning_command(&mut connection, EventType::OrgCreate, None, None).await?;
    let job = Some((PLATFORM, PROVISION_JOB));
    record(&mut connection, org, &command, Outcome::Started, job).await?;
    let result = match setup {
        Ok(secrets) => provision(&mut connection, org, &secrets).await,
        Err(error) => Err(error),
    };
    let outcome = if result.is_ok() {
        Outcome::Succeeded
    } else {
        Outcome::Failed("The org provisioning Job failed.")
    };
    let recorded = record(&mut connection, org, &command, outcome, job).await;
    match (result, recorded) {
        (Ok(()), recorded) => recorded,
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(journal)) => Err(error.context(format!(
            "also failed to record the org provisioning outcome: {journal:#}"
        ))),
    }
}

/// The platform operator's requested org activity.
#[derive(Debug, Clone, Copy)]
pub enum OrgActivity {
    Active,
    Inactive,
}

/// Update the org's admission flag using the platform SQL credential.
///
/// # Errors
/// Returns an error if the org does not exist or the database write fails.
pub async fn set_activity(
    database: &str,
    org: &OrgId,
    activity: OrgActivity,
) -> anyhow::Result<()> {
    let mut connection = connect_system_database(database).await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut connection).await?;
    let result = sqlx::query("UPDATE registry.org SET active=$2 WHERE id=$1")
        .bind(org.as_str())
        .bind(matches!(activity, OrgActivity::Active))
        .execute(&mut *tx)
        .await
        .with_context(|| format!("set activity for org {org}"))?;
    anyhow::ensure!(result.rows_affected() != 0, "org {org} is not registered");
    tx.commit().await.context("commit org activity")
}

async fn provision(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    secrets: &KubernetesApi,
) -> anyhow::Result<()> {
    crate::platform_database::lock_org_login(connection, org).await?;
    let published =
        env_resources::control_verifier_digest(secrets, org.as_str(), CONTROL_SECRET).await?;
    let Some((login, digest)) = ensure_org(connection, org, published.as_deref()).await? else {
        return Ok(());
    };
    env_resources::publish_login(
        secrets,
        org.as_str(),
        CONTROL_SECRET,
        login.login.as_str(),
        &login.password,
        &digest,
    )
    .await
    .with_context(|| {
        format!(
            "The Secret update failed. The org control login is unusable until the provisioning Job succeeds. \
             Run `wamn org create {org} --owner <email>` again with the same owner email."
        )
    })
}

async fn verifier_digest(
    connection: &mut sqlx::PgConnection,
    login: &LoginName,
) -> anyhow::Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT encode(sha256(convert_to(rolpassword, 'UTF8')), 'hex')
         FROM pg_catalog.pg_authid WHERE rolname = $1 AND rolcanlogin AND rolpassword IS NOT NULL",
    )
    .bind(login.as_str())
    .fetch_optional(connection)
    .await
    .context("read the control login verifier digest")
}

/// An org control login and its password.
pub struct OrgLogin {
    pub login: LoginName,
    pub password: String,
}

/// Names the login only: the password must not reach a log.
impl fmt::Debug for OrgLogin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OrgLogin")
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

/// Create or rotate the org control login and record the org in one transaction.
pub async fn create_org_control_login(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
) -> anyhow::Result<OrgLogin> {
    ensure_org(connection, org, None)
        .await?
        .map(|(login, _)| login)
        .context("expected a new control login password")
}

async fn ensure_org(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    published: Option<&str>,
) -> anyhow::Result<Option<(OrgLogin, String)>> {
    let login = sqlx::query_scalar::<_, String>("SELECT registry.control_login($1)")
        .bind(org.as_str())
        .fetch_one(&mut *connection)
        .await
        .context("resolve the org login")?
        .parse::<LoginName>()?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(connection).await?;
    // Rewriting even the same password would change the SCRAM salt for PgBouncer.
    let reuse = match published {
        Some(digest) => verifier_digest(&mut tx, &login).await?.as_deref() == Some(digest),
        None => false,
    };
    let publication = if reuse {
        None
    } else {
        let password = login_password()?;
        // The Poolers limit total connections, so the login has no individual limit.
        write_login(&mut tx, &login, &password, wamn_role::CONTROL_ROLE, -1).await?;
        let digest = verifier_digest(&mut tx, &login)
            .await?
            .context("the new control login has no password verifier")?;
        Some((OrgLogin { login, password }, digest))
    };
    sqlx::query("INSERT INTO registry.org (id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(org.as_str())
        .execute(&mut *tx)
        .await
        .context("record the org in registry.org")?;
    tx.commit().await.context("commit org provisioning")?;
    Ok(publication)
}

/// Credentials for an environment's system database worker.
pub struct EnvWorkerLogin {
    /// The database username of the worker.
    pub login: LoginName,
    /// The password to publish in the worker's Secret.
    pub password: String,
}

impl fmt::Debug for EnvWorkerLogin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EnvWorkerLogin")
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

/// Record the env mapping and quota and create or rotate its worker login atomically.
///
/// A new quota row uses the supplied CPU request or the column default.
/// Existing quota rows keep their values.
///
/// # Errors
///
/// Returns an error if the org is unavailable, the prod choice is refused, or a database write fails.
/// Publish the credentials after this function commits. Serialize provisioning and
/// publication per environment so a concurrent retry cannot publish a stale password.
pub async fn create_env_worker_login(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    env: &EnvName,
    prod: bool,
    default_cpu_millicores: Option<i64>,
) -> anyhow::Result<EnvWorkerLogin> {
    let password = login_password()?;
    let mut transaction =
        wamn_postgres::provisioning_transaction::provisioning_transaction(connection).await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(
             registry.env_worker_login($1, $2, current_database()), 0))",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .execute(&mut *transaction)
    .await
    .context("lock the env worker login")?;
    let (login, _) =
        provision_env(&mut transaction, org, env, prod, default_cpu_millicores).await?;
    write_login(
        &mut transaction,
        &login,
        &password,
        wamn_role::APPLY_ROLE,
        -1,
    )
    .await?;
    transaction
        .commit()
        .await
        .context("commit env worker provisioning")?;
    Ok(EnvWorkerLogin { login, password })
}

pub(crate) async fn record_env(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    env: &EnvName,
    prod: bool,
    default_cpu_millicores: Option<i64>,
) -> anyhow::Result<(LoginName, EnvSettings)> {
    wait_env_lock(connection, org, env)
        .await
        .with_context(|| format!("lock environment {org}/{env} for provisioning"))?;
    let mut transaction =
        wamn_postgres::provisioning_transaction::provisioning_transaction(connection).await?;
    let result = provision_env(&mut transaction, org, env, prod, default_cpu_millicores).await?;
    crate::env_install::record_applied_bundle(&mut transaction, org, env, None).await?;
    transaction
        .commit()
        .await
        .context("commit env provisioning")?;
    Ok(result)
}

async fn provision_env(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: &OrgId,
    env: &EnvName,
    prod: bool,
    default_cpu_millicores: Option<i64>,
) -> anyhow::Result<(LoginName, EnvSettings)> {
    let login = sqlx::query_scalar::<_, String>("SELECT registry.provision_env($1, $2, $3)")
        .bind(org.as_str())
        .bind(env.as_str())
        .bind(prod)
        .fetch_one(&mut **transaction)
        .await
        .with_context(|| format!("record env {org}/{env}"))?
        .parse::<LoginName>()?;
    let insert_quota = match default_cpu_millicores {
        Some(millicores) => sqlx::query(
            "INSERT INTO registry.env_quota (default_cpu_millicores, org, env) VALUES ($1, $2, $3)
             ON CONFLICT (org, env) DO NOTHING",
        )
        .bind(millicores),
        None => sqlx::query(
            "INSERT INTO registry.env_quota (org, env) VALUES ($1, $2)
             ON CONFLICT (org, env) DO NOTHING",
        ),
    };
    insert_quota
        .bind(org.as_str())
        .bind(env.as_str())
        .execute(&mut **transaction)
        .await
        .context("initialize the env quota")?;
    let (namespace, stored_prod, quota): (String, bool, serde_json::Value) = sqlx::query_as(
        "SELECT e.namespace, e.prod, to_jsonb(q)
           FROM registry.env e JOIN registry.env_quota q USING (org, env)
          WHERE e.org=$1 AND e.env=$2",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .fetch_one(&mut **transaction)
    .await
    .context("read the env provisioning data")?;
    let quota = serde_json::from_value(quota).context("decode the env quota")?;
    Ok((
        login,
        EnvSettings {
            namespace,
            prod: stored_prod,
            quota,
        },
    ))
}

pub(crate) async fn has_applied_projects(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    env: &EnvName,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM registry.project_env WHERE org=$1 AND env=$2 AND active AND applied IS NOT NULL
        )",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .fetch_one(connection)
    .await
}

fn login_password() -> anyhow::Result<String> {
    let mut entropy = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut entropy)
        .map_err(|_| anyhow::anyhow!("generate the system database login password"))?;
    Ok(hex::encode(entropy))
}

async fn write_login(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    login: &LoginName,
    password: &str,
    group: &str,
    limit: i32,
) -> Result<(), SystemRoleError> {
    let role_error = |error: sqlx::Error| SystemRoleError {
        login: login.as_str().to_owned(),
        code: error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .map(std::borrow::Cow::into_owned),
    };
    // PostgreSQL stores the SCRAM verifier without hashing it again.
    let verifier = postgres_protocol::password::scram_sha_256(password.as_bytes());
    sqlx::query(
        "SELECT set_config('wamn.provision_login', $1, true), set_config('wamn.provision_password', $2, true),
                set_config('wamn.provision_group', $3, true), set_config('wamn.provision_connection_limit', $4::int::text, true)",
    )
    .bind(login.as_str())
    .bind(&verifier)
    .bind(group)
    .bind(limit)
    .execute(&mut **transaction)
    .await
    .map_err(role_error)?;
    sqlx::raw_sql(
        "DO $provision_login$
         DECLARE
             login_name text := current_setting('wamn.provision_login');
             login_verifier text := current_setting('wamn.provision_password');
             login_group text := current_setting('wamn.provision_group');
             connection_limit integer := current_setting('wamn.provision_connection_limit')::integer;
         BEGIN
             IF EXISTS (SELECT FROM pg_roles WHERE rolname = login_name) THEN
                 EXECUTE format('ALTER ROLE %I LOGIN PASSWORD %L CONNECTION LIMIT %s',
                                login_name, login_verifier, connection_limit);
                 EXECUTE format('GRANT %I TO %I', login_group, login_name);
             ELSE
                 EXECUTE format('CREATE ROLE %I LOGIN PASSWORD %L CONNECTION LIMIT %s IN ROLE %I',
                                login_name, login_verifier, connection_limit, login_group);
             END IF;
         END
         $provision_login$",
    )
    .execute(&mut **transaction)
    .await
    .map(drop)
    .map_err(role_error)
}

#[derive(Debug)]
struct SystemRoleError {
    login: String,
    // PostgreSQL error details can contain the password verifier.
    code: Option<String>,
}

impl std::fmt::Display for SystemRoleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "provision system database login {}", self.login)?;
        if let Some(code) = &self.code {
            write!(formatter, " (SQLSTATE {code})")?;
        }
        Ok(())
    }
}

impl std::error::Error for SystemRoleError {}
