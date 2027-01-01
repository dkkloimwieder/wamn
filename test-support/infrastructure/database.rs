//! Product installs of the system and project databases on a private server,
//! with a CloudNativePG stand-in that applies the rendered chart resources.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use wamn_identity_protocol::AuthorityClass;
use wamn_postgres::{
    ClassCredentials, CredentialProvider, ProjectConfig, ResolvedCredential, WamnPostgres,
};
use wamn_registry::{ProjectEnvKey, ProjectId};

use anyhow::{Context as _, Result};
use postgres_protocol::escape::{escape_identifier, escape_literal};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use url::Url;
pub use wamn_env::platform_env::HostCapacity;
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_platform_install::provision_org::OrgLogin;
use wamn_platform_install::provision_system::STREAMING_REPLICA;
use wamn_postgres::database::{ConnectionConfig, capture_configuration};

use crate::containers::{
    Postgres, random_password, render_platform_with, start_postgres, validate_database_name,
};

/// The password that the stand-in gives each login.
///
/// CloudNativePG gives these logins a client certificate and no password. The
/// test server accepts only SCRAM passwords, so the stand-in sets one. A grant
/// refusal does not depend on how the login authenticated.
pub const PASSWORD: &str = "grant-refusal-test";

/// The model schema that a package migration creates in the project database.
const MODEL_SCHEMA: &str = "acme_model";

/// One rendered chart document. The stand-in applies Clusters and Databases.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum Resource {
    Cluster {
        spec: ClusterSpec,
    },
    Database {
        spec: DatabaseSpec,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct ClusterSpec {
    bootstrap: Bootstrap,
    managed: Managed,
}

#[derive(Deserialize)]
struct IdentitySettings {
    issuer: String,
}

#[derive(Debug, Deserialize)]
struct Bootstrap {
    initdb: Initdb,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Initdb {
    database: String,
    owner: String,
    #[serde(rename = "postInitSQL", default)]
    post_init_sql: Vec<String>,
    #[serde(rename = "postInitApplicationSQL", default)]
    post_init_application_sql: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Managed {
    roles: Vec<ManagedRole>,
}

/// A CloudNativePG managed role. The parser rejects unknown fields.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the fields mirror the CloudNativePG role schema"
)]
struct ManagedRole {
    name: String,
    #[serde(default)]
    login: bool,
    #[serde(default = "inherit_default")]
    inherit: bool,
    #[serde(default)]
    replication: bool,
    connection_limit: Option<i64>,
    #[serde(default)]
    in_roles: Vec<String>,
    #[serde(default, rename = "disablePassword")]
    _disable_password: bool,
}

fn inherit_default() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct DatabaseSpec {
    name: String,
    owner: String,
    #[serde(default)]
    extensions: Vec<Extension>,
}

#[derive(Debug, Deserialize)]
struct Extension {
    name: String,
}

/// Run one statement, naming it in the error.
pub async fn execute(connection: &mut PgConnection, statement: &str) -> Result<()> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
        .execute(connection)
        .await
        .with_context(|| format!("run {statement}"))?;
    Ok(())
}

/// The superuser URL of `database` on the server.
pub fn database_admin_url(postgres: &Postgres, database: &str) -> Result<Url> {
    let mut url = Url::parse(postgres.admin_url())?;
    url.path_segments_mut()
        .map_err(|()| anyhow::anyhow!("the server URL has no path"))?
        .clear()
        .push(database);
    Ok(url)
}

/// Open a login that can read stored rows across policies on a private test server.
pub async fn observer(postgres: &Postgres, database: &str) -> Result<PgConnection> {
    let url = observer_url(postgres, database).await?;
    wamn_postgres::connect(url.as_str()).await
}

/// Create a read-only test login and return its connection URL.
pub async fn observer_url(postgres: &Postgres, database: &str) -> Result<Url> {
    let password = random_password()?;
    let verifier = postgres_protocol::password::scram_sha_256(password.as_bytes());
    let mut admin =
        wamn_postgres::connect(database_admin_url(postgres, database)?.as_str()).await?;
    let database_id: String =
        sqlx::query_scalar("SELECT oid::text FROM pg_database WHERE datname = current_database()")
            .fetch_one(&mut admin)
            .await?;
    let login = format!("wamn_test_observer_{database_id}");
    let statement = format!(
        "CREATE ROLE {role} LOGIN BYPASSRLS IN ROLE pg_read_all_data PASSWORD {verifier};
         GRANT CONNECT ON DATABASE {database} TO {role}",
        role = escape_identifier(&login),
        verifier = escape_literal(&verifier),
        database = escape_identifier(database),
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
        .execute(&mut admin)
        .await
        .context("create the read-only test login")?;
    postgres.database_url(database, &login, &password)
}

/// Render chart templates with `helm template` and return the documents.
fn render(
    chart: &str,
    release: (&str, &str),
    values: &[u8],
    templates: &[&str],
) -> Result<Vec<Resource>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/charts")
        .join(chart);
    let metadata: Value = serde_saphyr::from_slice(&std::fs::read(path.join("Chart.yaml"))?)?;
    crate::helm::template_with_values(
        &json!({
            "chart": path,
            "version": metadata["version"],
            "name": release.0,
            "namespace": release.1,
        }),
        values,
        templates,
    )?
    .into_iter()
    .map(serde_json::from_value)
    .collect::<std::result::Result<_, _>>()
    .map_err(Into::into)
}

