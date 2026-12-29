//! The shared Helm command runner.
pub(super) mod plan;
use anyhow::{Context as _, ensure};
use k8s_openapi::jiff::Timestamp;
use serde_json::Value;
use std::{
    error::Error,
    ffi::OsStr,
    fmt,
    num::NonZeroU32,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::time::{Instant, timeout_at};

use crate::{
    Target,
    deployment_components::check_app_workloads,
    job::JOB_RESULT_TIME,
    web_release::{ReleaseAnnotation, WEB_RELEASE_ANNOTATION, WEB_RELEASE_LABEL},
};
use plan::{Recovery, recovery};

/// Bound chart pulls, release reads, and renders that have no Helm timeout.
const COMMAND_TIMEOUT: Duration = Duration::from_mins(2);
/// Give Helm time to start and return its result outside its own wait.
const PROCESS_GRACE: Duration = Duration::from_secs(5);
/// Leave time to read the release history if the upgrade process times out.
const HISTORY_RESERVE: Duration = Duration::from_secs(10);

/// The Helm storage namespace for releases owned by an org or env namespace.
pub fn org_release_namespace(org_namespace: &str) -> String {
    format!("wamn-helm-{org_namespace}")
}

pub async fn run(arguments: &[&OsStr]) -> anyhow::Result<Vec<u8>> {
    stdout(output(arguments).await?, "helm")
}

fn stdout(output: Output, operation: &str) -> anyhow::Result<Vec<u8>> {
    ensure!(
        output.status.success(),
        "{operation} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn target_arguments<'a>(
    target: &'a Target,
    namespace: &'a str,
    arguments: &[&'a OsStr],
) -> Vec<&'a OsStr> {
    let mut args = vec![
        OsStr::new("--kubeconfig"),
        target.kubeconfig.as_os_str(),
        OsStr::new("--kube-context"),
        OsStr::new(&target.context),
        OsStr::new("--namespace"),
        OsStr::new(namespace),
    ];
    args.extend_from_slice(arguments);
    args
}

/// Run Helm and retain its exit status for an inspection caller.
pub async fn output(arguments: &[&OsStr]) -> anyhow::Result<std::process::Output> {
    command_output(arguments, Instant::now() + COMMAND_TIMEOUT).await
}

async fn command_output(arguments: &[&OsStr], deadline: Instant) -> anyhow::Result<Output> {
    let command = tokio::process::Command::new("helm")
        .args(arguments)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    timeout_at(deadline, command)
        .await
        .context("Helm process deadline elapsed")?
        .context("start helm")
}

/// Pull and unpack a chart at the selected registry reference.
pub async fn pull_chart(
    reference: &str,
    directory: &std::path::Path,
    plain_http: bool,
    registry_auth_file: Option<&std::path::Path>,
    ca_file: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    let mut arguments = vec![
        "pull".as_ref(),
        reference.as_ref(),
        "--untar".as_ref(),
        "--untardir".as_ref(),
        directory.as_os_str(),
    ];
    if plain_http {
        arguments.push("--plain-http".as_ref());
    }
    if let Some(configuration) = registry_auth_file {
        arguments.extend(["--registry-config".as_ref(), configuration.as_os_str()]);
    }
    if let Some(ca_file) = ca_file {
        arguments.extend(["--ca-file".as_ref(), ca_file.as_os_str()]);
    }
    let output = output(&arguments)
        .await
        .context("fetch the selected chart")?;
    stdout(output, "fetch chart")?;
    Ok(())
}

/// Readiness strategy for a Helm release.
#[derive(Clone, Copy, Debug)]
pub enum Wait {
    None,
    Watcher,
    Platform {
        timeout: Duration,
        jobs: bool,
    },
    /// Use the watcher for application operations bounded by the deploy Job deadline.
    WatcherUntil {
        deadline: Instant,
        readiness: Duration,
    },
    /// Watch for resources to disappear within the operation Job deadline.
    DeleteUntil(Instant),
}

fn timeout_seconds(operation: &str, wait: Wait, now: Instant) -> anyhow::Result<u64> {
    const DEFAULT_TIMEOUT_SECONDS: u64 = 600;
    const MINIMUM_UPGRADE_BUDGET_SECONDS: u64 = 120;
    let seconds = match wait {
        Wait::WatcherUntil { deadline, .. } | Wait::DeleteUntil(deadline) => {
            let remaining = deadline.saturating_duration_since(now).as_secs();
            let wait_budget = remaining.saturating_sub((PROCESS_GRACE + JOB_RESULT_TIME).as_secs());
            let budget = if operation == "upgrade" {
                ensure!(
                    remaining >= MINIMUM_UPGRADE_BUDGET_SECONDS,
                    "at least {MINIMUM_UPGRADE_BUDGET_SECONDS}s must remain for Helm upgrade and rollback ({remaining}s left)"
                );
                // Helm gives its rollback or failed-install cleanup this same timeout.
                wait_budget.saturating_sub(HISTORY_RESERVE.as_secs()) / 2
            } else {
                wait_budget
            };
            budget.min(DEFAULT_TIMEOUT_SECONDS)
        }
        Wait::None | Wait::Watcher => DEFAULT_TIMEOUT_SECONDS,
        Wait::Platform { timeout, .. } => timeout.as_secs(),
    };
    ensure!(seconds > 0, "no time left for Helm {operation}");
    Ok(seconds)
}

fn mutation_arguments<'a>(
    mut args: Vec<&'a OsStr>,
    operation: &str,
    wait: Wait,
    timeout: &'a str,
) -> Vec<&'a OsStr> {
    match wait {
        Wait::None => {}
        _ => args.push(OsStr::new("--wait=watcher")),
    }
    if operation == "upgrade" {
        match wait {
            Wait::WatcherUntil { .. } => args.push(OsStr::new("--rollback-on-failure")),
            Wait::Platform { jobs: true, .. } => args.push(OsStr::new("--wait-for-jobs")),
            _ => {}
        }
    }
    args.extend([OsStr::new("--timeout"), OsStr::new(timeout)]);
    args
}

