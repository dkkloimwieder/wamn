//! Project operations under the registry and project lifecycle locks.

#[cfg(test)]
mod capture_recovery_live;
#[path = "handler_check.rs"]
mod handler_check;
#[cfg(test)]
mod reset_live;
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
use wamn_registry::{AppName, EnvName};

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
use wamn_registry::Triple;
use wamn_release::deploy_packages::DeployPackages;
use wamn_release::release_package::{OpenedPackage, open_package_digest};

use super::{
    Platform, bindings,
    document::{EnvDocument, WorkloadRelease},
    sql, stage, write,
};
use crate::apply_package::{ApplyPackageRequest, apply_package};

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

/// Compare every live package and its pinned dependencies with the restored catalog.
pub(super) async fn required_deploys(
    platform: &Platform,
    triple: &Triple,
    owner: &str,
) -> anyhow::Result<Vec<String>> {
    let installed: BTreeMap<_, _> = env_sql_effects::installed_packages_in_database(owner)
        .await?
        .into_iter()
        .collect();
    let mut commands = Vec::new();
    for app in platform.cluster.apps(triple).await? {
        let release = super::document::workload_release(&platform.cluster, triple, &app)
            .await?
            .context("live workload has no release")?;
        let digest = release.package_digest;
        let packages = Packages::open(platform, digest).await?;
        if packages.artifacts.iter().any(|(id, artifact)| {
            installed.get(id).copied().flatten() != artifact.package_root().artifact_digest
        }) {
            commands.push(format!(
                "wamn deploy --env env.yaml --app {app} --release {digest}"
            ));
        }
    }
    Ok(commands)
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

/// Execute an application operation using its applied project document.
pub(super) async fn app(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    mut document: EnvDocument,
    name: &AppName,
    operation: App<'_>,
    journal_release: &mut Option<WorkloadRelease>,
) -> anyhow::Result<Value> {
    ensure!(
        document.apps.contains_key(name),
        "application {name} is not declared"
    );
    let mut restoring = false;
    if matches!(operation, App::Deploy { .. } | App::Apply(_)) {
        let applied = env_sql_effects::require_project_applied(system, triple).await?;
        restoring = applied.restoring.is_some();
        let capacity = env_sql_effects::host_capacity(system, &triple.org, &triple.env).await?;
        crate::platform_env::require_guest_capacity(
            &triple.project,
            &applied.database.memory,
            capacity,
        )?;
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
            let packages = Packages::open(platform, digest).await?;
            // Recovery can change the workload. Refuse the packages first.
            handler_check::require_event_package(&packages.manifests)?;
            for package in packages.manifests.values() {
                wamn_release::publish_release::deploy_runtime_schema(package, &packages.manifests)?;
            }
            let recovered = if restoring {
                let live =
                    super::document::workload_release(&platform.cluster, triple, name).await?;
                ensure!(
                    live.is_some_and(|r| r.package_digest == digest),
                    "Deploy the live release digest to finish the restore."
                );
                None
            } else {
                Some(recover_release(platform, &document, &release).await?)
            };
            let registry = platform.packages.repository(component_base).await?;
            for (package, component) in
                crate::app_chart::plan::published_components(&packages.manifests)
            {
                wamn_release::deploy_packages::validate_app_component(
                    &registry,
                    &component.image_digest,
                    &component.descriptor.component_digest,
                )
                .await
                .with_context(|| {
                    format!(
                        "validate application component {package}/{}",
                        component.descriptor.component
                    )
                })?;
            }
            let selection = document.apps.get_mut(name).expect("declared application");
            selection.current = Some(digest);
            selection.packages = packages.manifests.keys().cloned().collect();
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
            apply_sql(platform, system, triple, &connection, &owner, &packages).await?;
            env_sql_effects::create_number_sequences(project, &sequences).await?;
            let Some((deadline, readiness)) = recovered else {
                // Only the environment Job can check every Cluster before starting the host.
                return Ok(json!({"release": digest, "messages": [
                    "Migration complete. Repeat the same wamn env restore command to finish recovery."
                ]}));
            };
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
                    *journal_release = release.filter(|release| release.package_digest == digest);
                }
                Err(error) => {
                    tracing::warn!(%error, "read the deployed revision for the platform journal");
                }
            }
            Ok(json!({"release":digest}))
        }
        App::Apply(digest) => {
            let packages = Packages::open(platform, digest).await?;
            apply_sql(platform, system, triple, &connection, &owner, &packages).await?;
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
            *journal_release = Some(target);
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
    connection: &wamn_postgres::database::ConnectionConfig,
    owner: &str,
    packages: &Packages,
) -> anyhow::Result<()> {
    let order = packages.order()?;
    let installed = stage::open(
        &platform.packages,
        platform.package_artifact_base.as_deref(),
        env_sql_effects::installed_packages_in_database(owner).await?,
    )
    .await?;
    let mut current: BTreeMap<_, _> = installed
        .iter()
        .map(|(id, _, manifest)| (id, manifest))
        .collect();
    let instance = env_sql_effects::instance(system, triple).await?;
    let publication =
        wamn_registry::name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    let _warnings = {
        let mut client = wamn_postgres::connect(owner).await?;
        for (id, next) in &packages.manifests {
            require_release_capture(&mut client, current.get(id).copied(), next).await?;
        }
        check_packages(&mut client, &publication, &packages.manifests, &current).await?
    };
    env_sql_effects::check_capture_workflows(owner, &triple.env, &packages.manifests).await?;
    let migration = wamn_postgres::migration_scope::project_configuration(owner).await?;
    let paused = env_sql_effects::capture_gap_open(system, triple).await?;
    let mut result = Ok(());
    for (id, artifact) in order {
        result = apply_package(ApplyPackageRequest {
            previous: current.get(id).copied(),
            package: artifact.package_root(),
            database_url: owner.into(),
            migration_database_url: migration.clone(),
            org: triple.org.clone(),
            project: triple.project.clone(),
            env: triple.env.clone(),
        })
        .await;
        if result.is_err() {
            break;
        }
        current.insert(id, &packages.manifests[id]);
    }
    // Publish the committed packages even if a later migration failed.
    let mut invalid = Vec::new();
    let capture = async {
        let mut selection =
            PublicationSelection::from_manifests(owner, &publication, current.values().copied())
                .await?;
        if result.is_err() {
            invalid = env_sql_effects::retain_publishable_tables(
                owner,
                &selection.published,
                &mut selection.tables,
            )
            .await?;
        }
        super::release::update_capture(
            platform,
            system,
            triple,
            &instance,
            connection,
            Some(selection),
            paused,
        )
        .await
    }
    .await;
    deployment_result(result, &invalid, capture)
}