/// Apply managed attributes even when initdb already created the role.
/// The stand-in has no client certificates. It gives every login the shared
/// test password, including roles with `disablePassword` set to `true`.
fn managed_role_sql(role: &ManagedRole) -> Result<String> {
    let flag = |enabled: bool, on: &'static str, off: &'static str| if enabled { on } else { off };
    let name = escape_identifier(&role.name);
    let mut sql = format!(
        "{} ALTER ROLE {name} {} {} {} NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS",
        wamn_postgres::ensure_acl_roles_sql(&[&role.name]),
        flag(role.login, "LOGIN", "NOLOGIN"),
        flag(role.inherit, "INHERIT", "NOINHERIT"),
        flag(role.replication, "REPLICATION", "NOREPLICATION"),
    );
    if let Some(limit) = role.connection_limit {
        write!(sql, " CONNECTION LIMIT {limit}")?;
    }
    if role.login {
        write!(sql, " PASSWORD {}", escape_literal(PASSWORD))?;
    }
    for group in &role.in_roles {
        write!(sql, "; GRANT {} TO {name}", escape_identifier(group))?;
    }
    Ok(sql)
}

/// Create CloudNativePG's replication login once per server.
pub async fn ensure_streaming_replica(admin: &mut PgConnection) -> Result<()> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_roles WHERE rolname = $1)")
            .bind(STREAMING_REPLICA)
            .fetch_one(&mut *admin)
            .await?;
    if !exists {
        execute(
            admin,
            &format!(
                "CREATE ROLE {} LOGIN REPLICATION PASSWORD {}",
                escape_identifier(STREAMING_REPLICA),
                escape_literal(PASSWORD)
            ),
        )
        .await?;
    }
    Ok(())
}

/// Run each Cluster bootstrap, create the replication login and managed roles,
/// then apply each Database resource.
async fn cloudnative_pg(postgres: &Postgres, resources: &[Resource]) -> Result<()> {
    let mut admin = wamn_postgres::connect(postgres.admin_url()).await?;
    ensure_streaming_replica(&mut admin).await?;
    for resource in resources {
        let Resource::Cluster { spec } = resource else {
            continue;
        };
        let initdb = &spec.bootstrap.initdb;
        // initdb creates the application owner as a login, then its database.
        execute(
            &mut admin,
            &format!("CREATE ROLE {} LOGIN", escape_identifier(&initdb.owner)),
        )
        .await?;
        execute(
            &mut admin,
            &format!(
                "CREATE DATABASE {} OWNER {}",
                escape_identifier(&initdb.database),
                escape_identifier(&initdb.owner)
            ),
        )
        .await?;
        for statement in &initdb.post_init_sql {
            execute(&mut admin, statement).await?;
        }
        if !initdb.post_init_application_sql.is_empty() {
            let url = database_admin_url(postgres, &initdb.database)?;
            let mut application = wamn_postgres::connect(url.as_str()).await?;
            for statement in &initdb.post_init_application_sql {
                execute(&mut application, statement).await?;
            }
        }
        for role in &spec.managed.roles {
            sqlx::raw_sql(sqlx::AssertSqlSafe(managed_role_sql(role)?))
                .execute(&mut admin)
                .await
                .context("apply managed role")?;
        }
    }
    for resource in resources {
        let Resource::Database { spec } = resource else {
            continue;
        };
        execute(
            &mut admin,
            &format!(
                "ALTER DATABASE {} OWNER TO {}",
                escape_identifier(&spec.name),
                escape_identifier(&spec.owner)
            ),
        )
        .await?;
        let mut connection =
            wamn_postgres::connect(database_admin_url(postgres, &spec.name)?.as_str()).await?;
        for extension in &spec.extensions {
            execute(
                &mut connection,
                &format!(
                    "CREATE EXTENSION IF NOT EXISTS {}",
                    escape_identifier(&extension.name)
                ),
            )
            .await?;
        }
    }
    Ok(())
}

/// A project database installed by the product on its own server.
#[derive(Debug)]
pub struct Project {
    pub postgres: Postgres,
    pub database: String,
    /// The extensions that the rendered Database resources declare.
    pub extensions: Vec<String>,
}

