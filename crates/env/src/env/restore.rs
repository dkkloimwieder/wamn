//! Restore one project under the environment lifecycle lock.
use super::{
    Platform, broker, capture_gap, document, ensure as resources, operation, refresh, release,
    worker::{Operation, RestoreRequest},
};
use crate::{
    env_sql_effects as sql,
    registry::{
        configuration::{AppliedProjectSettings, Recovery, RestorePhase, Restoring},
        lifecycle_lock::LifecycleLock,
    },
};
use anyhow::{Context as _, ensure};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::Instant;
use wamn_identity_protocol::nats::UserPurpose;
use wamn_kubernetes::helm::{self, Wait};
use wamn_postgres::database::connection_for;
use wamn_registry::{EnvName, OrgId, Triple, instance_suffix::InstanceSuffix, name};

fn require_cluster(org: &OrgId, env: &EnvName, project: &str, present: bool) -> anyhow::Result<()> {
    ensure!(
        present,
        "Missing database Cluster for {org}/{env}/{project}. Run wamn env restore {org}/{env} --project {project}. Without a backup, run wamn env deactivate-project {org}/{env}/{project} --data."
    );
    Ok(())
}

fn require_available(
    org: &OrgId,
    env: &EnvName,
    project: &str,
    available: bool,
) -> anyhow::Result<()> {
    ensure!(
        available,
        "Restore in progress. Run wamn env restore {org}/{env} --project {project}."
    );
    Ok(())
}

// Check retained deployments before reservation can reactivate them.
pub(super) async fn check_clusters(
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    selected: &[&str],
    exists: impl AsyncFn(&str) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    missing_clusters(lock, org, env, selected, None, exists).await?;
    Ok(())
}