async fn mutation_output(
    target: &Target,
    namespace: &str,
    name: &str,
    operation: &str,
    arguments: &[&OsStr],
    wait: Wait,
) -> anyhow::Result<(Output, Instant)> {
    let mut args = target_arguments(
        target,
        namespace,
        &[OsStr::new(operation), OsStr::new(name)],
    );
    args.extend_from_slice(arguments);
    let start = Instant::now();
    let seconds = timeout_seconds(operation, wait, start)
        .with_context(|| format!("prepare Helm {operation} for {namespace}/{name}"))?;
    let timeout = format!("{seconds}s");
    let args = mutation_arguments(args, operation, wait, &timeout);
    let phase = Duration::from_secs(seconds);
    let process_budget = match wait {
        // The infrastructure chart waits for workloads and four cert-manager hooks.
        // Helm can wait for old object deletion, readiness, and cleanup for each hook.
        Wait::Platform { jobs: false, .. } => phase * (1 + 4 * 3),
        // The platform chart also waits for the system SQL hook before workload readiness.
        Wait::Platform { jobs: true, .. } => phase * 4,
        Wait::WatcherUntil { .. } if operation == "upgrade" => {
            // Helm gives the rollback its own wait after the upgrade fails.
            phase * 2
        }
        _ => phase,
    };
    let process_deadline = start + process_budget + PROCESS_GRACE;
    let output = command_output(&args, process_deadline)
        .await
        .with_context(|| format!("run Helm {operation} for {namespace}/{name}"))?;
    Ok((output, start + phase))
}

/// Prerequisites for the install path of an upgrade.
#[derive(Clone, Copy, Debug)]
pub enum Install {
    ExistingNamespace,
    /// Create the Helm release namespace.
    CreateNamespace,
    SkipCrds,
}