/// Check the capture and the handlers of packages before WAMN applies or resets them.
async fn check_packages(
    client: &mut sqlx::PgConnection,
    publication: &str,
    incoming: &BTreeMap<PackageName, PackageManifest>,
    installed: &BTreeMap<&PackageName, &PackageManifest>,
) -> anyhow::Result<handler_check::Warnings> {
    env_sql_effects::require_published_capture(client, publication, incoming).await?;
    handler_check::check(client, incoming, installed).await
}

fn deployment_result(
    migration: anyhow::Result<()>,
    invalid: &[String],
    capture: anyhow::Result<()>,
) -> anyhow::Result<()> {
    let Err(error) = migration else {
        return capture;
    };
    if invalid.is_empty() && capture.is_ok() {
        return Err(error);
    }
    let mut message = format!("{error:#}");
    if !invalid.is_empty() {
        message.push_str(". ");
        message.push_str(env_sql_effects::CAPTURE_REQUIREMENT);
        message.push_str(". Check these tables: ");
        message.push_str(&invalid.join(", "));
    }
    if let Err(update) = capture {
        anyhow::bail!("{message}. Capture update failed: {update:#}");
    }
    anyhow::bail!(message)
}

#[derive(Debug)]
pub(crate) struct CaptureChange {
    pub(crate) package: PackageName,
    pub(crate) model: wamn_package::manifest::source_name::SourceName,
}

impl std::fmt::Display for CaptureChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Package {} cannot change capture for model {} after creation",
            self.package, self.model
        )
    }
}

impl std::error::Error for CaptureChange {}

