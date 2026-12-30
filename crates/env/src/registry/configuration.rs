//! Applied environment settings, connection pins, and their database records.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};
use sqlx::{Connection as _, Row as _};
use wamn_kubernetes::deployment_components::PostgresSettings;
use wamn_registry::instance_suffix::InstanceSuffix;
use wamn_registry::{
    AppName, EnvName, OrgId, ProjectId, Triple, configuration::Client,
    name::valid_env_connection_name,
};

use crate::env::document::Database;

mod document;

pub use document::{ActiveTargetError, read_document};
pub(crate) use document::{StoredProject, active_applied};

/// Settings shared by applied configuration and deploy input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSettings {
    pub org: OrgId,
    pub project: ProjectId,
    pub env: EnvName,
    /// The immutable deployment target name.
    pub target: String,
    #[serde(default)]
    pub schema: Schema,
    #[serde(default)]
    pub integrations: BTreeMap<String, Integration>,
}

/// Applied project configuration with its shared environment settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvConfiguration {
    #[serde(flatten)]
    pub settings: EnvSettings,
    pub readiness_budget_seconds: i32,
    pub drain_bound_seconds: i32,
    pub revocation_seconds: u32,
    #[serde(default = "wamn_postgres::default_guest_pool_size")]
    pub guest_pool_size: i32,
    pub applied: Option<AppliedProjectSettings>,
    pub apps: BTreeMap<AppName, AppConfiguration>,
}

/// The source of the current Cluster, preserved across later applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recovery {
    pub archive: String,
    pub target_time: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Restoring {
    pub source: Recovery,
    pub archive: String,
    /// While recovering or awaiting deploy, exclude this and later archives as sources.
    pub first_unfinished_archive: String,
    pub phase: RestorePhase,
    pub writes_at_risk: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestorePhase {
    Live,
    Recovering,
    AwaitingDeploy,
    Finishing,
}

/// Chart settings recorded before a project upgrade.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppliedProjectSettings {
    /// The chart target until the environment and its host succeed together.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_capacity: Option<crate::platform_env::HostCapacity>,
    #[serde(default)]
    pub event_retention: crate::env::document::EventRetention,
    pub database: Database,
    pub postgres: PostgresSettings,
    pub archive: String,
    pub recovered_from: Option<Recovery>,
    pub restoring: Option<Restoring>,
    pub nats_public_key: String,
    pub schemas: Vec<wamn_package::canonical_name::CanonicalName>,
    /// Absent in settings saved before the publication listed individual tables.
    pub tables: Option<Vec<wamn_package::package_schema::PublicationTable>>,
}

/// Configuration shared by all releases of an application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfiguration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<Client>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: BTreeMap<String, ConnectionReference>,
}

/// A bare connection name. The version is pinned once for the environment.
#[derive(Debug, Clone, PartialEq, Eq, schemars::JsonSchema)]
pub struct ConnectionReference(#[schemars(regex(pattern = "^[a-z][a-z0-9_-]{0,62}$"))] String);

impl ConnectionReference {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Invalid bare connection name.
#[derive(Debug)]
pub struct ParseConnectionReferenceError;

impl fmt::Display for ParseConnectionReferenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid connection name")
    }
}
impl std::error::Error for ParseConnectionReferenceError {}

impl TryFrom<String> for ConnectionReference {
    type Error = ParseConnectionReferenceError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if valid_env_connection_name(&name) {
            Ok(Self(name))
        } else {
            Err(ParseConnectionReferenceError)
        }
    }
}

impl fmt::Display for ConnectionReference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Serialize for ConnectionReference {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ConnectionReference {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Self::try_from(name).map_err(serde::de::Error::custom)
    }
}

/// Schema behavior; an omitted mode follows the stored disposable designation.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SchemaMode>,
}

/// The schema lifecycle mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SchemaMode {
    Reset,
    Migrate,
}

/// The environment pin for a published integration type version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Integration {
    #[schemars(range(min = 1))]
    pub version: i32,
}

struct ConfigurationHeader<'a> {
    target: String,
    schema_mode: Option<&'a str>,
    readiness_budget_seconds: i32,
    drain_bound_seconds: i32,
    revocation_seconds: i32,
}

