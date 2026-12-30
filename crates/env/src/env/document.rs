//! Authored YAML environments and their applied project settings.

mod file;
pub(super) mod plan;

pub use file::{Backup, Database, EnvFile, EventRetention, Project, schema_json};

use crate::env_sql_effects;
use crate::registry::{
    configuration::{AppConfiguration, EnvConfiguration},
    lifecycle_lock::LifecycleLock,
};
use std::collections::BTreeMap;

use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use wamn_kubernetes::Target;
use wamn_kubernetes::web_release::{PACKAGE_DIGEST_ANNOTATION, RELEASE_REVISION_ANNOTATION};
use wamn_registry::EnvApps;
use wamn_registry::Triple;

pub use plan::{AppSelection, EnvDocument};

pub use plan::Client;

pub use plan::Integration;

pub use plan::{Schema, SchemaMode};

impl EnvDocument {
    /// Read applied configuration by coordinate from the registry.
    pub(super) async fn read(system: &LifecycleLock, triple: &Triple) -> anyhow::Result<Self> {
        let configuration = env_sql_effects::read_locked_configuration(system, triple)
            .await?
            .with_context(|| format!("environment {triple} has no applied configuration"))?;
        let document = Self::from_configuration(configuration);
        document.require_valid()?;
        Ok(document)
    }

    /// All project applications with their configured web clients.
    pub fn app_clients(&self) -> impl Iterator<Item = (&wamn_registry::AppName, &Option<Client>)> {
        self.apps.iter().map(|(name, app)| (name, &app.client))
    }

    /// Applied settings exclude package membership, which comes from the selected release.
    pub fn configuration(&self) -> EnvConfiguration {
        EnvConfiguration {
            settings: self.settings.clone(),
            readiness_budget_seconds: self.readiness_budget_seconds,
            drain_bound_seconds: self.drain_bound_seconds,
            revocation_seconds: self.revocation_seconds,
            guest_pool_size: self.guest_pool_size,
            applied: None,
            apps: self
                .apps
                .iter()
                .map(|(name, app)| {
                    (
                        name.clone(),
                        AppConfiguration {
                            client: app.client.clone(),
                            connections: app.connections.clone(),
                        },
                    )
                })
                .collect(),
        }
    }

    fn from_configuration(configuration: EnvConfiguration) -> Self {
        Self {
            settings: configuration.settings,
            readiness_budget_seconds: configuration.readiness_budget_seconds,
            drain_bound_seconds: configuration.drain_bound_seconds,
            revocation_seconds: configuration.revocation_seconds,
            guest_pool_size: configuration.guest_pool_size,
            event_retention: configuration
                .applied
                .as_ref()
                .map_or_else(EventRetention::default, |p| p.event_retention),
            database: configuration.applied.map(|applied| applied.database),
            apps: configuration
                .apps
                .into_iter()
                .map(|(name, app)| {
                    (
                        name,
                        AppSelection {
                            client: app.client,
                            connections: app.connections,
                            current: None,
                            packages: std::collections::BTreeSet::new(),
                        },
                    )
                })
                .collect(),
        }
    }
}

/// The release metadata rendered on an application's WorkloadDaemonSet.
#[derive(Debug)]
pub struct WorkloadRelease {
    pub package_digest: wamn_digest::Digest,
    pub revision: u32,
}

/// Observe the current package and Helm revision through the workload reader.
pub async fn workload_release(
    cluster: &Target,
    triple: &Triple,
    app: &wamn_registry::AppName,
) -> anyhow::Result<Option<WorkloadRelease>> {
    cluster
        .workload_annotations(triple, app)
        .await?
        .as_ref()
        .map(|annotations| release_annotations(Some(annotations)))
        .transpose()
}