/// An application upgrade failed and Helm restored its previous release.
#[derive(Debug)]
pub struct UpgradeRolledBack {
    release: String,
    source: anyhow::Error,
}

impl UpgradeRolledBack {
    pub fn new(namespace: &str, release: &str, source: anyhow::Error) -> Self {
        Self {
            release: format!("{namespace}/{release}"),
            source,
        }
    }
}

impl fmt::Display for UpgradeRolledBack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Helm upgrade for {} failed and rolled back",
            self.release
        )
    }
}

impl Error for UpgradeRolledBack {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// A Helm manifest decode error that retains only the parser location.
#[derive(Debug)]
pub struct InvalidManifest {
    location: Option<serde_saphyr::Location>,
}

impl From<serde_saphyr::Error> for InvalidManifest {
    fn from(error: serde_saphyr::Error) -> Self {
        Self {
            location: error.location(),
        }
    }
}

impl fmt::Display for InvalidManifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("could not decode Helm release manifest")?;
        if let Some(location) = &self.location {
            write!(
                f,
                " at line {}, column {}",
                location.line(),
                location.column()
            )?;
        }
        Ok(())
    }
}

impl Error for InvalidManifest {}

/// Read objects from a Helm release manifest.
pub fn manifest_documents<'a>(
    manifest: &'a mut &[u8],
) -> impl Iterator<Item = Result<Value, InvalidManifest>> + 'a {
    serde_saphyr::read_with_options(
        manifest,
        serde_saphyr::options! {
            duplicate_keys: serde_saphyr::DuplicateKeyPolicy::LastWins,
            with_snippet: false,
        },
    )
    .map(|document| document.map_err(InvalidManifest::from))
}

fn require_app_service_route(
    mut manifest: &[u8],
    namespace: &str,
    release: &str,
) -> anyhow::Result<()> {
    let service = format!("{release}-http");
    for object in manifest_documents(&mut manifest) {
        let object = object?;
        if object["kind"] == "Service"
            && object["metadata"]["name"] == service
            && object["metadata"]["namespace"] == namespace
            && object["metadata"]["labels"][WEB_RELEASE_LABEL].as_str() == Some("true")
            && object["metadata"]["annotations"][WEB_RELEASE_ANNOTATION]
                .as_str()
                .and_then(|value| serde_json::from_str::<ReleaseAnnotation>(value).ok())
                .is_some_and(|route| route.app_mount().is_some())
        {
            return Ok(());
        }
    }
    anyhow::bail!("application release {namespace}/{release} has no mounted Service route");
}

fn manifest_stdout(
    output: anyhow::Result<Output>,
    namespace: &str,
    name: &str,
    revision: u32,
) -> anyhow::Result<Vec<u8>> {
    let read_error =
        || format!("read the Helm manifest for {namespace}/{name} revision {revision}");
    let output = output.with_context(read_error)?;
    if !output.status.success() {
        ensure!(
            !String::from_utf8_lossy(&output.stderr).contains("release: not found"),
            "Helm revision {revision} is absent"
        );
        return Err(
            anyhow::anyhow!("helm get manifest failed with {}", output.status)
                .context(read_error()),
        );
    }
    Ok(output.stdout)
}

pub(crate) async fn app_revision_manifest(
    target: &Target,
    name: &str,
    revision: Option<NonZeroU32>,
) -> anyhow::Result<(u32, Vec<u8>)> {
    let namespace = org_release_namespace(&target.namespace);
    let revision = if let Some(revision) = revision {
        revision.get()
    } else {
        let history = release_history(target, &namespace, name).await?;
        // Helm's default target is one revision before the latest release.
        history
            .iter()
            .map(|entry| entry.revision)
            .max()
            .filter(|latest| *latest > 1)
            .map(|latest| latest - 1)
            .context("Helm release has no previous revision")?
    };
    let manifest = revision_manifest(target, &namespace, name, revision).await?;
    require_app_service_route(&manifest, &target.namespace, name)
        .with_context(|| format!("application Helm revision {revision} cannot be restored"))?;
    Ok((revision, manifest))
}