/// Read applied settings, connection pins, and active apps with their aliases.
/// Return none for an inactive or unconfigured deployment.
pub async fn read(
    connection: &mut sqlx::PgConnection,
    triple: &Triple,
) -> Result<Option<EnvConfiguration>, sqlx::Error> {
    // One statement gives every child the same snapshot, including concurrent client writes.
    let rows = sqlx::query(
        "SELECT t.name AS target, e.readiness_budget_seconds, e.drain_bound_seconds, e.revocation_seconds, e.guest_pool_size, p.schema_mode, \
           CASE WHEN c.record_type=0 THEN p.applied END AS applied, c.* \
         FROM registry.project_env p JOIN registry.env e USING (org,env) \
         JOIN registry.target t ON t.id=e.target_id JOIN LATERAL ( \
           SELECT 1 AS record_type, app AS name, NULL::text AS value, \
             client_package, client_web, NULL::text AS alias, NULL::integer AS version \
           FROM registry.env_app WHERE org=p.org AND env=p.env AND project=p.project AND active \
           UNION ALL SELECT 2, ac.app, ac.connection_name, NULL, NULL, ac.alias, NULL \
           FROM registry.env_app_connection ac JOIN registry.env_app a USING (org,env,project,app) \
           WHERE ac.org=p.org AND ac.env=p.env AND ac.project=p.project AND a.active \
           UNION ALL SELECT 3, name, NULL, NULL, NULL, NULL, version \
           FROM registry.env_integration WHERE org=p.org AND env=p.env \
           UNION ALL SELECT 0, NULL, NULL, NULL, NULL, NULL, NULL \
         ) c ON true WHERE p.org=$1 AND p.env=$2 AND p.project=$3 AND p.active AND p.schema_mode IS NOT NULL \
         ORDER BY c.record_type",
    )
    .bind(triple.org.as_str()).bind(triple.env.as_str()).bind(triple.project.as_str())
    .fetch_all(&mut *connection).await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let header = ConfigurationHeader {
        target: row.try_get("target")?,
        schema_mode: row.try_get("schema_mode")?,
        readiness_budget_seconds: row.try_get("readiness_budget_seconds")?,
        drain_bound_seconds: row.try_get("drain_bound_seconds")?,
        revocation_seconds: row.try_get("revocation_seconds")?,
    };
    let mode = match header.schema_mode {
        Some("reset") => Some(SchemaMode::Reset),
        Some("migrate") => Some(SchemaMode::Migrate),
        None => None,
        Some(_) => return Err(sqlx::Error::Decode("invalid stored schema mode".into())),
    };
    let mut configuration = EnvConfiguration {
        settings: EnvSettings {
            org: triple.org.clone(),
            env: triple.env.clone(),
            project: triple.project.clone(),
            target: header.target,
            schema: Schema { mode },
            integrations: BTreeMap::new(),
        },
        readiness_budget_seconds: header.readiness_budget_seconds,
        drain_bound_seconds: header.drain_bound_seconds,
        revocation_seconds: u32::try_from(header.revocation_seconds).map_err(|source| {
            sqlx::Error::ColumnDecode {
                index: "revocation_seconds".into(),
                source: Box::new(source),
            }
        })?,
        guest_pool_size: row
            .try_get::<Option<i32>, _>("guest_pool_size")?
            .unwrap_or_else(wamn_postgres::default_guest_pool_size),
        applied: row
            .try_get::<Option<sqlx::types::Json<AppliedProjectSettings>>, _>("applied")?
            .map(|value| value.0),
        apps: BTreeMap::new(),
    };
    for row in rows {
        match row.try_get::<Option<i32>, _>("record_type")? {
            Some(1) => {
                let package = row
                    .try_get::<Option<String>, _>("client_package")?
                    .map(|value| wamn_postgres::decode_text(value, "client_package"))
                    .transpose()?;
                let client = package
                    .map(|package| {
                        Ok::<_, sqlx::Error>(Client {
                            package,
                            web: row.try_get::<&str, _>("client_web")?.parse().map_err(
                                |source| sqlx::Error::ColumnDecode {
                                    index: "client_web".into(),
                                    source: Box::new(source),
                                },
                            )?,
                        })
                    })
                    .transpose()?;
                configuration.apps.insert(
                    wamn_postgres::decode_text(row.try_get("name")?, "name")?,
                    AppConfiguration {
                        client,
                        connections: BTreeMap::new(),
                    },
                );
            }
            Some(2) => {
                let app: AppName = wamn_postgres::decode_text(row.try_get("name")?, "name")?;
                configuration
                    .apps
                    .get_mut(&app)
                    .expect("connection alias references an active app")
                    .connections
                    .insert(
                        row.try_get("alias")?,
                        wamn_postgres::decode_text::<ConnectionReference, _>(
                            row.try_get("value")?,
                            "value",
                        )?,
                    );
            }
            Some(3) => {
                configuration.settings.integrations.insert(
                    row.try_get("name")?,
                    Integration {
                        version: row.try_get("version")?,
                    },
                );
            }
            _ => {}
        }
    }
    Ok(Some(configuration))
}

