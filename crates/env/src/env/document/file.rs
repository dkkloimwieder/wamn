//! Authored settings for one environment, in project execution order.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::platform_env::{HostCapacity, default_host_pods};
use crate::registry::configuration::EnvSettings;
use anyhow::{Context as _, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wamn_postgres::default_guest_pool_size;
use wamn_registry::AppName;
use wamn_registry::{EnvName, OrgId, ProjectId, Triple};

use super::plan::{default_drain_bound_seconds, default_readiness_budget_seconds};
use super::{AppSelection, EnvDocument, Integration, Schema};

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvFile {
    #[schemars(with = "String")]
    pub org: OrgId,
    #[schemars(with = "String")]
    pub env: EnvName,
    /// Whether this environment serves the org's primary domain.
    #[serde(default)]
    pub prod: bool,
    /// Whether this environment permits a schema reset.
    #[serde(default)]
    pub disposable: bool,
    #[schemars(regex(pattern = r"\S"))]
    pub target: String,
    #[serde(default = "default_readiness_budget_seconds")]
    #[schemars(range(min = 1, max = "i32::MAX"))]
    pub readiness_budget_seconds: i32,
    #[serde(default = "default_drain_bound_seconds")]
    #[schemars(range(min = 1, max = "i32::MAX"))]
    pub drain_bound_seconds: i32,
    #[schemars(range(max = "wamn_app::app_config::MAX_GRANT_CACHE_SECONDS"))]
    pub revocation_seconds: u32,
    /// Number of host pods that serve the environment. Each pod runs every application.
    #[serde(default = "default_host_pods")]
    #[schemars(range(min = 1))]
    pub host_pods: i32,
    /// Maximum guest SQL connections per host pod to each project database.
    #[serde(default = "default_guest_pool_size")]
    #[schemars(range(min = 1))]
    pub guest_pool_size: i32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: BTreeMap<String, Integration>,
    pub projects: Vec<Project>,
}

/// Retention for the two streams of a project.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EventRetention {
    #[schemars(with = "String", regex(pattern = "^(none|[1-9][0-9]{0,4}d)$"))]
    pub data_change: Retention,
    #[schemars(with = "String", regex(pattern = "^(none|[1-9][0-9]{0,4}d)$"))]
    pub topic: Retention,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
pub enum Retention {
    #[default]
    None,
    Days(std::num::NonZeroU32),
}

impl TryFrom<String> for Retention {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value == "none" {
            return Ok(Self::None);
        }
        let days = value
            .strip_suffix('d')
            .filter(|n| !n.starts_with(['0', '+']))
            .and_then(|n| n.parse::<std::num::NonZeroU32>().ok())
            .filter(|n| n.get() <= 99_999)
            .ok_or("event retention must be none or 1d through 99999d")?;
        Ok(Self::Days(days))
    }
}

impl From<Retention> for String {
    fn from(value: Retention) -> Self {
        match value {
            Retention::None => "none".into(),
            Retention::Days(days) => format!("{days}d"),
        }
    }
}

impl Retention {
    pub(crate) fn age(self) -> Option<std::time::Duration> {
        match self {
            Self::None => None,
            Self::Days(days) => Some(std::time::Duration::from_hours(u64::from(days.get()) * 24)),
        }
    }
}

/// Database sizing for one project in this environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Database {
    #[schemars(range(min = 1))]
    pub instances: u32,
    #[schemars(regex(pattern = r"\S"))]
    pub storage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(regex(pattern = r"\S"))]
    pub storage_class: Option<String>,
    #[schemars(regex(pattern = r"\S"))]
    pub cpu: String,
    #[schemars(regex(pattern = r"\S"))]
    pub memory: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<Backup>,
}

/// Base backup schedule and recovery window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Backup {
    pub enabled: bool,
    #[schemars(regex(pattern = r"^\s*\S+(\s+\S+){5}\s*$"))]
    pub cadence: String,
    #[schemars(regex(pattern = r"^[1-9][0-9]*[dwm]$"))]
    pub retention: String,
}

impl Default for Backup {
    fn default() -> Self {
        Self {
            enabled: true,
            cadence: "0 0 2 * * *".into(),
            retention: "14d".into(),
        }
    }
}