pub(crate) fn release_annotations(
    annotations: Option<&BTreeMap<String, String>>,
) -> anyhow::Result<WorkloadRelease> {
    let annotation = |key| {
        annotations
            .and_then(|values| values.get(key))
            .map(String::as_str)
    };
    let package_digest = annotation(PACKAGE_DIGEST_ANNOTATION)
        .context("application workload has no package digest")?
        .parse()
        .context("invalid application workload package digest")?;
    let revision = annotation(RELEASE_REVISION_ANNOTATION)
        .context("application workload has no Helm revision")?
        .parse()
        .context("invalid application workload Helm revision")?;
    ensure!(
        revision > 0,
        "application workload Helm revision must be positive"
    );
    Ok(WorkloadRelease {
        package_digest,
        revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn configuration() -> Value {
        json!({"org":"acme","project":"wms","env":"prod","target":"cloud",
            "revocation_seconds":60,"schema":{"mode":"reset"},
            "apps":{"wms":{
                "connections":{"erp":"shared-erp"},
                "client":{"package":"wamn_wms","web":format!("sha256:{:064x}",1)}}},
            "integrations":{"shared-erp":{"version":1}}})
    }

    #[test]
    fn applied_document_preserves_a_disabled_grant_cache() -> anyhow::Result<()> {
        let mut input = configuration();
        input["revocation_seconds"] = 0.into();
        let document = EnvDocument::from_json(&serde_json::to_vec(&input)?)?;
        let applied = EnvDocument::from_configuration(document.configuration());
        assert_eq!(applied.revocation_seconds, 0);
        Ok(())
    }

    #[test]
    fn decode_accepts_an_environment_without_projects() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("env.yaml");
        std::fs::write(
            &path,
            "\
org: dkk
env: prod
prod: true
target: cloud
revocation_seconds: 60
projects: []
",
        )?;

        let file = EnvFile::decode(&path)?;
        assert_eq!(file.org.as_str(), "dkk");
        assert_eq!(file.env.as_str(), "prod");
        assert!(file.prod);
        assert!(file.projects.is_empty());
        assert!(EnvFile::compile(&path).is_err());
        Ok(())
    }

    #[test]
    fn decode_requires_database_for_each_project() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("env.yaml");
        std::fs::write(
            &path,
            "\
org: acme
env: dev
target: cloud
revocation_seconds: 60
projects:
  - name: billing
    apps: {}
",
        )?;

        assert!(EnvFile::decode(&path).is_err());
        Ok(())
    }

    #[test]
    fn project_event_retention() -> anyhow::Result<()> {
        let project = |settings: &str| -> anyhow::Result<Project> {
            Ok(serde_saphyr::from_str(&format!(
                "name: billing\ndatabase: {{instances: 1, storage: 2Gi, cpu: 100m, memory: 256Mi}}\napps: {{}}\n{settings}"
            ))?)
        };
        assert_eq!(project("")?.event_retention, EventRetention::default());
        for days in [1, 7, 99_999] {
            let settings = format!("event_retention: {{topic: {days}d}}");
            let parsed = project(&settings)?.event_retention;
            assert_eq!(parsed.data_change.age(), None);
            assert_eq!(
                parsed.topic.age(),
                Some(std::time::Duration::from_hours(days * 24))
            );
            assert_eq!(
                serde_json::from_value::<EventRetention>(serde_json::to_value(parsed)?)?,
                parsed
            );
        }
        for invalid in [
            "0d", "01d", "+1d", "-1d", "1.5d", "1w", "100000d", "1", "null",
        ] {
            assert!(project(&format!("event_retention: {{data_change: {invalid}}}")).is_err());
        }
        assert!(project("event_retention: {other: none}").is_err());
        Ok(())
    }

    #[test]
    fn backup_defaults_and_validation() -> anyhow::Result<()> {
        let backup: Backup = serde_json::from_value(json!({}))?;
        assert!(backup.enabled);
        assert_eq!(backup.cadence, "0 0 2 * * *");
        assert_eq!(backup.retention, "14d");
        let project = "billing".parse()?;
        for (cadence, retention, valid) in [
            ("0 0 2 * * *", "1w", true),
            ("0 2 * * *", "14d", false),
            ("0 0 2 * * * *", "14d", false),
            ("0 0 2 * * *", "0d", false),
        ] {
            let database: Database = serde_json::from_value(json!({
                "instances": 1, "storage": "2Gi", "cpu": "100m", "memory": "256Mi",
                "backup": {"enabled": false, "cadence": cadence, "retention": retention}
            }))?;
            assert_eq!(database.require_valid(&project).is_ok(), valid);
        }
        Ok(())
    }

    #[test]
    fn project_documents_keep_their_own_database_sizing() -> anyhow::Result<()> {
        let billing = json!({"instances": 1, "storage": "2Gi", "cpu": "100m", "memory": "256Mi"});
        let shipping = json!({
            "instances": 3, "storage": "20Gi", "cpu": "500m", "memory": "1Gi",
            "backup": {"cadence": "0 0 0 * * *", "retention": "1w"}
        });
        let file: EnvFile = serde_json::from_value(json!({
            "org": "acme", "env": "dev", "target": "cloud", "revocation_seconds": 60,
            "projects": [
                {"name": "billing", "database": billing, "apps": {}},
                {"name": "shipping", "database": shipping, "apps": {}}
            ]
        }))?;
        let sizing = file
            .into_projects()
            .map(|project| (project.settings.project, project.database))
            .collect::<Vec<_>>();
        assert_eq!(
            sizing,
            vec![
                ("billing".parse()?, Some(serde_json::from_value(billing)?)),
                ("shipping".parse()?, Some(serde_json::from_value(shipping)?)),
            ]
        );
        Ok(())
    }
}
