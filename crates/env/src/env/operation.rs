//! Project operations under the registry and project lifecycle locks.

mod rollback;

use super::database::DatabaseConnection;
use crate::env_sql_effects;
use crate::registry::lifecycle_lock::LifecycleLock;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use wamn_app::app_config::APP_CONFIG;
use wamn_app::app_config::AppConfig;
use wamn_package::PackageName;
use wamn_registry::AppName;

use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};
use wamn_component_policy::PackageManifest;
use wamn_digest::Digest;
use wamn_kubernetes::helm::{self, Wait};
use wamn_platform_install::release_chart::bundle::SelectedChart;
use wamn_platform_install::release_chart::{
    PodRegistry, pod_registry_reference, registry_uses_http,
};
use wamn_postgres::database::ConnectionConfig;
use wamn_registry::Triple;
use wamn_release::release_package::{OpenedPackage, open_package_digest};

use super::{
    Platform, bindings,
    document::{EnvDocument, WorkloadRelease},
    sql, stage, write,
};
use crate::apply_package::{ApplyPackageRequest, PendingExclusion, apply_package};

#[derive(Debug)]
pub enum App<'a> {
    Deploy {
        digest: Digest,
        integration_base: &'a str,
        component_base: &'a str,
        chart: &'a SelectedChart,
    },
    Apply(Digest),
    Diff(Option<Digest>),
    Rollback(Option<std::num::NonZeroU32>),
    Stop,
}

struct Packages {
    manifests: BTreeMap<PackageName, PackageManifest>,
    artifacts: BTreeMap<PackageName, OpenedPackage>,
}

impl Packages {
    async fn open(platform: &Platform, top: Digest) -> anyhow::Result<Self> {
        let base = platform
            .package_artifact_base
            .as_deref()
            .context("package artifact base is absent")?;
        let registry = platform.packages.repository(base).await?;
        let mut manifests = BTreeMap::new();
        let mut artifacts = BTreeMap::new();
        let mut pins = BTreeMap::new();
        let mut pending = vec![top];
        let mut visited = BTreeSet::new();
        while let Some(digest) = pending.pop() {
            if !visited.insert(digest) {
                continue;
            }
            let (artifact, manifest) = open_package_digest(&registry, &digest).await?;
            let pins_by_alias = &manifest
                .deploy
                .as_ref()
                .context("package has no compiled deploy section")?
                .base_packages;
            ensure!(
                pins_by_alias.keys().eq(manifest.base_dependencies.keys()),
                "package {} has inconsistent base pins",
                manifest.package.id
            );
            pending.extend(pins_by_alias.values().copied());
            let id = manifest.package.id.clone();
            ensure!(
                !manifests.contains_key(&id),
                "package set selects two digests for {id}"
            );
            pins.insert(id.clone(), digest);
            artifacts.insert(id.clone(), artifact);
            manifests.insert(id, manifest);
        }
        for manifest in manifests.values() {
            let bases = &manifest
                .deploy
                .as_ref()
                .expect("verified deploy section")
                .base_packages;
            for (alias, base) in &manifest.base_dependencies {
                ensure!(
                    pins.get(&base.package) == bases.get(alias)
                        && manifests[&base.package].package.version == base.version,
                    "package {} pins the wrong artifact for base {}",
                    manifest.package.id,
                    base.package
                );
            }
        }
        Ok(Self {
            manifests,
            artifacts,
        })
    }

    fn order(&self) -> anyhow::Result<Vec<(&PackageName, &OpenedPackage)>> {
        let bases = self
            .manifests
            .iter()
            .map(|(id, manifest)| {
                (
                    id,
                    manifest
                        .base_dependencies
                        .values()
                        .map(|base| &base.package)
                        .collect(),
                )
            })
            .collect::<Vec<_>>();
        Ok(stage::apply_order(&bases)?
            .into_iter()
            .map(|index| (bases[index].0, &self.artifacts[bases[index].0]))
            .collect())
    }
}

pub(super) async fn operation_job_deadline(platform: &Platform) -> anyhow::Result<Instant> {
    let job = platform.cluster.current_job().await?;
    job_deadline(&job)
}