pub(crate) async fn require_release_capture(
    client: &mut sqlx::PgConnection,
    previous: Option<&PackageManifest>,
    next: &PackageManifest,
) -> anyhow::Result<()> {
    use crate::apply_package::entity_maps::{SchemaMove, relation_maps_sql};
    use postgres_protocol::escape::escape_identifier;
    use wamn_package::manifest::{CDC_EXCLUSION_TABLE, ENTITY_TABLE};

    let package = &next.package.id;
    let maps = relation_maps_sql(client).await?;
    if !maps.is_empty() {
        let mapped = sqlx::query_as::<_, (String, String)>(sqlx::AssertSqlSafe(format!(
            "SELECT DISTINCT map_schema, model_id FROM ({maps}) AS origins
             JOIN pg_catalog.pg_class AS relation ON relation.oid = origins.relation_oid
             WHERE package_id = $1"
        )))
        .bind(package.as_str())
        .fetch_all(&mut *client)
        .await?;
        for (from_schema, id) in mapped {
            if let Some(model) = next.models.get(id.as_str())
                && &model.owner == package
                && model.schema.as_str() != from_schema
            {
                return Err(SchemaMove {
                    relation: format!("{}.{}", model.schema, model.table),
                    from_schema,
                }
                .into());
            }
        }
    }
    if let Some(previous) = previous {
        require_same_capture(previous, next)?;
    }
    for (id, model) in &next.models {
        if &model.owner != package {
            continue;
        }
        let opposite = if model.cdc.is_none() {
            CDC_EXCLUSION_TABLE
        } else {
            ENTITY_TABLE
        };
        let schema = escape_identifier(model.schema.as_str());
        let map = format!("{schema}.{opposite}");
        // A first install can leave committed tables before either map exists.
        let present: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(&map)
            .fetch_one(&mut *client)
            .await?;
        if !present {
            continue;
        }
        let conflict: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT FROM {map} WHERE relation_oid=to_regclass($1))"
        )))
        .bind(format!(
            "{schema}.{}",
            escape_identifier(model.table.as_str())
        ))
        .fetch_one(&mut *client)
        .await?;
        ensure!(
            !conflict,
            CaptureChange {
                package: package.clone(),
                model: id.clone(),
            }
        );
    }
    Ok(())
}

fn require_same_capture(previous: &PackageManifest, next: &PackageManifest) -> anyhow::Result<()> {
    let package = &previous.package.id;
    for (id, model) in &previous.models {
        if &model.owner == package
            && let Some(replacement) = next.models.get(id)
            && &replacement.owner == package
        {
            ensure!(
                model.cdc == replacement.cdc,
                CaptureChange {
                    package: package.clone(),
                    model: id.clone(),
                }
            );
        }
    }
    Ok(())
}

pub(super) struct PublicationSelection {
    pub schemas: Vec<wamn_package::canonical_name::CanonicalName>,
    pub tables: Vec<wamn_package::package_schema::PublicationTable>,
    published: Vec<wamn_package::package_schema::PublicationTable>,
}