pub(super) async fn missing_clusters(
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    selected: &[&str],
    restoring_project: Option<&str>,
    exists: impl AsyncFn(&str) -> anyhow::Result<bool>,
) -> anyhow::Result<Vec<String>> {
    let rows = sqlx::query_as::<_, (String, String, bool, bool)>(
        "SELECT d.project, d.instance_suffix, r.project IS NOT NULL, d.applied->>'restoring' IS NOT NULL
         FROM registry.project_env d LEFT JOIN registry.event_reader r USING (org, env, project)
         JOIN registry.project p ON (p.org,p.id)=(d.org,d.project)
         WHERE d.org=$1 AND d.env=$2 AND
            ((d.active AND CASE WHEN $4::text IS NULL THEN d.applied->>'restoring' IS NULL
                                ELSE p.active AND d.project <> $4 END)
             OR d.project=ANY($3::text[]))
         ORDER BY d.project"
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(selected)
    .bind(restoring_project)
    .fetch_all(&mut *lock.client().await)
    .await?;
    let mut missing = Vec::new();
    for (project, suffix, registered, restoring) in rows {
        if restoring_project.is_none() {
            require_available(org, env, &project, !restoring)?;
        }
        if registered {
            let database =
                name::project_env_database_name(org, &project.parse()?, env, &suffix.parse()?);
            let present = exists(&name::project_cluster(&database)).await?;
            if restoring_project.is_none() {
                require_cluster(org, env, &project, present)?;
            } else if !present {
                missing.push(project);
            }
        }
    }
    Ok(missing)
}

async fn other_missing_projects(
    platform: &Platform,
    lock: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<Vec<String>> {
    missing_clusters(
        lock,
        &triple.org,
        &triple.env,
        &[],
        Some(triple.project.as_str()),
        async |cluster| platform.cluster.database_cluster_exists(cluster).await,
    )
    .await
}

pub(super) async fn check_operation(
    platform: &Platform,
    lock: &LifecycleLock,
    triple: &Triple,
    operation: Operation,
) -> anyhow::Result<()> {
    let (org, env, project) = (&triple.org, &triple.env, triple.project.as_str());
    if let Some((_, applied)) = sql::read_project_applied(lock, triple).await?
        && let Some(state) = applied.restoring
    {
        require_available(
            org,
            env,
            project,
            state.phase == RestorePhase::AwaitingDeploy && matches!(operation, Operation::Deploy),
        )?;
    }
    if sql::capture_registration(lock, triple).await?.is_some() {
        let connection = sql::connection(lock, triple).await?;
        require_cluster(
            org,
            env,
            project,
            platform
                .cluster
                .database_cluster_exists(&name::project_cluster(&connection.database))
                .await?,
        )?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    first_recoverability_point: Option<DateTime<Utc>>,
    last_successful_backup_time: Option<DateTime<Utc>>,
}

impl Window {
    fn covers(&self, target: Option<DateTime<Utc>>) -> bool {
        match target {
            Some(time) => self
                .first_recoverability_point
                .is_some_and(|first| first <= time),
            None => self.last_successful_backup_time.is_some(),
        }
    }
}

fn recovery_windows(mut status: Value) -> anyhow::Result<BTreeMap<String, Window>> {
    match status.get_mut("serverRecoveryWindow") {
        Some(value) if !value.is_null() => {
            serde_json::from_value(value.take()).context("read backup times")
        }
        _ => Ok(BTreeMap::new()),
    }
}

fn unfinished(state: &Restoring) -> bool {
    matches!(
        state.phase,
        RestorePhase::Recovering | RestorePhase::AwaitingDeploy
    )
}

fn require_status(previous: Option<&Restoring>, status: Option<&Value>) -> anyhow::Result<()> {
    ensure!(
        status.is_some() || previous.is_some_and(unfinished),
        "The existing Cluster has no backup status."
    );
    Ok(())
}

fn check_source(state: &Restoring, status: Option<Value>) -> anyhow::Result<()> {
    require_status(Some(state), status.as_ref())?;
    let Some(status) = status else {
        return Ok(());
    };
    let windows = recovery_windows(status)?;
    let source = &state.source;
    ensure!(
        windows
            .get(&source.archive)
            .map_or(unfinished(state), |window| window
                .covers(source.target_time)),
        "The saved archive has no usable base backup."
    );
    Ok(())
}

// The 40-byte Cluster name leaves 23 bytes for "-r" and the UTC start time.
const ARCHIVE_TIME: &str = "%Y%m%dt%H%M%S%6f";

fn new_archive(cluster: &str, last: &str, now: DateTime<Utc>) -> anyhow::Result<String> {
    let archive = format!("{cluster}-r{}", now.format(ARCHIVE_TIME));
    ensure!(
        archive.as_str() > last,
        "The clock is behind the start of the last archive. Repeat the command later."
    );
    Ok(archive)
}

fn archive_start(cluster: &str, archive: &str) -> Option<NaiveDateTime> {
    if archive == cluster {
        return Some(NaiveDateTime::MIN);
    }
    let start = archive.strip_prefix(cluster)?.strip_prefix("-r")?;
    NaiveDateTime::parse_from_str(start, ARCHIVE_TIME).ok()
}

fn plan(
    cluster: &str,
    current: &str,
    previous: Option<&Restoring>,
    to: Option<DateTime<Utc>>,
    status: Option<Value>,
    now: DateTime<Utc>,
) -> anyhow::Result<Restoring> {
    ensure!(
        to.is_none_or(|time| time <= now),
        "The recovery target is in the future. Current time is {now}."
    );
    let last = previous.map_or(current, |state| state.archive.as_str());
    let previous = previous.filter(|state| state.phase != RestorePhase::Finishing);
    let retry = previous.filter(|state| unfinished(state));
    let current = retry.map_or(current, |state| state.source.archive.as_str());
    let current_start = archive_start(cluster, current).context("invalid project archive name")?;
    let windows = status.map(recovery_windows).transpose()?;
    let (source, start) = if let Some(target) = to {
        let unfinished = retry
            .map(|state| {
                archive_start(cluster, &state.first_unfinished_archive)
                    .context("invalid first unfinished archive name")
            })
            .transpose()?;
        windows
            .iter()
            .flat_map(BTreeMap::keys)
            .filter_map(|name| Some((name.as_str(), archive_start(cluster, name)?)))
            .chain([(current, current_start)])
            .filter(|(_, start)| {
                *start <= target.naive_utc() && unfinished.is_none_or(|first| *start < first)
            })
            .max_by_key(|(_, start)| *start)
            .context("No known archive started at or before the recovery target.")?
    } else {
        (current, current_start)
    };
    if let Some(windows) = &windows {
        let window = windows.get(source);
        if !window.map_or(retry.is_some(), |window| window.covers(to)) {
            if to.is_none() {
                anyhow::bail!("The current archive has no successful base backup.");
            }
            let description = if source == cluster {
                format!("{source} is the first archive.")
            } else {
                format!("Archive {source} started at {}.", start.and_utc())
            };
            if let Some(first) = window.and_then(|window| window.first_recoverability_point) {
                anyhow::bail!("{description} The first possible recovery time is {first}.");
            }
            anyhow::bail!("{description} No base backup exists yet.");
        }
    }
    let archive = new_archive(cluster, last, now)?;
    Ok(Restoring {
        source: Recovery {
            archive: source.to_owned(),
            target_time: to,
        },
        first_unfinished_archive: retry
            .map_or(&archive, |state| &state.first_unfinished_archive)
            .clone(),
        archive,
        phase: if retry.is_some() {
            RestorePhase::Recovering
        } else {
            RestorePhase::Live
        },
        writes_at_risk: previous.is_some_and(|r| r.writes_at_risk),
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Start,
    Replace,
    Wait,
    Deploy,
}

fn action(previous: Option<&Restoring>, to: Option<DateTime<Utc>>, live: Option<&str>) -> Action {
    match previous {
        None => Action::Start,
        Some(state) if state.source.target_time != to => Action::Start,
        Some(state) if live != Some(state.archive.as_str()) => Action::Replace,
        Some(state) => match state.phase {
            RestorePhase::AwaitingDeploy | RestorePhase::Finishing => Action::Deploy,
            RestorePhase::Live | RestorePhase::Recovering => Action::Wait,
        },
    }
}

fn archive_live(action: &Action, deleting: Option<bool>, previous: Option<&Restoring>) -> bool {
    let Some(deleting) = deleting else {
        return false;
    };
    // The earlier attempt handled the last writes before starting deletion.
    matches!(action, Action::Start | Action::Replace)
        && !previous.is_some_and(unfinished)
        && !(deleting && previous.is_some_and(|state| state.phase == RestorePhase::Live))
}

fn replace(cluster: &str, state: &mut Restoring, now: DateTime<Utc>) -> anyhow::Result<()> {
    state.archive = new_archive(cluster, &state.archive, now)?;
    // Do not allow a deploy while rebuilding a lost recovery.
    if state.phase != RestorePhase::Live {
        state.phase = RestorePhase::Recovering;
    }
    Ok(())
}

// Allow the archiver to retry before refusing replacement.
const ARCHIVE_WAIT: Duration = Duration::from_secs(180);
const ARCHIVE_FAILURE: &str =
    "WAL archiving failed. A confirmed restore requires a working archive or a deleted Cluster.";

async fn archive_writes(database: &mut sqlx::PgConnection, bound: Duration) -> anyhow::Result<()> {
    tokio::time::timeout(bound, async {
        // Give recovery a commit record even on an idle database.
        let mut tx = sqlx::Connection::begin(database).await?;
        sqlx::query("SELECT pg_current_xact_id()")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let segment: String =
            sqlx::query_scalar("SELECT pg_walfile_name(pg_current_wal_insert_lsn())")
                .fetch_one(&mut *database)
                .await?;
        sqlx::query("SELECT pg_switch_wal()")
            .execute(&mut *database)
            .await?;
        loop {
            let archived: bool = sqlx::query_scalar(
                r#"SELECT COALESCE(length(last_archived_wal) = 24
                    AND left(last_archived_wal, 8) = left($1, 8)
                    AND last_archived_wal COLLATE "C" >= $1, false)
                   FROM pg_stat_archiver"#,
            )
            .bind(&segment)
            .fetch_one(&mut *database)
            .await?;
            if archived {
                return anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "WAL archive wait expired"))?
}

async fn archive_before_restore(
    platform: &Platform,
    connection: &wamn_postgres::database::ConnectionConfig,
    confirmed: bool,
    deadline: Instant,
) -> anyhow::Result<bool> {
    platform.prepare_database(connection).await?;
    let mut database = match wamn_postgres::connect(&connection.to_json()?).await {
        Ok(database) => database,
        Err(error) if confirmed && sql::database_unreachable(&error) => {
            return Ok(true);
        }
        Err(error) => return Err(error),
    };
    // Leave time to restore the reader and host on failure.
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .saturating_sub(Duration::from_secs(60));
    archive_writes(&mut database, ARCHIVE_WAIT.min(remaining)).await?;
    Ok(false)
}

async fn cancel_restore(
    release: &release::ProjectRelease<'_>,
    lock: &LifecycleLock,
    instance: &InstanceSuffix,
    mut applied: AppliedProjectSettings,
    capacity: crate::platform_env::HostCapacity,
    apps: &BTreeMap<wamn_registry::AppName, Option<document::Client>>,
    excluded: &[&str],
) -> anyhow::Result<()> {
    let (platform, triple) = (release.platform, release.triple);
    ensure!(
        applied
            .restoring
            .as_ref()
            .is_some_and(|state| state.phase == RestorePhase::Live),
        "Cannot cancel recovery after database replacement."
    );
    applied.restoring = None;
    sql::save_project_applied(lock, triple, &applied).await?;
    if status(lock, triple).await?.0 {
        let mut values = super::chart_values::project_values(
            platform,
            triple,
            instance,
            release.connection,
            &applied,
            capacity,
            apps.iter(),
        )?;
        let paused = sql::capture_gap_open(lock, triple).await?;
        values["cdcReader"]["pause"] = paused.into();
        release.submit(&values).await?;
        update_host(platform, lock, triple, excluded).await?;
        if !paused {
            platform.cluster.wait_reader_ready(triple).await?;
        }
    }
    Ok(())
}

pub(super) async fn run(
    platform: &mut Platform,
    lock: &LifecycleLock,
    triple: &Triple,
    request: RestoreRequest,
    deadline: Instant,
) -> anyhow::Result<Value> {
    let (org, env, project) = (&triple.org, &triple.env, &triple.project);
    let (instance, mut applied) = sql::read_project_applied(lock, triple)
        .await?
        .context("The project has no applied database settings.")?;
    let (active, _) = status(lock, triple).await?;
    crate::platform_env::backup_fields(&applied.postgres)?;
    let connection = connection_for(triple, &instance, &platform.cluster.namespace);
    let cluster = name::project_cluster(&connection.database);
    let release_name = name::project_env_resource_name(org, project, env);
    let existing = platform
        .cluster
        .restore_cluster(&cluster, &release_name)
        .await?;
    // applied.archive changes only after the old Cluster and its volumes are gone.
    let live = existing.as_ref().map(|_| applied.archive.as_str());
    let previous = applied.restoring.as_ref();
    let action = action(previous, request.to, live);
    ensure!(
        action != Action::Start || existing.is_none() || request.confirmed,
        "To replace the existing database Cluster, add --confirm {project}."
    );
    let deleting = existing.as_ref().map(|cluster| cluster.deleting);
    let archive_live = archive_live(&action, deleting, previous);
    if archive_live {
        let plugins = existing
            .as_ref()
            .and_then(|cluster| cluster.data["spec"]["plugins"].as_array());
        let archiving = plugins
            .is_some_and(|plugins| plugins.iter().any(|plugin| plugin["isWALArchiver"] == true));
        ensure!(
            applied
                .database
                .backup
                .as_ref()
                .is_some_and(|backup| backup.enabled)
                && archiving,
            "Backup is disabled or the live Cluster has no WAL archiver. Cannot restore over this database."
        );
    }
    if action == Action::Start {
        let status = platform.cluster.recovery_status(&cluster).await?;
        if existing.is_some() {
            require_status(previous, status.as_ref())?;
        }
        let state = plan(
            &cluster,
            &applied.archive,
            previous,
            request.to,
            status,
            Utc::now(),
        )?;
        applied.restoring = Some(state);
    }
    if action == Action::Replace {
        let state = applied
            .restoring
            .as_mut()
            .context("restore state is absent")?;
        if existing.is_some() {
            check_source(state, platform.cluster.recovery_status(&cluster).await?)?;
        }
        replace(&cluster, state, Utc::now())?;
    }
    let missing = other_missing_projects(platform, lock, triple).await?;
    let excluded: Vec<_> = missing.iter().map(String::as_str).collect();
    super::runtime::resolve_platform(platform).await?;
    let target = &platform.cluster;
    if action == Action::Deploy {
        platform.prepare_database(&connection).await?;
    } else {
        let capacity = sql::host_capacity(lock, org, env).await?;
        crate::platform_env::require_guest_capacity(project, &applied.database.memory, capacity)?;
        let reader = target
            .require_ownership(triple, &connection.database)
            .await?;
        let apps = sql::active_apps(lock, triple).await?;
        let release = release::ProjectRelease::new(platform, triple, &connection, capacity)?;
        if action != Action::Wait {
            sql::save_project_applied(lock, triple, &applied).await?;
        }
        if existing.is_none() && sql::env_active(lock, org, env).await? {
            refresh::configure_broker(platform, lock, org, env).await?;
            if active {
                applied.nats_public_key = broker::configure_project(platform, triple).await?;
            }
        }
        // The saved restore state already excludes this project from the host.
        update_host(platform, lock, triple, &excluded).await?;
        resources::wait_for_database_unmount(platform, triple, &connection.database).await?;
        let namespace = helm::org_release_namespace(&target.namespace);
        if action == Action::Wait {
            target.wait_reader_stopped(triple).await?;
            // The kept Cluster can still be starting. Do not connect before recovery.
            helm::recover_pending(target, &namespace, &release_name, Wait::None).await?;
        } else {
            target.stop_reader(triple, reader).await?;
            if archive_live {
                match archive_before_restore(platform, &connection, request.confirmed, deadline)
                    .await
                {
                    Ok(true) => {
                        applied
                            .restoring
                            .as_mut()
                            .context("restore state is absent")?
                            .writes_at_risk = true;
                        sql::save_project_applied(lock, triple, &applied).await?;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        cancel_restore(
                            &release, lock, &instance, applied, capacity, &apps, &excluded,
                        )
                        .await
                        .context(ARCHIVE_FAILURE)?;
                        return Err(error.context(ARCHIVE_FAILURE));
                    }
                }
            }
            // Keep the storage NetworkPolicy until PostgreSQL archives its last WAL segment.
            target
                .remove_restore_cluster(&cluster, existing.map(|cluster| cluster.uid))
                .await?;
            // Uninstall also accepts an absent release or an interrupted first install.
            helm::uninstall(
                target,
                &namespace,
                &release_name,
                Wait::DeleteUntil(deadline),
            )
            .await?;
            let state = applied
                .restoring
                .as_mut()
                .context("restore state is absent")?;
            state.phase = RestorePhase::Recovering;
            applied.archive.clone_from(&state.archive);
            applied.recovered_from = Some(state.source.clone());
            // Derive the publication from the restored catalog after PostgreSQL starts.
            applied.schemas.clear();
            applied.tables = Some(Vec::new());
            sql::save_project_applied(lock, triple, &applied).await?;
        }
        refresh::apply_project(
            &release,
            lock,
            &instance,
            applied,
            apps.iter(),
            refresh::ProjectMode::Restore { capacity, deadline },
        )
        .await?;
        if !sql::capture_gap_open(lock, triple).await?
            || sql::pending_capture_gap(lock, triple).await?.is_some()
            || !sql::capture_exists(
                &connection,
                &name::cdc_object_name(org, project, env, &instance),
            )
            .await?
        {
            capture_gap::recover(platform, lock, triple).await?;
        }
    }
    let mut messages = finish(platform, lock, triple, &connection.to_json()?, &excluded).await?;
    messages.push(
        "Check service tokens and connection credentials revoked or removed after the recovery time."
            .to_owned(),
    );
    for other in missing {
        messages.push(format!(
            "Missing database Cluster. Run wamn env restore {org}/{env} --project {other}."
        ));
    }
    messages.push(format!(
        "After resynchronization, run wamn close-capture-gap --project {project} --env env.yaml"
    ));
    Ok(json!({"messages": messages}))
}

pub(super) async fn status(lock: &LifecycleLock, triple: &Triple) -> anyhow::Result<(bool, i64)> {
    sqlx::query_as(
        "SELECT d.active AND p.active AND e.active, o.status_version FROM registry.project_env d
         JOIN registry.project p ON (p.org,p.id)=(d.org,d.project)
         JOIN registry.event_reader r ON (r.org,r.env,r.project)=(d.org,d.env,d.project)
         JOIN registry.org o ON o.id=d.org JOIN registry.env e ON (e.org,e.env)=(d.org,d.env)
         WHERE d.org=$1 AND d.project=$2 AND d.env=$3",
    )
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .bind(triple.env.as_str())
    .fetch_optional(&mut *lock.client().await)
    .await?
    .context("The project has no capture registration.")
}

pub(super) async fn initialize(
    platform: &Platform,
    lock: &LifecycleLock,
    triple: &Triple,
    instance: &InstanceSuffix,
    connection: &wamn_postgres::database::ConnectionConfig,
    owner: &str,
    retention: document::EventRetention,
) -> anyhow::Result<()> {
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
    let installed = super::stage::open(
        &platform.packages,
        platform.package_artifact_base.as_deref(),
        sql::installed_packages_in_database(owner).await?,
    )
    .await?;
    let selection = operation::PublicationSelection::from_manifests(
        owner,
        &publication,
        installed.iter().map(|(_, _, manifest)| manifest),
    )
    .await?;
    release::update_capture(
        platform,
        lock,
        triple,
        instance,
        connection,
        Some(selection),
        true,
    )
    .await?;
    resources::ensure_stream(platform, triple, retention).await?;
    let admin =
        broker::job_user(platform, &triple.org, &triple.env, UserPurpose::StreamAdmin).await?;
    wamn_broker::deployment::purge_changes(&platform.nats_url, &admin, triple).await?;
    let (active, version) = status(lock, triple).await?;
    let mut database = wamn_postgres::connect(owner).await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut database).await?;
    wamn_authentication::administration::write_env_status(&mut tx, active, version).await?;
    tx.commit().await?;
    sql::fill(
        &platform.system_transaction_url,
        owner,
        triple,
        &platform.identity_issuer,
    )
    .await
}

async fn update_host(
    platform: &Platform,
    lock: &LifecycleLock,
    triple: &Triple,
    excluded: &[&str],
) -> anyhow::Result<()> {
    let (org, env) = (&triple.org, &triple.env);
    let values = resources::read_host_values(platform, lock, org, env, excluded, None).await?;
    release::upgrade_host(platform, org, env, &values).await
}

async fn finish(
    platform: &Platform,
    lock: &LifecycleLock,
    triple: &Triple,
    owner: &str,
    excluded: &[&str],
) -> anyhow::Result<Vec<String>> {
    let mut applied = sql::require_project_applied(lock, triple).await?;
    let state = applied
        .restoring
        .as_mut()
        .context("restore state is absent")?;
    let mut messages = operation::required_deploys(platform, triple, owner).await?;
    let ready = messages.is_empty();
    state.phase = if ready {
        RestorePhase::Finishing
    } else {
        RestorePhase::AwaitingDeploy
    };
    if state.writes_at_risk {
        messages.push(
            "The database was unreachable. The last minutes of committed changes can be missing."
                .to_owned(),
        );
    }
    sql::save_project_applied(lock, triple, &applied).await?;
    if ready {
        if status(lock, triple).await?.0 {
            let (org, env) = (&triple.org, &triple.env);
            let (projects, drain) = finishing_projects(lock, triple, excluded).await?;
            let capacity = sql::host_capacity(lock, org, env).await?;
            let values = resources::render_host_values(
                platform, org, env, &projects, drain, capacity, false,
            )
            .await?;
            release::upgrade_host(platform, org, env, &values).await?;
        }
        applied.restoring = None;
        applied.pending_capacity = None;
        sql::save_project_applied(lock, triple, &applied).await?;
    }
    Ok(messages)
}

pub(super) async fn finishing_projects(
    lock: &LifecycleLock,
    triple: &Triple,
    excluded: &[&str],
) -> anyhow::Result<(serde_json::Map<String, Value>, i32)> {
    let (mut projects, drain) =
        resources::read_host_projects(lock, &triple.org, &triple.env, excluded, None).await?;
    let connection = sql::connection(lock, triple).await?;
    projects.insert(
        triple.project.to_string(),
        resources::host_project_values(triple, &connection)?,
    );
    Ok((projects, drain))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection as _;
    use wamn_test_infrastructure::containers::start_postgres_with_archive;

    #[tokio::test]
    #[ignore = "requires: docker"]
    async fn switch_archives_the_committed_row_before_returning() -> anyhow::Result<()> {
        let server = start_postgres_with_archive("cp %p /tmp/%f").await?;
        let url = server.create_database("project").await?;
        let mut database = sqlx::PgConnection::connect(url.as_str()).await?;
        sqlx::query("CREATE TABLE changes (id integer)")
            .execute(&mut database)
            .await?;
        sqlx::query("INSERT INTO changes VALUES (1)")
            .execute(&mut database)
            .await?;
        let segment: String =
            sqlx::query_scalar("SELECT pg_walfile_name(pg_current_wal_insert_lsn())")
                .fetch_one(&mut database)
                .await?;
        archive_writes(&mut database, Duration::from_secs(30)).await?;
        let complete: bool = sqlx::query_scalar(
            "SELECT (pg_stat_file('/tmp/' || $1)).size =
                    pg_size_bytes(current_setting('wal_segment_size'))",
        )
        .bind(segment)
        .fetch_one(&mut database)
        .await?;
        assert!(complete);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker"]
    async fn failed_archive_command_prevents_replacement() -> anyhow::Result<()> {
        let server = start_postgres_with_archive("false").await?;
        let mut database = sqlx::PgConnection::connect(server.admin_url()).await?;
        let error = archive_writes(&mut database, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::TimedOut
        );
        let failed: bool = sqlx::query_scalar("SELECT failed_count > 0 FROM pg_stat_archiver")
            .fetch_one(&mut database)
            .await?;
        assert!(failed);
        Ok(())
    }

    #[test]
    fn source_uses_the_newest_archive_covering_the_target() -> anyhow::Result<()> {
        let now = DateTime::from_timestamp(100, 0).unwrap();
        let at = |seconds| DateTime::<Utc>::from_timestamp(seconds, 0).unwrap();
        let earlier = "db-r19700101t000020000000";
        let current = "db-r19700101t000040000000";
        let status = || {
            Some(json!({"serverRecoveryWindow":{
                "db":{"firstRecoverabilityPoint": at(10)},
                (earlier):{"firstRecoverabilityPoint": at(30)},
                (current):{"firstRecoverabilityPoint": at(50), "lastSuccessfulBackupTime": at(60)},
                "other-r19700101t000055000000":{"firstRecoverabilityPoint": at(5)}
            }}))
        };
        for (target, expected) in [
            (Some(9), None),
            (Some(10), Some("db")),
            (Some(39), Some(earlier)),
            (Some(40), None),
            (Some(49), None),
            (Some(50), Some(current)),
            (Some(101), None),
            (None, Some(current)),
        ] {
            let result = plan("db", current, None, target.map(at), status(), now);
            if let Some(archive) = expected {
                let state = result?;
                assert_eq!(state.source.archive, archive);
                assert_eq!(state.archive, "db-r19700101t000140000000");
            } else {
                assert!(result.is_err());
            }
        }
        assert!(plan("db", earlier, None, None, status(), now).is_err());
        Ok(())
    }

    #[test]
    fn current_archive_without_a_window_prevents_fallback() {
        let current = "db-r19700101t000040000001";
        let now = DateTime::from_timestamp(100, 0).unwrap();
        let target = DateTime::from_timestamp(40, 2_000).unwrap();
        let status = json!({"serverRecoveryWindow": {
            "db": {"firstRecoverabilityPoint": DateTime::from_timestamp(10, 0).unwrap()}
        }});
        assert!(plan("db", current, None, Some(target), Some(status), now).is_err());
    }

    #[test]
    fn lost_store_requires_a_target_at_or_after_the_saved_start() -> anyhow::Result<()> {
        let current = "db-r19700101t000040000001";
        let now = DateTime::from_timestamp(100, 0).unwrap();
        let before = DateTime::from_timestamp(40, 999).unwrap();
        let start = DateTime::from_timestamp(40, 1_000).unwrap();
        assert!(plan("db", current, None, Some(before), None, now).is_err());
        let state = plan("db", current, None, Some(start), None, now)?;
        assert_eq!(state.source.archive, current);
        Ok(())
    }

    #[test]
    fn stale_settings_without_store_status_use_the_restore_start_time() -> anyhow::Result<()> {
        let cluster = name::project_cluster("fixture");
        let now = DateTime::from_timestamp(100, 0).unwrap();
        let saved = format!("{cluster}-r19700101t000040000000");
        let first = plan(&cluster, &saved, None, None, None, now)?;
        let later = now + Duration::from_micros(1);
        let second = plan(&cluster, &saved, None, None, None, later)?;
        assert_eq!(second.source.archive, saved);
        assert_ne!(first.archive, second.archive);
        assert!(second.archive.len() <= 63);
        assert_eq!(
            archive_start(&cluster, &second.archive),
            Some(later.naive_utc())
        );
        Ok(())
    }

    #[test]
    fn replacement_requires_the_saved_base_backup() -> anyhow::Result<()> {
        let now = Utc::now();
        let mut state = plan("db", "db", None, Some(now), None, now)?;
        let status = |first| {
            Some(json!({"serverRecoveryWindow": {
                "db": {"firstRecoverabilityPoint": first},
                "db-r19700101t000020000000": {"firstRecoverabilityPoint": now, "lastSuccessfulBackupTime": now}
            }}))
        };
        check_source(&state, status(now))?;
        assert!(check_source(&state, status(now + Duration::from_secs(1))).is_err());
        state.source.target_time = None;
        assert!(check_source(&state, status(now)).is_err());
        Ok(())
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(seconds, 0).unwrap()
    }

    #[test]
    fn retries_exclude_every_unfinished_archive() -> anyhow::Result<()> {
        let source = "db-r19700101t000010000000";
        let mut first = plan("db", source, None, Some(at(40)), None, at(50))?;
        first.phase = RestorePhase::Recovering;
        let backup = |time| {
            json!({
                "firstRecoverabilityPoint": at(time),
                "lastSuccessfulBackupTime": at(time)
            })
        };
        for present in [false, true] {
            let status = || {
                present.then(|| {
                    json!({"serverRecoveryWindow": {
                        "db": backup(5),
                        (first.archive.as_str()): backup(51)
                    }})
                })
            };
            for target in [Some(at(20)), None] {
                let previous = Some(&first);
                let windows = status();
                require_status(previous, windows.as_ref())?;
                let second = plan("db", &first.archive, previous, target, windows, at(60))?;
                assert_eq!(second.source.archive, source);
                assert_eq!(
                    action(Some(&second), target, Some(&first.archive)),
                    Action::Replace
                );
                check_source(&second, status())?;
                for applied in [&first.archive, &second.archive] {
                    let mut windows = status();
                    if let Some(value) = &mut windows {
                        value["serverRecoveryWindow"][second.archive.as_str()] = backup(61);
                    }
                    let third = plan("db", applied, Some(&second), Some(at(70)), windows, at(80))?;
                    assert_eq!(third.source.archive, source);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn live_cluster_requires_status_before_replacement() -> anyhow::Result<()> {
        let live = plan("db", "db", None, None, None, at(10))?;
        let status = json!({"serverRecoveryWindow": {"db": {"lastSuccessfulBackupTime": at(5)}}});
        for previous in [None, Some(&live)] {
            assert!(require_status(previous, None).is_err());
            require_status(previous, Some(&status))?;
        }
        assert!(check_source(&live, None).is_err());
        check_source(&live, Some(status))?;
        let next = plan("db", "db", Some(&live), Some(at(15)), None, at(20))?;
        assert_eq!(next.first_unfinished_archive, next.archive);
        Ok(())
    }

    #[test]
    fn retry_can_use_a_newer_finished_archive() -> anyhow::Result<()> {
        let newer = "db-r19700101t000020000000";
        let status = || {
            Some(json!({"serverRecoveryWindow": {
                "db": {"firstRecoverabilityPoint": at(5)},
                (newer): {"firstRecoverabilityPoint": at(30)}
            }}))
        };
        let mut first = plan("db", newer, None, Some(at(10)), status(), at(50))?;
        assert_eq!(first.source.archive, "db");
        first.phase = RestorePhase::Recovering;
        let retry = |target| {
            plan(
                "db",
                &first.archive,
                Some(&first),
                Some(at(target)),
                status(),
                at(70),
            )
        };
        assert_eq!(retry(60)?.source.archive, newer);
        assert!(retry(25).is_err());
        assert!(retry(4).is_err());
        first.source.target_time = Some(at(4));
        assert!(check_source(&first, status()).is_err());
        Ok(())
    }

    #[test]
    fn changing_target_keeps_the_recovery_until_removal() -> anyhow::Result<()> {
        let now = Utc::now();
        let mut state = plan("db", "db", None, None, None, now)?;
        state.phase = RestorePhase::Recovering;
        state.writes_at_risk = true;
        let later = now + Duration::from_secs(1);
        let next = plan("db", &state.archive, Some(&state), Some(now), None, later)?;
        assert_eq!(next.phase, RestorePhase::Recovering);
        assert!(next.writes_at_risk);
        assert_eq!(
            action(Some(&next), Some(now), Some(&state.archive)),
            Action::Replace
        );
        Ok(())
    }

    #[test]
    fn changing_target_protects_the_finishing_database() -> anyhow::Result<()> {
        use RestorePhase::{AwaitingDeploy, Finishing, Live, Recovering};

        let mut state = plan("db", "db", None, None, None, at(10))?;
        state.writes_at_risk = true;
        for phase in [Recovering, AwaitingDeploy, Finishing] {
            state.phase = phase;
            let previous = Some(&state);
            let live = Some(state.archive.as_str());
            let same = action(previous, None, live);
            assert!(!archive_live(&same, Some(false), previous));
            let to = Some(at(20));
            let change = action(previous, to, live);
            assert_eq!(change, Action::Start);
            assert_eq!(
                archive_live(&change, Some(false), previous),
                phase == Finishing
            );
            assert_eq!(require_status(previous, None).is_err(), phase == Finishing);
            let status = json!({"serverRecoveryWindow": {
                (state.archive.as_str()): {"firstRecoverabilityPoint": at(15)}
            }});
            let next = plan("db", &state.archive, previous, to, Some(status), at(30))?;
            if phase == Finishing {
                assert_eq!(next.source.archive, state.archive);
                assert_eq!(next.phase, Live);
                assert_eq!(next.first_unfinished_archive, next.archive);
                assert!(!next.writes_at_risk);
            } else {
                assert_eq!(next.source.archive, "db");
                assert_eq!(next.phase, Recovering);
                assert_eq!(
                    next.first_unfinished_archive,
                    state.first_unfinished_archive
                );
            }
        }
        Ok(())
    }

    #[test]
    fn live_retry_skips_archiving_during_cluster_deletion() -> anyhow::Result<()> {
        let state = plan("db", "db", None, None, None, at(10))?;
        let retry = action(Some(&state), None, Some("db"));
        assert_eq!(retry, Action::Replace);
        assert!(archive_live(&retry, Some(false), Some(&state)));
        assert!(!archive_live(&retry, Some(true), Some(&state)));
        assert!(archive_live(&Action::Start, Some(true), None));
        Ok(())
    }

    #[test]
    fn replacement_resumes_with_a_fresh_archive() -> anyhow::Result<()> {
        use RestorePhase::{AwaitingDeploy, Finishing, Live, Recovering};

        for to in [None, Some(at(5))] {
            for phase in [Live, Recovering, AwaitingDeploy, Finishing] {
                let mut state = plan("db", "db", None, to, None, at(10))?;
                state.phase = phase;
                let lost = action(Some(&state), to, None);
                assert_eq!(lost, Action::Replace);
                assert!(!archive_live(&lost, None, Some(&state)));
                assert!(replace("db", &mut state, at(10)).is_err());
                replace("db", &mut state, at(20))?;
                assert_eq!(state.phase, if phase == Live { Live } else { Recovering });
                assert_eq!(
                    archive_start("db", &state.archive),
                    Some(at(20).naive_utc())
                );

                // Restart after saving the destination, before creating the Cluster.
                let old = (phase == Live).then_some("db");
                let resume = action(Some(&state), to, old);
                assert_eq!(resume, Action::Replace);
                assert_eq!(
                    archive_live(&resume, old.map(|_| false), Some(&state)),
                    phase == Live
                );
                replace("db", &mut state, at(30))?;
                assert_eq!(
                    archive_start("db", &state.archive),
                    Some(at(30).naive_utc())
                );
                assert_eq!(
                    archive_start("db", &state.first_unfinished_archive),
                    Some(at(10).naive_utc())
                );
                assert_eq!(state.source.archive, "db");
                assert_eq!(state.source.target_time, to);
                state.phase = Recovering;
                assert_eq!(action(Some(&state), to, Some(&state.archive)), Action::Wait);
            }
        }
        Ok(())
    }

    #[test]
    fn resume_keeps_the_recovering_cluster() -> anyhow::Result<()> {
        use RestorePhase::{AwaitingDeploy, Finishing, Live, Recovering};

        let now = Utc::now();
        let mut state = plan("db", "db", None, None, None, now)?;
        assert_eq!(action(None, None, Some("db")), Action::Start);
        let restored = Some(state.archive.as_str());
        for (live, target, phase, expected) in [
            (Some("db"), None, Live, Action::Replace),
            (None, None, Live, Action::Replace),
            (restored, None, Recovering, Action::Wait),
            (restored, None, AwaitingDeploy, Action::Deploy),
            (restored, Some(now), AwaitingDeploy, Action::Start),
            (None, None, AwaitingDeploy, Action::Replace),
            (restored, None, Finishing, Action::Deploy),
            (None, None, Finishing, Action::Replace),
        ] {
            state.phase = phase;
            assert_eq!(action(Some(&state), target, live), expected);
        }
        Ok(())
    }
}