// The private test server listens on a local port.
struct LocalProject(ProjectConfig);

#[async_trait::async_trait]
impl CredentialProvider for LocalProject {
    async fn resolve(
        &self,
        _: &ProjectId,
        class: AuthorityClass,
        _: Option<&ProjectEnvKey>,
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        Ok(self.0.select(class))
    }
}

/// Open host pools against a private test server on its mapped port.
pub fn local_store(db: &Project) -> anyhow::Result<WamnPostgres> {
    let credentials = ClassCredentials::default()
        .with_class(
            AuthorityClass::GuestSql,
            db.login_url(WorkloadRoleFamily::App.login_name())?,
        )
        .with_class(
            AuthorityClass::Platform,
            db.login_url(WorkloadRoleFamily::Platform.login_name())?,
        );
    Ok(WamnPostgres::with_provider(Arc::new(LocalProject(
        ProjectConfig {
            credentials,
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            // A loaded machine can need more than 5 seconds to open a connection.
            wait_timeout_ms: 20_000,
            statement_timeout_ms: 20_000,
        },
    ))))
}

impl Project {
    pub fn login_url(&self, login: &str) -> Result<Url> {
        self.postgres.database_url(&self.database, login, PASSWORD)
    }

    pub async fn admin(&self) -> Result<PgConnection> {
        wamn_postgres::connect(database_admin_url(&self.postgres, &self.database)?.as_str()).await
    }
}

async fn apply_project_chart(
    postgres: &Postgres,
    database: &str,
    capacity: HostCapacity,
) -> Result<(ConnectionConfig, Vec<Resource>)> {
    let owner = WorkloadRoleFamily::Migration.login_name();
    let connection = ConnectionConfig {
        host: "127.0.0.1".into(),
        port: 5432,
        database: database.to_owned(),
        username: owner.parse()?,
        credential_root: wamn_postgres::database::DATABASE_DIR.into(),
        credentials: wamn_postgres::database::SecretRef {
            namespace: "acme".into(),
            name: wamn_registry::name::project_login_certificate(database, owner),
        },
        server_ca: wamn_postgres::database::SecretRef {
            namespace: "acme".into(),
            name: "ca".into(),
        },
    };
    let values = wamn_env::platform_env::database_values(
        &connection,
        capacity,
        &serde_json::from_value(json!({
            "instances": 1, "cpu": "1", "memory": "1Gi", "storage": "1Gi",
        }))?,
        &serde_json::from_value(json!({"image": "postgres"}))?,
        false,
    )?;
    let documents = render(
        "project",
        ("wamn", "default"),
        &serde_json::to_vec(&values)?,
        &["templates/cluster.yaml", "templates/database.yaml"],
    )?;
    cloudnative_pg(postgres, &documents).await?;
    Ok((connection, documents))
}

/// Apply the project database chart and return the migration login URL.
pub async fn bootstrap_project(postgres: &Postgres, database: &str) -> Result<Url> {
    validate_database_name(database)?;
    let (connection, _) = apply_project_chart(postgres, database, HostCapacity::default()).await?;
    postgres.database_url(database, connection.username.as_str(), PASSWORD)
}

pub(crate) async fn install_project(
    postgres: &Postgres,
    database: &str,
    capacity: HostCapacity,
) -> Result<(PgConnection, ConnectionConfig, Vec<String>)> {
    let (connection, documents) = apply_project_chart(postgres, database, capacity).await?;
    let owner_url = postgres.database_url(database, connection.username.as_str(), PASSWORD)?;
    let mut project = wamn_postgres::connect(owner_url.as_str()).await?;
    wamn_env::env::database::configure_database(&mut project, &connection).await?;
    Ok((project, connection, declared_extensions(documents)))
}

/// Install a project database the way an environment apply does.
pub async fn project() -> Result<Project> {
    project_for(HostCapacity::default()).await
}

/// Install a project database with the connection limits of `capacity`.
pub async fn project_for(capacity: HostCapacity) -> Result<Project> {
    let postgres = start_postgres().await?;
    let (org, project_id, env, instance) = (
        "acme".parse()?,
        "billing".parse()?,
        "dev".parse()?,
        "a1b2c3d4".parse()?,
    );
    let database =
        wamn_registry::name::project_env_database_name(&org, &project_id, &env, &instance);
    let (mut project, connection, extensions) =
        install_project(&postgres, &database, capacity).await?;
    // A package migration creates the model schema before the environment sets up capture.
    execute(
        &mut project,
        &format!("CREATE SCHEMA {}", escape_identifier(MODEL_SCHEMA)),
    )
    .await?;
    let owner_url = postgres.database_url(&database, connection.username.as_str(), PASSWORD)?;
    let capture = capture_configuration(connection)?;
    let capture_url = postgres.database_url(&database, capture.username.as_str(), PASSWORD)?;
    let cdc_name = wamn_registry::name::cdc_object_name(&org, &project_id, &env, &instance);
    wamn_env::capture_sql::apply_cdc_sql(
        owner_url.as_str(),
        capture_url.as_str(),
        &[MODEL_SCHEMA.parse()?],
        &cdc_name,
        &database,
        &[],
    )
    .await?;
    Ok(Project {
        postgres,
        database,
        extensions,
    })
}