impl PublicationSelection {
    pub(super) async fn from_manifests<'a>(
        owner: &str,
        publication: &str,
        manifests: impl IntoIterator<Item = &'a PackageManifest>,
    ) -> anyhow::Result<Self> {
        use wamn_package::manifest::{CDC_EXCLUSION_TABLE, ENTITY_TABLE};
        use wamn_package::package_schema::{PublicationTable, captured_models};

        let mut schemas = BTreeSet::new();
        let mut candidates = BTreeMap::new();
        for manifest in manifests {
            schemas.extend(
                manifest
                    .models
                    .values()
                    .map(|model| model.schema.clone().into()),
            );
            for (id, model) in captured_models(manifest) {
                candidates
                    .entry(model.schema.as_str())
                    .or_insert_with(BTreeSet::new)
                    .insert((model.table.as_str(), model.owner.as_str(), id.as_str()));
            }
        }
        // Migrations commit before package metadata. Only send CloudNativePG
        // additions whose current OID already has its committed reader mapping.
        let mut client = wamn_postgres::connect(owner).await?;
        let mapped_schemas: Vec<(String, Vec<sqlx::postgres::types::Oid>)> = sqlx::query_as(
            "SELECT n.nspname::text, ARRAY(
                 SELECT r.prrelid FROM pg_publication_rel r
                 JOIN pg_publication p ON p.oid=r.prpubid
                 JOIN pg_class c ON c.oid=r.prrelid
                 WHERE p.pubname=$3 AND c.relnamespace=n.oid
             )
             FROM pg_namespace n
             JOIN pg_class m ON m.relnamespace=n.oid AND m.relname=$1 AND m.relkind='r'
             JOIN pg_class x ON x.relnamespace=n.oid AND x.relname=$2 AND x.relkind='r'
             ORDER BY n.nspname",
        )
        .bind(ENTITY_TABLE)
        .bind(CDC_EXCLUSION_TABLE)
        .bind(publication)
        .fetch_all(&mut client)
        .await?;
        let mut tables = Vec::new();
        let mut published = Vec::new();
        for (schema, members) in mapped_schemas {
            let models = candidates.get(schema.as_str());
            if models.is_none() && members.is_empty() {
                continue;
            }
            let quoted = postgres_protocol::escape::escape_identifier(&schema);
            let mapped: Vec<(String, String, String, bool)> =
                sqlx::query_as(sqlx::AssertSqlSafe(format!(
                    "SELECT c.relname::text, m.package_id, m.entity_id, c.oid=ANY($2)
                     FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
                     JOIN {quoted}.{ENTITY_TABLE} m ON m.relation_oid=c.oid
                     LEFT JOIN {quoted}.{CDC_EXCLUSION_TABLE} x ON x.relation_oid=c.oid
                     WHERE n.nspname=$1 AND x.relation_oid IS NULL ORDER BY c.relname"
                )))
                .bind(&schema)
                .bind(&members)
                .fetch_all(&mut client)
                .await?;
            for (name, package, entity, member) in mapped {
                if member
                    || models.is_some_and(|models| {
                        models.contains(&(name.as_str(), package.as_str(), entity.as_str()))
                    })
                {
                    let table = PublicationTable {
                        schema: schema.parse()?,
                        name: name.parse()?,
                    };
                    if member {
                        published.push(table.clone());
                    }
                    schemas.insert(table.schema.clone().into());
                    tables.push(table);
                }
            }
        }
        Ok(Self {
            schemas: schemas.into_iter().collect(),
            tables,
            published,
        })
    }
}

pub(super) async fn publication_selection(
    platform: &Platform,
    connection: &wamn_postgres::database::ConnectionConfig,
    publication: &str,
    schemas: &mut Vec<wamn_package::canonical_name::CanonicalName>,
    tables: &mut Option<Vec<wamn_package::package_schema::PublicationTable>>,
    registered: bool,
) -> anyhow::Result<()> {
    if !registered && schemas.is_empty() {
        if let Some(tables) = tables {
            tables.clear();
        }
        return Ok(());
    }
    platform.prepare_database(connection).await?;
    let owner = connection.to_json()?;
    let installed = env_sql_effects::installed_packages_in_database(&owner).await?;
    let installed = stage::open(
        &platform.packages,
        platform.package_artifact_base.as_deref(),
        installed,
    )
    .await?;
    let selection = PublicationSelection::from_manifests(
        &owner,
        publication,
        installed.iter().map(|(_, _, manifest)| manifest),
    )
    .await?;
    *schemas = selection.schemas;
    *tables = Some(selection.tables);
    Ok(())
}

/// Read the packages that a reset installs again. Refuse the reset if it cannot install them.
async fn reset_packages(
    registry: &DeployPackages,
    artifact_base: Option<&str>,
    project: &LifecycleLock,
    env: &EnvName,
    publication: &str,
) -> anyhow::Result<Packages> {
    let unfinished = env_sql_effects::unfinished_runs(project, env, None).await?;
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
    for (id, artifact, manifest) in stage::open(registry, artifact_base, installed).await? {
        packages.manifests.insert(id.clone(), manifest);
        packages.artifacts.insert(id, artifact);
    }
    packages.order()?;
    // The reset keeps the roles and the event function, so apply_sql passes the same checks later.
    check_packages(
        &mut *project.client().await,
        publication,
        &packages.manifests,
        &BTreeMap::new(),
    )
    .await?;
    Ok(packages)
}