pub(super) fn job_deadline(job: &Value) -> anyhow::Result<Instant> {
    let start = job["status"]["startTime"]
        .as_str()
        .context("operation Job start time is absent")?;
    let start =
        chrono::DateTime::parse_from_rfc3339(start).context("invalid operation Job start time")?;
    let budget = job["spec"]["activeDeadlineSeconds"]
        .as_i64()
        .and_then(chrono::TimeDelta::try_seconds)
        .context("invalid operation Job activeDeadlineSeconds")?;
    let deadline = start
        .checked_add_signed(budget)
        .context("invalid operation Job deadline")?;
    let now = Instant::now();
    let remaining = (deadline.to_utc() - chrono::Utc::now())
        .to_std()
        .context("operation Job deadline elapsed")?;
    now.checked_add(remaining)
        .context("invalid operation Job deadline")
}

async fn recover_release(
    platform: &Platform,
    document: &EnvDocument,
    release: &str,
) -> anyhow::Result<(Instant, Duration)> {
    let deadline = operation_job_deadline(platform).await?;
    let readiness = Duration::from_secs(u64::try_from(document.readiness_budget_seconds)?);
    let namespace = helm::org_release_namespace(&platform.cluster.namespace);
    let wait = Wait::WatcherUntil {
        deadline,
        readiness,
    };
    timeout_at(
        deadline,
        helm::recover_pending(&platform.cluster, &namespace, release, wait),
    )
    .await
    .with_context(|| {
        format!("operation Job deadline reached recovering {namespace}/{release}")
    })??;
    Ok((deadline, readiness))
}

#[derive(Default)]
pub(super) struct Outcome {
    pub release: Option<WorkloadRelease>,
    pub capture: Option<CaptureChange>,
}

pub(super) struct CaptureChange {
    exclusions: Vec<PendingExclusion>,
    remove: bool,
}

impl CaptureChange {
    pub async fn finish(
        self,
        platform: &Platform,
        system: &LifecycleLock,
        triple: &Triple,
    ) -> anyhow::Result<()> {
        let connection = env_sql_effects::connection(system, triple).await?;
        let owner = connection.to_json()?;
        LifecycleLock::hold(DatabaseConnection::Direct(&owner), triple, async |_| {
            let instance = env_sql_effects::instance(system, triple).await?;
            let publication = wamn_registry::name::cdc_object_name(
                &triple.org,
                &triple.project,
                &triple.env,
                &instance,
            );
            let applied = env_sql_effects::require_project_applied(system, triple).await?;
            let mut client = wamn_postgres::connect(&owner).await?;
            env_sql_effects::finish_exclusions(
                &mut client,
                (!applied.schemas.is_empty()).then_some(publication.as_str()),
                &self.exclusions,
            )
            .await?;
            drop(client);
            if self.remove {
                super::release::apply_capture(platform, system, triple, &connection, Vec::new())
                    .await?;
            }
            Ok(())
        })
        .await
    }
}