impl Backup {
    /// Settings for a project that omits database.backup.
    pub fn for_environment(prod: bool, has_destination: bool) -> Self {
        Self {
            enabled: prod && has_destination,
            ..Self::default()
        }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Project {
    #[schemars(with = "String")]
    pub name: ProjectId,
    pub database: Database,
    #[serde(default)]
    pub event_retention: EventRetention,
    #[serde(default)]
    pub schema: Schema,
    #[schemars(with = "BTreeMap<String, AppSelection>")]
    pub apps: BTreeMap<AppName, AppSelection>,
}

impl EnvFile {
    /// Read and decode an authored YAML environment.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or decoded.
    pub fn decode(path: &Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(path)?;
        serde_saphyr::from_slice(&bytes)
            .with_context(|| format!("decode environment YAML {}", path.display()))
    }

    /// Read and validate an authored YAML environment.
    pub fn compile(path: &Path) -> anyhow::Result<Self> {
        let file = Self::decode(path)?;
        file.require_valid()?;
        Ok(file)
    }

    /// Check the project, connection, and environment settings required for apply.
    pub fn require_valid(&self) -> anyhow::Result<()> {
        ensure!(self.host_pods > 0, "host_pods must be at least 1");
        ensure!(
            self.guest_pool_size > 0,
            "guest_pool_size must be at least 1"
        );
        ensure!(!self.projects.is_empty(), "environment has no projects");
        super::plan::require_settings(
            &self.target,
            self.readiness_budget_seconds,
            self.drain_bound_seconds,
            self.revocation_seconds,
            &self.connections,
        )?;
        let mut projects = BTreeSet::new();
        let mut apps = BTreeSet::new();
        for project in &self.projects {
            ensure!(
                projects.insert(&project.name),
                "duplicate project {}",
                project.name
            );
            wamn_registry::name::validate_project_env(&self.org, &project.name, &self.env)?;
            project.database.require_valid(&project.name)?;
            super::plan::require_apps(&project.apps, &self.connections)?;
            for name in project.apps.keys() {
                ensure!(apps.insert(name), "duplicate application {name}");
            }
        }
        Ok(())
    }

    /// The host pods and guest pool that every derived connection limit uses.
    pub fn host_capacity(&self) -> HostCapacity {
        HostCapacity {
            host_pods: self.host_pods,
            guest_pool_size: self.guest_pool_size,
        }
    }

    pub fn triple(&self, project: &ProjectId) -> Triple {
        Triple::new(self.org.clone(), self.env.clone(), project.clone())
    }

    /// Resolve a declared application to its project.
    pub fn app_project(&self, app: &AppName) -> anyhow::Result<&ProjectId> {
        self.projects
            .iter()
            .find(|project| project.apps.contains_key(app))
            .map(|project| &project.name)
            .with_context(|| format!("application {app} is not declared"))
    }

    /// Resolve a source-only command, which requires a single declared application.
    pub fn only_app(&self) -> anyhow::Result<&AppName> {
        let mut apps = self.projects.iter().flat_map(|project| project.apps.keys());
        let name = apps
            .next()
            .context("environment has no declared application")?;
        ensure!(
            apps.next().is_none(),
            "select an environment with one application for source publication"
        );
        Ok(name)
    }

    /// Take the named project and its shared settings.
    pub fn into_project(mut self, project: &ProjectId) -> anyhow::Result<EnvDocument> {
        let index = self
            .projects
            .iter()
            .position(|item| &item.name == project)
            .with_context(|| format!("project {project} is not declared"))?;
        let project = self.projects.swap_remove(index);
        Ok(self.project_document(project))
    }

    /// Take the project containing the named application.
    pub fn into_app(self, app: &AppName) -> anyhow::Result<EnvDocument> {
        let project = self.app_project(app)?.clone();
        self.into_project(&project)
    }

    /// Project settings in the exact order authored in YAML.
    pub fn into_projects(mut self) -> impl Iterator<Item = EnvDocument> {
        std::mem::take(&mut self.projects)
            .into_iter()
            .map(move |project| EnvDocument {
                settings: EnvSettings {
                    org: self.org.clone(),
                    project: project.name,
                    env: self.env.clone(),
                    target: self.target.clone(),
                    schema: project.schema,
                    integrations: self.connections.clone(),
                },
                readiness_budget_seconds: self.readiness_budget_seconds,
                drain_bound_seconds: self.drain_bound_seconds,
                revocation_seconds: self.revocation_seconds,
                guest_pool_size: self.guest_pool_size,
                event_retention: project.event_retention,
                database: Some(project.database),
                apps: project.apps,
            })
    }

    fn project_document(self, project: Project) -> EnvDocument {
        EnvDocument {
            settings: EnvSettings {
                org: self.org,
                project: project.name,
                env: self.env,
                target: self.target,
                schema: project.schema,
                integrations: self.connections,
            },
            readiness_budget_seconds: self.readiness_budget_seconds,
            drain_bound_seconds: self.drain_bound_seconds,
            revocation_seconds: self.revocation_seconds,
            guest_pool_size: self.guest_pool_size,
            event_retention: project.event_retention,
            database: Some(project.database),
            apps: project.apps,
        }
    }
}

impl Database {
    pub(super) fn require_valid(&self, project: &ProjectId) -> anyhow::Result<()> {
        ensure!(
            self.instances > 0
                && [&self.storage, &self.cpu, &self.memory]
                    .into_iter()
                    .all(|quantity| !quantity.trim().is_empty()),
            "project {project}: database requires instances, storage, cpu, and memory"
        );
        ensure!(
            self.storage_class
                .as_deref()
                .is_none_or(|name| !name.trim().is_empty()),
            "project {project}: database storage_class must name a storage class"
        );
        for name in self.parameters.keys() {
            crate::platform_env::require_parameter(name, project)?;
        }
        if let Some(backup) = &self.backup {
            let valid_retention =
                backup
                    .retention
                    .as_bytes()
                    .split_last()
                    .is_some_and(|(unit, number)| {
                        matches!(unit, b'd' | b'w' | b'm')
                            && number
                                .first()
                                .is_some_and(|first| matches!(first, b'1'..=b'9'))
                            && number.iter().all(u8::is_ascii_digit)
                    });
            ensure!(
                backup.cadence.split_whitespace().count() == 6 && valid_retention,
                "project {project}: database backup requires a six-field cadence and a positive retention in days, weeks, or months"
            );
        }
        Ok(())
    }
}

/// Generate the checked-in schema from the authored Serde type.
pub fn schema_json() -> serde_json::Result<String> {
    let mut schema = serde_json::to_string_pretty(&schemars::schema_for!(EnvFile))?;
    schema.push('\n');
    Ok(schema)
}