/// Read applied chart settings for the recorded instance, including inactive projects.
pub(crate) async fn read_applied(
    connection: &mut sqlx::PgConnection,
    triple: &Triple,
) -> Result<Option<(InstanceSuffix, AppliedProjectSettings)>, sqlx::Error> {
    let settings = sqlx::query_as::<_, (String, sqlx::types::Json<AppliedProjectSettings>)>(
        "SELECT instance_suffix, applied FROM registry.project_env
         WHERE org=$1 AND env=$2 AND project=$3 AND applied IS NOT NULL",
    )
    .bind(triple.org.as_str())
    .bind(triple.env.as_str())
    .bind(triple.project.as_str())
    .fetch_optional(connection)
    .await?;
    settings
        .map(|(instance, settings)| Ok((wamn_postgres::decode_text(instance, 0)?, settings.0)))
        .transpose()
}

/// Set the chart settings for an active instance or a retained instance during restore.
pub(crate) async fn write_applied(
    connection: &mut sqlx::PgConnection,
    triple: &Triple,
    applied: Option<&AppliedProjectSettings>,
) -> Result<(), sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "UPDATE registry.project_env SET applied=$4
         WHERE org=$1 AND env=$2 AND project=$3 AND (active OR
           (applied IS NOT NULL AND
            (applied->>'restoring' IS NOT NULL OR $4::jsonb->>'restoring' IS NOT NULL)))
         RETURNING 1",
    )
    .bind(triple.org.as_str())
    .bind(triple.env.as_str())
    .bind(triple.project.as_str())
    .bind(applied.map(sqlx::types::Json))
    .fetch_one(connection)
    .await?;
    Ok(())
}