/// Execute an application operation using its applied project document.
pub(super) async fn app(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    mut document: EnvDocument,
    name: &AppName,
    operation: App<'_>,
    outcome: &mut Outcome,
) -> anyhow::Result<Value> {
    ensure!(
        document.apps.contains_key(name),
        "application {name} is not declared"
    );
    if matches!(operation, App::Deploy { .. } | App::Apply(_)) {
        env_sql_effects::require_project_applied(system, triple).await?;
    }
    let connection = env_sql_effects::connection(system, triple).await?;
    platform.prepare_database(&connection).await?;
    let owner = connection.to_json()?;
    let release = wamn_registry::resource_names::app_release_name(
        &triple.org,
        &triple.project,
        &triple.env,
        name,
    );
    let connection_mode = if matches!(operation, App::Deploy { .. }) {
        DatabaseConnection::Wait {
            input: &owner,
            database: &connection.database,
        }
    } else {
        DatabaseConnection::Direct(&owner)
    };
    LifecycleLock::hold(connection_mode, triple, async |project| match operation {
        App::Deploy {
            digest,
            integration_base,
            component_base,
            chart,
        } => {
            let (deadline, readiness) = recover_release(platform, &document, &release).await?;
            let packages = Packages::open(platform, digest).await?;
            let selection = document.apps.get_mut(name).expect("declared application");
            selection.current = Some(digest);
            selection.packages = packages.manifests.keys().cloned().collect();
            let platform_domain = env_sql_effects::platform_domain(system).await?;
            let bindings =
                bindings::analyse(system, project, &document, packages.manifests.values()).await?;
            let mut values = write::release_values(
                &document,
                &platform.cluster.namespace,
                name,
                &packages.manifests,
                &digest,
                &bindings,
                integration_base,
                component_base,
            )?;
            values["workloadNetwork"] = serde_json::to_value(&platform.workload_network)?;
            let pod_registry = platform.pod_registry.as_ref();
            use_pod_registry(chart, &mut values, pod_registry)?;
            for image in write::workload_images(&values, chart)? {
                ensure!(image.contains('/'), "image {image} is missing its registry");
                let insecure_registry = registry_uses_http(image, pod_registry);
                platform
                    .packages
                    .require_image(image, insecure_registry)
                    .await?;
            }
            let app = app_config(&values)?;
            let sequences =
                stage::sequence_defaults(&document.membership(), packages.manifests.values())?;
            env_sql_effects::check_workflows(project, &app).await?;
            outcome.capture = apply_sql(platform, system, triple, &connection, &packages).await?;
            env_sql_effects::materialize_app_principals(
                &platform_domain,
                &owner,
                &wamn_registry::project_env_key(&triple.org, &triple.project, &triple.env),
                &packages.manifests,
            )
            .await?;
            env_sql_effects::create_number_sequences(project, &sequences).await?;
            super::release::apply_app(
                &platform.cluster,
                chart.directory(),
                &release,
                &values,
                deadline,
                readiness,
            )
            .await?;
            match super::document::workload_release(&platform.cluster, triple, name).await {
                Ok(release) => {
                    outcome.release = release.filter(|release| release.package_digest == digest);
                }
                Err(error) => {
                    tracing::warn!(%error, "read the deployed revision for the platform journal");
                }
            }
            Ok(json!({"release":digest}))
        }
        App::Apply(digest) => {
            let packages = Packages::open(platform, digest).await?;
            outcome.capture = apply_sql(platform, system, triple, &connection, &packages).await?;
            Ok(json!({"release":digest}))
        }
        App::Diff(digest) => {
            let digest = if let Some(digest) = digest {
                digest
            } else {
                super::document::workload_release(&platform.cluster, triple, name)
                    .await?
                    .context("application has no deployed package")?
                    .package_digest
            };
            let packages = Packages::open(platform, digest).await?;
            let candidates = packages
                .order()?
                .into_iter()
                .map(|(_, artifact)| sql::schema::Candidate::source(artifact.package_root()))
                .collect::<Result<Vec<_>, _>>()?;
            let key = wamn_registry::project_env_key(&triple.org, &triple.project, &triple.env);
            let state = sql::schema::database_state(&owner, &key).await?;
            let diff =
                sql::schema::plan(&document, name, Some(digest), &candidates, &state).await?;
            Ok(serde_json::to_value(diff)?)
        }
        App::Rollback(revision) => {
            let (deadline, readiness) = recover_release(platform, &document, &release).await?;
            let (revision, manifest) = platform
                .cluster
                .rollback_manifest(&release, revision)
                .await?;
            let (target, app) = rollback::read_app(
                &manifest,
                &platform.cluster.namespace,
                &crate::app_chart::plan::workload_name(&release),
                revision,
            )?;
            let digest = target.package_digest;
            outcome.release = Some(target);
            env_sql_effects::check_workflows(project, &app).await?;
            platform
                .cluster
                .rollback(&release, revision, &manifest, deadline, readiness)
                .await?;
            Ok(json!({"release":digest,"revision":revision}))
        }
        App::Stop => {
            super::drain::stop(platform, project, &triple.env, name, &release).await?;
            Ok(json!({"stopped":name}))
        }
    })
    .await
}

/// Apply the pod-local registry references for an application deployment.
pub fn use_pod_registry(
    chart: &SelectedChart,
    values: &mut Value,
    pod_registry: Option<&PodRegistry>,
) -> anyhow::Result<()> {
    if pod_registry.is_none() {
        return Ok(());
    }
    if let Cow::Owned(image) = pod_registry_reference(chart.image("ingress")?, pod_registry) {
        values["platform"]["roles"]["ingress"]["image"] = image.into();
    }
    if let Cow::Owned(image) = pod_registry_reference(chart.image("workflow")?, pod_registry) {
        values["platform"]["workflow"]["image"] = image.into();
    }
    for component in values["components"]
        .as_array_mut()
        .expect("release values contain a component list")
    {
        if let Value::String(image) = &mut component["image"]
            && let Cow::Owned(pod_image) = pod_registry_reference(image, pod_registry)
        {
            *image = pod_image;
        }
    }
    Ok(())
}