/// The system database installed by the product on its own server.
#[derive(Debug)]
pub struct System {
    pub postgres: Postgres,
    pub database: String,
    /// The issuer from the rendered identity settings.
    pub identity_issuer: String,
    /// The CloudNativePG roles of the rendered system Cluster.
    roles: Vec<ManagedRole>,
    pub control_login: OrgLogin,
    /// The extensions that the rendered Database resources declare.
    pub extensions: Vec<String>,
}

impl System {
    pub fn login_url(&self, login: &str, password: &str) -> Result<Url> {
        self.postgres.database_url(&self.database, login, password)
    }

    pub async fn admin(&self) -> Result<PgConnection> {
        wamn_postgres::connect(database_admin_url(&self.postgres, &self.database)?.as_str()).await
    }

    /// The declared login that is a member of `group`.
    pub fn declared_login(&self, group: &str) -> Result<&str> {
        self.roles
            .iter()
            .find(|role| role.login && role.in_roles.iter().any(|name| name == group))
            .map(|role| role.name.as_str())
            .with_context(|| format!("the system Cluster declares no login in {group}"))
    }
}

/// The extension names of the Database resources in `documents`.
fn declared_extensions(documents: Vec<Resource>) -> Vec<String> {
    documents
        .into_iter()
        .filter_map(|resource| match resource {
            Resource::Database { spec } => Some(spec),
            _ => None,
        })
        .flat_map(|spec| spec.extensions.into_iter().map(|extension| extension.name))
        .collect()
}

fn system_cluster(documents: &[Resource]) -> Result<&ClusterSpec> {
    documents
        .iter()
        .find_map(|resource| match resource {
            Resource::Cluster { spec } => Some(spec),
            _ => None,
        })
        .context("the infrastructure chart renders no system Cluster")
}

fn render_system_database() -> Result<Vec<Resource>> {
    use wamn_platform_install::platform_install::{ChartPhase, write_chart_values};

    let mut values = Vec::new();
    write_chart_values(ChartPhase::Infrastructure(&[]), &mut values)?;
    render(
        "infrastructure",
        ("wamn-infrastructure", "platform"),
        &values,
        &["templates/system-database.yaml"],
    )
}

/// Apply the system database chart and return the administrator URL.
pub async fn bootstrap_system(postgres: &Postgres) -> Result<Url> {
    let documents = render_system_database()?;
    cloudnative_pg(postgres, &documents).await?;
    database_admin_url(
        postgres,
        &system_cluster(&documents)?.bootstrap.initdb.database,
    )
}

/// Install the system database the way the platform SQL and org provisioning Jobs do.
pub async fn system() -> Result<System> {
    let postgres = start_postgres().await?;
    let documents = render_system_database()?;
    let platform = render_platform_with(json!({}), &["templates/identity-settings.yaml"])?;
    let identity_settings = platform
        .iter()
        .filter(|resource| resource["kind"] == "ConfigMap")
        .find_map(|resource| resource["data"]["settings.json"].as_str())
        .context("the platform chart renders no identity settings")?;
    let identity_settings: IdentitySettings = serde_json::from_str(identity_settings)?;
    cloudnative_pg(&postgres, &documents).await?;
    let spec = system_cluster(&documents)?;
    let database = spec.bootstrap.initdb.database.clone();
    let roles = spec.managed.roles.clone();
    let mut admin =
        wamn_postgres::connect(database_admin_url(&postgres, &database)?.as_str()).await?;
    wamn_platform_install::provision_system::install_system(
        &mut admin,
        postgres.admin_url(),
        &"example.invalid".parse()?,
    )
    .await?;
    // Provisioning gives the Pooler login no password, because it authenticates
    // with a client certificate. The stand-in sets one, as for the declared logins.
    execute(
        &mut admin,
        &format!(
            "ALTER ROLE {} PASSWORD {}",
            escape_identifier("wamn_pooler_auth"),
            escape_literal(PASSWORD)
        ),
    )
    .await?;
    let control_login = wamn_platform_install::provision_org::create_org_control_login(
        &mut admin,
        &"acme".parse()?,
    )
    .await?;
    Ok(System {
        postgres,
        database,
        identity_issuer: identity_settings.issuer,
        roles,
        control_login,
        extensions: declared_extensions(documents),
    })
}