async fn revision_manifest(
    target: &Target,
    namespace: &str,
    name: &str,
    revision: u32,
) -> anyhow::Result<Vec<u8>> {
    let revision_arg = revision.to_string();
    let arguments = ["get", "manifest", name, "--revision", &revision_arg].map(OsStr::new);
    let output = output(&target_arguments(target, namespace, &arguments)).await;
    manifest_stdout(output, namespace, name, revision)
}

/// Install or upgrade one release, applying the values files in order.
/// A Job-bounded upgrade asks Helm to roll back on failure.
pub async fn upgrade(
    target: &Target,
    namespace: &str,
    chart: &std::path::Path,
    name: &str,
    values: &[&std::path::Path],
    wait: Wait,
    install: Install,
) -> anyhow::Result<()> {
    let mut arguments = vec![
        "--install".as_ref(),
        "--server-side=true".as_ref(),
        chart.as_os_str(),
        "--history-max".as_ref(),
        "50".as_ref(),
    ];
    for file in values {
        arguments.extend([OsStr::new("-f"), file.as_os_str()]);
    }
    match install {
        Install::SkipCrds => arguments.push("--skip-crds".as_ref()),
        Install::CreateNamespace => arguments.push("--create-namespace".as_ref()),
        Install::ExistingNamespace => {}
    }
    if matches!(wait, Wait::WatcherUntil { .. }) {
        arguments.extend([OsStr::new("--output"), OsStr::new("json")]);
    }
    let started = Timestamp::now();
    let result = match mutation_output(target, namespace, name, "upgrade", &arguments, wait).await {
        Ok((output, phase_end)) => stdout(output, "helm").map(|output| (output, phase_end)),
        Err(error) if error.is::<tokio::time::error::Elapsed>() => Err(error),
        Err(error) => return Err(error),
    };
    let (output, phase_end) = match result {
        Ok(output) => output,
        Err(source) => {
            let attempt = started..=Timestamp::now();
            if let Wait::WatcherUntil { deadline, .. } = wait
                && let Ok(Ok(history)) = timeout_at(
                    deadline - JOB_RESULT_TIME,
                    release_history(target, namespace, name),
                )
                .await
                // Helm records the failed upgrade and then creates a new revision for rollback.
                && matches!(history.as_slice(), [.., failed, restored]
                    if failed.status == "failed"
                        && restored.status == "deployed"
                        && failed.updated.is_some_and(|time| attempt.contains(&time))
                        && restored.updated.is_some_and(|time| attempt.contains(&time)))
            {
                return Err(UpgradeRolledBack::new(namespace, name, source).into());
            }
            return Err(source);
        }
    };
    if let Wait::WatcherUntil {
        deadline,
        readiness,
    } = wait
    {
        let candidate =
            serde_json::from_slice::<Value>(&output).context("decode the upgraded Helm release")?;
        let revision = candidate["version"]
            .as_u64()
            .filter(|revision| *revision > 0)
            .context("upgraded Helm release has no revision")?;
        let checked = async {
            let manifest = candidate["manifest"]
                .as_str()
                .context("upgraded Helm release has no manifest")?;
            check_app_workloads(
                target,
                name,
                manifest.as_bytes(),
                phase_end.min(Instant::now() + readiness),
            )
            .await
        }
        .await;
        if let Err(source) = checked {
            let recovery = async {
                if revision == 1 {
                    return uninstall(target, namespace, name, Wait::DeleteUntil(deadline)).await;
                }
                let (previous, manifest) = timeout_at(
                    deadline - JOB_RESULT_TIME,
                    app_revision_manifest(target, name, None),
                )
                .await
                .context("deploy Job deadline reached reading the previous Helm revision")??;
                target
                    .rollback(name, previous, &manifest, deadline, readiness)
                    .await
            }
            .await;
            if let Err(error) = recovery {
                return Err(source.context(format!(
                    "recover Helm release {namespace}/{name}: {error:#}"
                )));
            }
            if revision == 1 {
                return Err(source);
            }
            return Err(UpgradeRolledBack::new(namespace, name, source).into());
        }
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct ReleaseStatus {
    revision: u32,
    status: String,
    updated: Option<Timestamp>,
}

async fn release_history(
    target: &Target,
    namespace: &str,
    name: &str,
) -> anyhow::Result<Vec<ReleaseStatus>> {
    let output = release_history_output(target, namespace, name).await?;
    decode_release_history(&output, namespace, name)
}

async fn release_history_output(
    target: &Target,
    namespace: &str,
    name: &str,
) -> anyhow::Result<Output> {
    output(&target_arguments(
        target,
        namespace,
        &[
            "history".as_ref(),
            name.as_ref(),
            "-o".as_ref(),
            "json".as_ref(),
        ],
    ))
    .await
}

fn decode_release_history(
    output: &Output,
    namespace: &str,
    name: &str,
) -> anyhow::Result<Vec<ReleaseStatus>> {
    ensure!(
        output.status.success(),
        "helm history for {namespace}/{name} failed with {}",
        output.status
    );
    serde_json::from_slice(&output.stdout).context("decode Helm history")
}

async fn project_release_history(
    target: &Target,
    namespace: &str,
    name: &str,
) -> anyhow::Result<Vec<ReleaseStatus>> {
    let output = release_history_output(target, namespace, name).await?;
    if !output.status.success()
        && String::from_utf8_lossy(&output.stderr).contains("release: not found")
    {
        return Ok(Vec::new());
    }
    decode_release_history(&output, namespace, name)
}

fn has_deployed_revision(history: &[ReleaseStatus]) -> bool {
    // An upgrade can supersede the old revision before recording the new one as deployed.
    history
        .iter()
        .any(|entry| matches!(entry.status.as_str(), "deployed" | "superseded"))
}

fn deployed_revision(history: &[ReleaseStatus]) -> Option<u32> {
    history
        .iter()
        .filter(|entry| entry.status == "deployed")
        .map(|entry| entry.revision)
        .max()
}

pub async fn deployed_project_revision(
    target: &Target,
    namespace: &str,
    name: &str,
) -> anyhow::Result<Option<u32>> {
    Ok(deployed_revision(
        &project_release_history(target, namespace, name).await?,
    ))
}

/// Read whether Helm has a deployed revision for this project.
pub async fn has_deployed_project_revision(
    target: &Target,
    namespace: &str,
    name: &str,
) -> anyhow::Result<bool> {
    Ok(has_deployed_revision(
        &project_release_history(target, namespace, name).await?,
    ))
}

async fn release_row(
    target: &Target,
    namespace: &str,
    name: &str,
) -> anyhow::Result<Option<Value>> {
    let filter = format!("^{name}$");
    let arguments = target_arguments(
        target,
        namespace,
        &[
            "list".as_ref(),
            "--filter".as_ref(),
            filter.as_ref(),
            "-o".as_ref(),
            "json".as_ref(),
            "--pending".as_ref(),
        ],
    );
    let listed = run_text(&arguments).await?;
    let releases: Vec<Value> = serde_json::from_str(&listed).context("decode helm list")?;
    Ok(releases.into_iter().find(|release| release["name"] == name))
}

/// Recover an interrupted release operation.
///
/// # Errors
///
/// When Helm fails.
pub async fn recover_pending(
    target: &Target,
    namespace: &str,
    name: &str,
    wait: Wait,
) -> anyhow::Result<()> {
    let Some(entry) = release_row(target, namespace, name).await? else {
        return Ok(());
    };
    let status = entry["status"].as_str().unwrap_or_default();
    match recovery(status) {
        Some(Recovery::Uninstall) => uninstall(target, namespace, name, wait).await,
        Some(Recovery::Rollback) => rollback(target, namespace, name, None, None, wait).await,
        None => Ok(()),
    }
}

/// Check the saved manifests before recovering a project release.
///
/// # Errors
///
/// Returns an error if the check refuses recovery or Helm cannot read or recover the release.
pub async fn recover_project_pending(
    target: &Target,
    namespace: &str,
    name: &str,
    check: impl AsyncFnOnce(bool, Option<(&[u8], &[u8])>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let history = project_release_history(target, namespace, name).await?;
    let deployed = has_deployed_revision(&history);
    let Some(latest) = history.iter().max_by_key(|entry| entry.revision) else {
        return check(deployed, None).await;
    };
    match recovery(&latest.status) {
        None => check(deployed, None).await,
        Some(Recovery::Uninstall) => {
            check(deployed, None).await?;
            uninstall(target, namespace, name, Wait::None).await
        }
        Some(Recovery::Rollback) => {
            let previous = latest
                .revision
                .checked_sub(1)
                .filter(|revision| *revision > 0)
                .context("pending project release has no previous revision")?;
            let pending = revision_manifest(target, namespace, name, latest.revision).await?;
            let manifest = revision_manifest(target, namespace, name, previous).await?;
            check(deployed, Some((&pending, &manifest))).await?;
            rollback_project(target, namespace, name, previous).await
        }
    }
}

pub async fn rollback_project(
    target: &Target,
    namespace: &str,
    name: &str,
    revision: u32,
) -> anyhow::Result<()> {
    rollback(target, namespace, name, Some(revision), None, Wait::None).await
}

pub(crate) async fn rollback(
    target: &Target,
    namespace: &str,
    name: &str,
    revision: Option<u32>,
    manifest: Option<&[u8]>,
    wait: Wait,
) -> anyhow::Result<()> {
    let operation = if revision.is_some() {
        "helm rollback"
    } else {
        "helm"
    };
    let revision_arg = revision.map(|revision| revision.to_string());
    let mut arguments = Vec::new();
    arguments.extend(revision_arg.as_deref().map(OsStr::new));
    arguments.push(OsStr::new("--server-side=true"));
    let (helm_wait, check) = if let Some(manifest) = manifest
        && let Wait::WatcherUntil {
            deadline,
            readiness,
        } = wait
    {
        // Reserve time for the readiness check even if Helm uses its full wait.
        let check_end = deadline - JOB_RESULT_TIME;
        let remaining = check_end.saturating_duration_since(Instant::now() + PROCESS_GRACE);
        (
            Wait::WatcherUntil {
                deadline: deadline - readiness.min(remaining / 2),
                readiness,
            },
            Some((manifest, check_end, readiness)),
        )
    } else {
        (wait, None)
    };
    let (output, _) =
        mutation_output(target, namespace, name, "rollback", &arguments, helm_wait).await?;
    stdout(output, operation)?;
    if let Some((manifest, check_end, readiness)) = check {
        check_app_workloads(
            target,
            name,
            manifest,
            check_end.min(Instant::now() + readiness),
        )
        .await?;
    }
    Ok(())
}

/// Uninstall a release with its owner's wait strategy.
pub async fn uninstall(
    target: &Target,
    namespace: &str,
    name: &str,
    wait: Wait,
) -> anyhow::Result<()> {
    let (output, _) = mutation_output(
        target,
        namespace,
        name,
        "uninstall",
        &[OsStr::new("--ignore-not-found")],
        wait,
    )
    .await?;
    stdout(output, "helm").map(drop)
}

pub async fn run_text(arguments: &[&std::ffi::OsStr]) -> anyhow::Result<String> {
    String::from_utf8(run(arguments).await?).context("helm wrote text")
}

pub(crate) async fn project_release_exists(target: &Target, release: &str) -> anyhow::Result<bool> {
    let namespace = org_release_namespace(&target.namespace);
    let filter = format!("^{release}$");
    let output = run_text(&target_arguments(
        target,
        &namespace,
        &[
            "list".as_ref(),
            "--filter".as_ref(),
            filter.as_ref(),
            "-o".as_ref(),
            "json".as_ref(),
        ],
    ))
    .await
    .with_context(|| format!("look up project release {release}"))?;
    let releases: Vec<Value> = serde_json::from_str(&output).context("decode Helm release list")?;
    Ok(releases.iter().any(|entry| entry["name"] == release))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_app_rollback_requires_its_service_to_carry_the_route() {
        let old = b"kind: Service\nmetadata: {name: app-http, namespace: acme--dev}";
        let service = |annotation: &Value| {
            format!(
                "kind: Service\nmetadata:\n  name: app-http\n  namespace: acme--dev\n  labels:\n    {WEB_RELEASE_LABEL}: 'true'\n  annotations:\n    {WEB_RELEASE_ANNOTATION}: '{annotation}'"
            )
        };
        let digest = wamn_digest::bytes_sha256(b"release");
        let mounted = service(&json!({"app":"stock","project":"shop","digest":digest}));
        assert!(require_app_service_route(old, "acme--dev", "app").is_err());
        assert!(require_app_service_route(mounted.as_bytes(), "acme--dev", "app").is_ok());
    }

    #[test]
    fn app_rollback_reads_the_last_value_in_a_stored_revision() {
        let digest = wamn_digest::bytes_sha256(b"release");
        let annotation = json!({"app":"stock","project":"shop","digest":digest});
        let manifest = format!(
            "kind: Service\nmetadata:\n  name: old-name\n  name: app-http\n  namespace: acme--dev\n  labels:\n    {WEB_RELEASE_LABEL}: 'true'\n  annotations:\n    {WEB_RELEASE_ANNOTATION}: '{annotation}'"
        );
        assert!(require_app_service_route(manifest.as_bytes(), "acme--dev", "app").is_ok());
    }

    #[test]
    fn manifest_decode_error_reports_the_location_when_known() {
        for (mut manifest, expected) in [
            (
                b"kind: Secret\nstringData: {token: sample-only]".as_slice(),
                "could not decode Helm release manifest at line 2, column 13",
            ),
            (
                b"kind: Secret\nstringData: {token: sample-only\xff}".as_slice(),
                "could not decode Helm release manifest",
            ),
        ] {
            let error = manifest_documents(&mut manifest)
                .next()
                .unwrap()
                .unwrap_err();
            assert_eq!(error.to_string(), expected);
            assert!(!format!("{error:?}").contains("sample-only"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_manifest_command_reports_read_context_and_exit_status() {
        use std::{os::unix::process::ExitStatusExt as _, process::ExitStatus};

        let status = ExitStatus::from_raw(17 << 8);
        let output = Output {
            status,
            stdout: Vec::new(),
            stderr: b"Error: release not found".to_vec(),
        };
        let error = manifest_stdout(Ok(output), "wamn-helm-acme", "app", 3).unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            format!(
                "read the Helm manifest for wamn-helm-acme/app revision 3: helm get manifest failed with {status}"
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn failed_history_command_reports_read_context_and_exit_status() {
        use std::{os::unix::process::ExitStatusExt as _, process::ExitStatus};

        let status = ExitStatus::from_raw(17 << 8);
        let output = Output {
            status,
            stdout: Vec::new(),
            stderr: b"sample-only".to_vec(),
        };
        let error = decode_release_history(&output, "wamn-helm-acme", "app")
            .err()
            .expect("history command failed");
        let message = format!("{error:#}");
        assert!(message.contains("helm history"));
        assert!(message.contains("wamn-helm-acme/app"));
        assert!(message.contains(&status.to_string()));
        assert!(!message.contains("sample-only"));
        assert!(!format!("{error:?}").contains("sample-only"));
    }

    #[cfg(unix)]
    #[test]
    fn manifest_command_reports_an_absent_revision() {
        use std::{os::unix::process::ExitStatusExt as _, process::ExitStatus};

        let output = Output {
            status: ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: b"Error: release: not found".to_vec(),
        };
        let error = manifest_stdout(Ok(output), "wamn-helm-acme", "app", 3).unwrap_err();
        assert_eq!(format!("{error:#}"), "Helm revision 3 is absent");
    }

    #[test]
    fn app_upgrade_requests_rollback_with_the_watcher() {
        let wait = Wait::WatcherUntil {
            deadline: Instant::now() + Duration::from_secs(120),
            readiness: Duration::from_secs(120),
        };
        let arguments = mutation_arguments(Vec::new(), "upgrade", wait, "60s");
        assert!(arguments.contains(&OsStr::new("--rollback-on-failure")));
        assert!(arguments.contains(&OsStr::new("--wait=watcher")));
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["--timeout", "60s"])
        );

        for (operation, wait) in [
            ("rollback", wait),
            ("uninstall", wait),
            ("upgrade", Wait::None),
        ] {
            let arguments = mutation_arguments(Vec::new(), operation, wait, "60s");
            assert!(!arguments.contains(&OsStr::new("--rollback-on-failure")));
        }
    }

    #[test]
    fn app_upgrade_reserves_rollback_time_and_requires_a_minimum_budget() {
        let now = Instant::now();
        let timeout = |operation, remaining| {
            let wait = Wait::WatcherUntil {
                deadline: now + Duration::from_secs(remaining),
                readiness: Duration::from_secs(120),
            };
            timeout_seconds(operation, wait, now)
        };
        assert!(timeout("upgrade", 119).is_err());
        assert_eq!(timeout("upgrade", 120).unwrap(), 50);
        assert_eq!(timeout("upgrade", 123).unwrap(), 51);
        assert_eq!(timeout("upgrade", 1800).unwrap(), 600);
        assert_eq!(timeout("rollback", 119).unwrap(), 109);
        assert_eq!(timeout("uninstall", 119).unwrap(), 109);
    }

    #[test]
    fn project_data_uninstall_uses_the_watcher_within_the_job_deadline() -> anyhow::Result<()> {
        let now = Instant::now();
        let wait = Wait::DeleteUntil(now + Duration::from_secs(90));
        let seconds = timeout_seconds("uninstall", wait, now)?;
        let timeout = format!("{seconds}s");
        let arguments = mutation_arguments(Vec::new(), "uninstall", wait, &timeout);
        assert!(arguments.contains(&OsStr::new("--wait=watcher")));
        assert_eq!(seconds, 80);
        Ok(())
    }

    #[test]
    fn interrupted_operations_are_recovered() {
        assert_eq!(recovery("pending-install"), Some(Recovery::Uninstall));
        assert_eq!(recovery("pending-upgrade"), Some(Recovery::Rollback));
        assert_eq!(recovery("pending-rollback"), Some(Recovery::Rollback));
        assert_eq!(recovery("deployed"), None);
        assert_eq!(recovery("failed"), None);
    }

    #[test]
    fn rollback_uses_the_deployed_revision() -> anyhow::Result<()> {
        let history = serde_json::from_value::<Vec<ReleaseStatus>>(json!([
            {"revision": 1, "status": "superseded"},
            {"revision": 2, "status": "deployed"},
            {"revision": 3, "status": "failed"}
        ]))?;
        assert_eq!(deployed_revision(&history), Some(2));
        assert_eq!(deployed_revision(&history[..1]), None);
        Ok(())
    }

    #[test]
    fn interrupted_upgrade_preserves_evidence_of_deployment() -> anyhow::Result<()> {
        let history = serde_json::from_value::<Vec<ReleaseStatus>>(json!([
            {"revision": 1, "status": "superseded"},
            {"revision": 2, "status": "pending-upgrade"}
        ]))?;
        assert!(has_deployed_revision(&history));

        let first_install = serde_json::from_value::<Vec<ReleaseStatus>>(json!([
            {"revision": 1, "status": "pending-install"}
        ]))?;
        assert!(!has_deployed_revision(&first_install));
        Ok(())
    }
}