fn app_config(values: &Value) -> anyhow::Result<AppConfig> {
    let text = values["route"]["config"][APP_CONFIG]
        .as_str()
        .context("release has no wamn.app configuration")?;
    Ok(serde_json::from_str(text)?)
}

async fn apply_sql(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    connection: &ConnectionConfig,
    packages: &Packages,
) -> anyhow::Result<Option<CaptureChange>> {
    let owner = connection.to_json()?;
    let order = packages.order()?;
    env_sql_effects::check_capture_workflows(&owner, &triple.env, &packages.manifests).await?;
    let installed = env_sql_effects::installed_packages_in_database(&owner).await?;
    let installed = stage::open(
        platform,
        installed
            .into_iter()
            .filter(|(id, _)| !packages.manifests.contains_key(id)),
    )
    .await?;
    let schemas = wamn_package::package_schema::publication_schemas(
        installed
            .iter()
            .map(|(_, _, manifest)| manifest)
            .chain(packages.manifests.values()),
    );
    let remove = schemas.is_empty();
    if !remove {
        super::release::apply_capture(platform, system, triple, connection, schemas).await?;
    }
    let migration = wamn_postgres::migration_scope::project_configuration(&owner).await?;
    let mut exclusions = Vec::new();
    for (_, artifact) in order {
        exclusions.extend(
            apply_package(ApplyPackageRequest {
                package: artifact.package_root(),
                database_url: owner.clone(),
                migration_database_url: migration.clone(),
                org: triple.org.clone(),
                project: triple.project.clone(),
                env: triple.env.clone(),
            })
            .await?,
        );
    }
    Ok((remove || !exclusions.is_empty()).then_some(CaptureChange { exclusions, remove }))
}

/// Reapply the installed SQL of a disposable project under its lifecycle lock.
pub(super) async fn reset(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    outcome: &mut Outcome,
) -> anyhow::Result<Value> {
    // Reset uses the installed package digests for the entire database.
    let disposable = env_sql_effects::disposable(system, triple).await?;
    ensure!(disposable, "environment is not recorded as disposable");
    env_sql_effects::require_project_applied(system, triple).await?;
    let connection = env_sql_effects::connection(system, triple).await?;
    platform.prepare_database(&connection).await?;
    let owner = connection.to_json()?;
    LifecycleLock::hold(
        DatabaseConnection::Direct(&owner),
        triple,
        async |project| {
            let unfinished = env_sql_effects::unfinished_runs(project, &triple.env, None).await?;
            ensure!(
                unfinished.is_empty(),
                "{}",
                super::drain::describe(&unfinished)
            );
            let installed = env_sql_effects::installed_packages(project).await?;
            let mut packages = Packages {
                manifests: BTreeMap::new(),
                artifacts: BTreeMap::new(),
            };
            for (id, artifact, manifest) in stage::open(platform, installed).await? {
                packages.manifests.insert(id.clone(), manifest);
                packages.artifacts.insert(id, artifact);
            }
            packages.order()?;
            super::ensure::suspend_project(platform, system, triple, None).await?;
            let migration = wamn_postgres::migration_scope::project_configuration(&owner).await?;
            env_sql_effects::reset_database(system, &owner, &migration, triple).await?;
            outcome.capture = apply_sql(platform, system, triple, &connection, &packages).await?;
            let applied = env_sql_effects::require_project_applied(system, triple).await?;
            if !applied.schemas.is_empty() {
                crate::capture_sql::restore_reader_access(
                    &owner,
                    &applied.schemas,
                    &connection.database,
                )
                .await?;
            }
            let values = super::ensure::read_host_values(
                platform,
                system,
                &triple.org,
                &triple.env,
                None,
                None,
            )
            .await?;
            super::release::upgrade_host(platform, &triple.org, &triple.env, &values).await?;
            Ok(json!({"reset":triple.project}))
        },
    )
    .await
}