/// Replace a deployment's settings and pins, and deactivate omitted apps in one transaction.
///
/// The caller holds the env lifecycle lock, checks placement, and binds
/// the provisioning actor. Return false if the deployment is inactive or missing.
pub async fn write(
    connection: &mut sqlx::PgConnection,
    configuration: &EnvConfiguration,
) -> Result<bool, sqlx::Error> {
    let mut transaction = connection.begin().await?;
    let c = configuration;
    let mode = c.settings.schema.mode.map(|mode| match mode {
        SchemaMode::Reset => "reset",
        SchemaMode::Migrate => "migrate",
    });
    let updated = sqlx::query(
        "UPDATE registry.project_env p SET schema_mode=COALESCE($4, \
         (SELECT CASE WHEN e.disposable THEN 'reset' ELSE 'migrate' END \
          FROM registry.env e WHERE e.org=p.org AND e.env=p.env)) \
         WHERE org=$1 AND env=$2 AND project=$3 AND p.active",
    )
    .bind(c.settings.org.as_str())
    .bind(c.settings.env.as_str())
    .bind(c.settings.project.as_str())
    .bind(mode)
    .execute(&mut *transaction)
    .await?;
    if updated.rows_affected() == 0 {
        transaction.rollback().await?;
        return Ok(false);
    }
    for (name, integration) in &c.settings.integrations {
        sqlx::query(
            "INSERT INTO registry.env_integration (org,env,name,version) VALUES ($1,$2,$3,$4) \
                     ON CONFLICT (org,env,name) DO UPDATE SET version=EXCLUDED.version",
        )
        .bind(c.settings.org.as_str())
        .bind(c.settings.env.as_str())
        .bind(name)
        .bind(integration.version)
        .execute(&mut *transaction)
        .await?;
    }
    let apps: Vec<_> = c.apps.keys().map(AppName::as_str).collect();
    sqlx::query(
        "UPDATE registry.env_app SET active=false
         WHERE org=$1 AND env=$2 AND project=$3 AND active AND NOT(app=ANY($4))",
    )
    .bind(c.settings.org.as_str())
    .bind(c.settings.env.as_str())
    .bind(c.settings.project.as_str())
    .bind(&apps)
    .execute(&mut *transaction)
    .await?;
    sqlx::query("DELETE FROM registry.env_app_connection WHERE org=$1 AND env=$2 AND project=$3")
        .bind(c.settings.org.as_str())
        .bind(c.settings.env.as_str())
        .bind(c.settings.project.as_str())
        .execute(&mut *transaction)
        .await?;
    for (name, app) in &c.apps {
        sqlx::query(
            "INSERT INTO registry.env_app \
             (org,env,project,app,client_package,client_web) \
             VALUES ($1,$2,$3,$4,$5,$6) \
             ON CONFLICT (org,env,project,app) DO UPDATE SET \
             client_package=EXCLUDED.client_package, client_web=EXCLUDED.client_web, active=true",
        )
        .bind(c.settings.org.as_str())
        .bind(c.settings.env.as_str())
        .bind(c.settings.project.as_str())
        .bind(name.as_str())
        .bind(app.client.as_ref().map(|client| client.package.as_str()))
        .bind(app.client.as_ref().map(|client| client.web.to_string()))
        .execute(&mut *transaction)
        .await?;
        for (alias, connection) in &app.connections {
            sqlx::query(
                "INSERT INTO registry.env_app_connection (org,env,project,app,alias,connection_name) \
                 VALUES ($1,$2,$3,$4,$5,$6)",
            )
            .bind(c.settings.org.as_str()).bind(c.settings.env.as_str()).bind(c.settings.project.as_str()).bind(name.as_str())
            .bind(alias).bind(connection.as_str()).execute(&mut *transaction).await?;
        }
    }
    transaction.commit().await?;
    Ok(true)
}

