use super::{BTreeMap, Database, Deserialize, EnvApps, Serialize, Triple, ensure};
use crate::registry::configuration::EnvSettings;
use anyhow::Context as _;
use wamn_app::app_config::MAX_GRANT_CACHE_SECONDS;

/// Environment settings for one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvDocument {
    #[serde(flatten)]
    pub settings: EnvSettings,
    /// Time to wait for the application workload to become ready.
    #[serde(default = "default_readiness_budget_seconds")]
    pub readiness_budget_seconds: i32,
    /// Time for the host to drain before shutdown.
    #[serde(default = "default_drain_bound_seconds")]
    pub drain_bound_seconds: i32,
    /// Lifetime of cached environment status, subjects, and PATs in seconds.
    /// Zero disables caching for these facts.
    pub revocation_seconds: u32,
    #[serde(default = "wamn_postgres::default_guest_pool_size")]
    pub guest_pool_size: i32,
    #[serde(default)]
    pub event_retention: super::EventRetention,
    /// Sizing from the project declaration or its applied chart settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<Database>,
    /// Application name to its selection and membership.
    #[serde(deserialize_with = "read_apps")]
    pub apps: BTreeMap<wamn_registry::AppName, AppSelection>,
}

pub use crate::registry::configuration::{ConnectionReference, Integration, Schema, SchemaMode};
pub use wamn_registry::configuration::Client;

/// An application's deployment selection and declared membership.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppSelection {
    /// Release selected for deployment.
    #[serde(skip)]
    pub current: Option<wamn_digest::Digest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<Client>,
    /// Transient membership from the verified release manifest.
    #[serde(skip)]
    pub packages: std::collections::BTreeSet<wamn_package::PackageName>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: BTreeMap<String, ConnectionReference>,
}

impl From<AppSelection> for wamn_registry::AppDefinition {
    fn from(app: AppSelection) -> Self {
        Self {
            packages: app.packages,
            connections: app
                .connections
                .into_iter()
                .map(|(alias, connection)| (alias, connection.to_string()))
                .collect(),
        }
    }
}

fn read_apps<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<wamn_registry::AppName, AppSelection>, D::Error> {
    let values = BTreeMap::<wamn_registry::AppName, serde_json::Value>::deserialize(deserializer)?;
    values
        .into_iter()
        .map(|(name, value)| {
            let selection = serde_json::from_value(value).map_err(|error| {
                serde::de::Error::custom(format!("application {name}: {error}"))
            })?;
            Ok((name, selection))
        })
        .collect()
}

impl EnvDocument {
    /// Read a document from its JSON form and require_valid every field.
    ///
    /// # Errors
    ///
    /// When a field is unknown or missing, or a value is refused.
    pub fn from_json(bytes: &[u8]) -> anyhow::Result<Self> {
        let document: Self =
            serde_json::from_slice(bytes).context("decode the environment JSON")?;
        document.require_valid()?;
        Ok(document)
    }

    pub(super) fn require_valid(&self) -> anyhow::Result<()> {
        ensure!(
            self.guest_pool_size > 0,
            "guest_pool_size must be at least 1"
        );
        wamn_registry::name::validate_project_env(
            &self.settings.org,
            &self.settings.project,
            &self.settings.env,
        )
        .context("the environment coordinate is not valid")?;
        require_settings(
            &self.settings.target,
            self.readiness_budget_seconds,
            self.drain_bound_seconds,
            self.revocation_seconds,
            &self.settings.integrations,
        )?;
        if let Some(database) = &self.database {
            database.require_valid(&self.settings.project)?;
        }
        require_apps(&self.apps, &self.settings.integrations)
    }

    /// Runtime membership excludes deployment selections.
    pub fn membership(&self) -> EnvApps {
        self.apps
            .iter()
            .map(|(name, app)| {
                (
                    name.clone(),
                    wamn_registry::AppDefinition {
                        packages: app.packages.clone(),
                        connections: app
                            .connections
                            .iter()
                            .map(|(alias, connection)| (alias.clone(), connection.to_string()))
                            .collect(),
                    },
                )
            })
            .collect()
    }

    /// The coordinate.
    pub fn triple(&self) -> Triple {
        Triple::new(
            self.settings.org.clone(),
            self.settings.env.clone(),
            self.settings.project.clone(),
        )
    }
}

pub(super) fn default_readiness_budget_seconds() -> i32 {
    600
}

pub(super) fn default_drain_bound_seconds() -> i32 {
    300
}

/// Validate fields shared across the environment.
pub(super) fn require_settings(
    target: &str,
    readiness_budget_seconds: i32,
    drain_bound_seconds: i32,
    revocation_seconds: u32,
    integrations: &BTreeMap<String, Integration>,
) -> anyhow::Result<()> {
    ensure!(!target.trim().is_empty(), "target is empty");
    ensure!(
        readiness_budget_seconds > 0,
        "readiness_budget_seconds must be positive"
    );
    ensure!(
        drain_bound_seconds > 0,
        "drain_bound_seconds must be positive"
    );
    ensure!(
        revocation_seconds <= MAX_GRANT_CACHE_SECONDS,
        "revocation_seconds must be between 0 and {MAX_GRANT_CACHE_SECONDS}"
    );
    for (name, integration) in integrations {
        ensure!(
            wamn_registry::name::valid_env_connection_name(name) && integration.version > 0,
            "integration {name} requires a valid connection name and positive version"
        );
    }
    Ok(())
}

pub(super) fn require_apps(
    apps: &BTreeMap<wamn_registry::AppName, AppSelection>,
    integrations: &BTreeMap<String, Integration>,
) -> anyhow::Result<()> {
    for (name, app) in apps {
        for (alias, connection) in &app.connections {
            ensure!(
                !alias.is_empty(),
                "application {name} has an empty connection alias"
            );
            ensure!(
                integrations.contains_key(connection.as_str()),
                "application {name} connection {alias} has no environment pin for {connection}"
            );
        }
    }
    Ok(())
}