/// Reapply the installed SQL of a disposable project under its lifecycle lock.
pub(super) async fn reset(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<Value> {
    // Reset uses the installed package digests for the entire database.
    let disposable = env_sql_effects::disposable(system, triple).await?;
    ensure!(disposable, "environment is not recorded as disposable");
    env_sql_effects::require_project_applied(system, triple).await?;
    let connection = env_sql_effects::connection(system, triple).await?;
    platform.prepare_database(&connection).await?;
    let owner = connection.to_json()?;
    let instance = env_sql_effects::instance(system, triple).await?;
    let publication =
        wamn_registry::name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    LifecycleLock::hold(
        DatabaseConnection::Direct(&owner),
        triple,
        async |project| {
            let packages = reset_packages(
                &platform.packages,
                platform.package_artifact_base.as_deref(),
                project,
                &triple.env,
                &publication,
            )
            .await?;
            super::ensure::suspend_project(platform, system, triple, None).await?;
            let migration = wamn_postgres::migration_scope::project_configuration(&owner).await?;
            env_sql_effects::reset_database(system, &owner, &migration, triple).await?;
            apply_sql(platform, system, triple, &connection, &owner, &packages).await?;
            let values = super::ensure::read_host_values(
                platform,
                system,
                &triple.org,
                &triple.env,
                &[],
                None,
            )
            .await?;
            super::release::upgrade_host(platform, &triple.org, &triple.env, &values).await?;
            Ok(json!({"reset":triple.project}))
        },
    )
    .await
}

#[cfg(test)]
mod capture_tests {
    use super::{deployment_result, env_sql_effects, require_same_capture};
    use wamn_package::manifest::CdcDisposition;
    use wamn_test_infrastructure::publish::source_manifest;

    #[tokio::test]
    #[ignore = "requires: docker"]
    async fn failed_migration_reports_key_loss_and_keeps_both_tables() -> anyhow::Result<()> {
        let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
        let url = postgres.admin_url();
        let mut db = wamn_postgres::connect(url).await?;
        sqlx::raw_sql(
            "CREATE TABLE item (id integer PRIMARY KEY);
             CREATE TABLE category (id integer PRIMARY KEY);
             CREATE PUBLICATION changes FOR TABLE item, category WITH (publish='insert,update,delete')",
        )
        .execute(&mut db)
        .await?;
        let published = env_sql_effects::published_tables(url, "changes").await?;
        sqlx::query("ALTER TABLE item DROP CONSTRAINT item_pkey")
            .execute(&mut db)
            .await?;
        let migration = sqlx::query("SELECT 1 / 0")
            .execute(&mut db)
            .await
            .unwrap_err();
        let cause = migration.to_string();
        let mut tables = env_sql_effects::published_tables(url, "changes").await?;
        let invalid =
            env_sql_effects::retain_publishable_tables(url, &published, &mut tables).await?;
        assert_eq!(tables, published);
        assert!(env_sql_effects::cdc_in_place(&mut db, "changes", &tables).await?);
        let error = deployment_result(Err(migration.into()), &invalid, Ok(()))
            .unwrap_err()
            .to_string();
        assert!(error.contains(&cause));
        assert!(error.contains("public.item"));
        assert!(!error.contains("public.category"));
        Ok(())
    }

    #[test]
    fn only_an_existing_owned_model_has_a_fixed_capture_setting() {
        let original = source_manifest();
        let mut excluded = source_manifest();
        let (id, model) = excluded.models.first_key_value().unwrap();
        let id = id.clone();
        assert_eq!(model.owner, original.package.id);
        excluded.models.get_mut(&id).unwrap().cdc = Some(CdcDisposition::Excluded);
        assert!(require_same_capture(&original, &excluded).is_err());
        assert!(require_same_capture(&excluded, &original).is_err());
        excluded.models.remove(&id);
        require_same_capture(&original, &excluded).unwrap();
        require_same_capture(&excluded, &original).unwrap();
    }
}