/// Save the environment settings after the host upgrade.
pub(crate) async fn write_env(
    connection: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    env: &wamn_registry::EnvName,
    readiness_budget_seconds: i32,
    drain_bound_seconds: i32,
    revocation_seconds: u32,
    capacity: crate::platform_env::HostCapacity,
) -> Result<(), sqlx::Error> {
    let revocation_seconds = i32::try_from(revocation_seconds)
        .map_err(|source| sqlx::Error::Encode(Box::new(source)))?;
    sqlx::query_scalar(
        "UPDATE registry.env
         SET readiness_budget_seconds=$3, drain_bound_seconds=$4, revocation_seconds=$5,
             host_pods=$6, guest_pool_size=$7
         WHERE org=$1 AND env=$2 RETURNING 1",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(readiness_budget_seconds)
    .bind(drain_bound_seconds)
    .bind(revocation_seconds)
    .bind(capacity.host_pods)
    .bind(capacity.guest_pool_size)
    .fetch_one(&mut *connection)
    .await
    .map(|_: i32| ())
}

/// Keep pending limits for projects that the Job paused.
pub(crate) async fn finish_project_applies(
    connection: &mut sqlx::PgConnection,
    org: &OrgId,
    env: &EnvName,
    capacity: crate::platform_env::HostCapacity,
    stopped: &[ProjectId],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE registry.project_env SET applied = applied - 'pending_capacity'
         WHERE org=$1 AND env=$2 AND active AND applied->'pending_capacity'=$3
         AND applied->>'restoring' IS NULL AND project <> ALL($4::text[])",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(sqlx::types::Json(capacity))
    .bind(stopped.iter().map(ProjectId::as_str).collect::<Vec<_>>())
    .execute(connection)
    .await?;
    Ok(())
}

/// Remove stale pins after all project binding writes for the environment succeed.
pub(crate) async fn retain_integrations(
    connection: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    env: &wamn_registry::EnvName,
    names: &[&str],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM registry.env_integration WHERE org=$1 AND env=$2 AND NOT(name=ANY($3))",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(names)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{AppliedProjectSettings, read, read_applied, write, write_applied, write_env};
    use crate::env::document::EnvDocument;
    use wamn_platform_install::provision_org::create_env_worker_login;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn project_configuration_keeps_applied_chart_and_env_settings() -> anyhow::Result<()> {
        let system = wamn_test_infrastructure::database::system().await?;
        let document = EnvDocument::from_json(
            br#"{"org":"acme","project":"inventory","env":"dev","target":"cloud",
                 "readiness_budget_seconds":123,"drain_bound_seconds":234,"revocation_seconds":45,
                 "apps":{}}"#,
        )?;
        let triple = document.triple();
        let settings: AppliedProjectSettings = serde_json::from_str(
            r#"{
                "database":{"instances":2,"storage":"20Gi","cpu":"1","memory":"2Gi",
                            "backup":{"cadence":"0 0 0 * * *","retention":"1w"}},
                "postgres":{"image":"example.invalid/postgres:test",
                            "backup":{"provider":"s3","endpoint":"https://storage.example.invalid",
                                      "bucket":"backups","secret":"backup-login"}},
                "archive":"wamn-pg-example","recovered_from":null,
                "nats_public_key":"fixture-public-key",
                "schemas":["receiving"]
            }"#,
        )?;
        let instance = "abcd1234".parse()?;
        crate::tests::create_projects(&system, &triple.org, [&triple.project]).await?;
        let worker = create_env_worker_login(
            &mut system.admin().await?,
            &triple.org,
            &triple.env,
            false,
            None,
        )
        .await?;
        let url = system.login_url(worker.login.as_str(), &worker.password)?;
        let mut client = wamn_postgres::connect(url.as_str()).await?;
        let mut observer =
            wamn_test_infrastructure::database::observer(&system.postgres, &system.database)
                .await?;
        let mut transaction = provisioning_transaction(&mut client).await?;
        crate::env_registry::record_project_env(
            &mut transaction,
            &triple,
            &document.settings.target,
            &instance,
            false,
            false,
        )
        .await?;
        transaction.commit().await?;
        let mut transaction = provisioning_transaction(&mut client).await?;
        write_applied(&mut transaction, &triple, Some(&settings)).await?;
        transaction.commit().await?;
        let mut transaction = provisioning_transaction(&mut client).await?;
        let stored = (321, 432, 30);
        write_env(
            &mut transaction,
            &triple.org,
            &triple.env,
            stored.0,
            stored.1,
            stored.2,
            crate::platform_env::HostCapacity {
                host_pods: 1,
                guest_pool_size: document.guest_pool_size,
            },
        )
        .await?;
        assert!(write(&mut transaction, &document.configuration()).await?);
        transaction.commit().await?;
        let applied = read(&mut observer, &triple)
            .await?
            .expect("the project was configured");
        assert_eq!(
            (
                applied.readiness_budget_seconds,
                applied.drain_bound_seconds,
                applied.revocation_seconds,
            ),
            stored
        );
        assert_eq!(applied.applied.as_ref(), Some(&settings));
        let mut transaction = provisioning_transaction(&mut client).await?;
        crate::registry::deployment::deactivate(&mut transaction, &triple).await?;
        transaction.commit().await?;
        assert_eq!(
            read_applied(&mut observer, &triple).await?,
            Some((instance.clone(), settings.clone()))
        );
        let mut transaction = provisioning_transaction(&mut client).await?;
        crate::env_registry::record_project_env(
            &mut transaction,
            &triple,
            &document.settings.target,
            &"wxyz5678".parse()?,
            false,
            false,
        )
        .await?;
        transaction.commit().await?;
        assert_eq!(
            read_applied(&mut observer, &triple).await?,
            Some((instance, settings))
        );
        Ok(())
    }
}
