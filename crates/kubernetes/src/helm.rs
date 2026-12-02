//! The shared Helm command runner.
pub(super) mod plan;
use anyhow::{Context as _, ensure};
use k8s_openapi::jiff::Timestamp;
use serde_json::Value;
use serde_saphyr::granit_parser::{ErrorKind as ParserKind, InputIoError};
use std::{
    error::Error,
    ffi::OsStr,
    fmt, io,
    num::NonZeroU32,
    process::{ExitStatus, Output, Stdio},
    time::Duration,
};
use tokio::time::{Instant, timeout_at};

use crate::{
    Target,
    deployment_components::check_app_replica_sets,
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

#[derive(Debug)]
enum ManifestFailure {
    Encoding,
    Syntax,
    InvalidValue,
    Read,
}

impl fmt::Display for ManifestFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Encoding => "invalid UTF-8",
            Self::Syntax => "invalid YAML syntax",
            Self::InvalidValue => "invalid YAML value",
            Self::Read => "input read failed",
        })
    }
}

#[derive(Debug)]
struct ManifestParserFailure(ParserKind);

impl ManifestParserFailure {
    fn sanitized(kind: &ParserKind) -> Self {
        // Retain the variant and discard payloads that can come from the document or input.
        Self(match kind {
            ParserKind::InputIo { .. } => ParserKind::InputIo {
                error: InputIoError::from_message("input read failed"),
            },
            ParserKind::InputDecoding { .. } => ParserKind::InputDecoding {
                message: String::new(),
            },
            ParserKind::Custom(_) => ParserKind::Custom(String::new()),
            ParserKind::UnexpectedCharacter { .. } => {
                ParserKind::UnexpectedCharacter { character: '?' }
            }
            ParserKind::MismatchedFlowCollectionEnd { .. } => {
                ParserKind::MismatchedFlowCollectionEnd {
                    open: '?',
                    close: '?',
                }
            }
            ParserKind::UnclosedFlowCollection { .. } => {
                ParserKind::UnclosedFlowCollection { open: '?' }
            }
            kind => kind.clone(),
        })
    }
}

impl fmt::Display for ManifestParserFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The parser's Debug output starts with the variant name.
        let kind = format!("{:?}", self.0);
        let name = kind.split([' ', '(']).next().unwrap_or(&kind);
        write!(f, "YAML parser reported {name}")
    }
}

impl Error for ManifestParserFailure {}

/// A manifest decoding failure with only information safe to report.
#[derive(Debug)]
pub struct ManifestDecodeError {
    failure: ManifestFailure,
    location: Option<serde_saphyr::Location>,
    cause: Option<ManifestParserFailure>,
}

impl From<&serde_saphyr::Error> for ManifestDecodeError {
    fn from(error: &serde_saphyr::Error) -> Self {
        use serde_saphyr::Error as Yaml;
        let failure = match error {
            Yaml::InvalidUtf8Input => ManifestFailure::Encoding,
            Yaml::IOError { cause } if cause.kind() == io::ErrorKind::InvalidData => {
                ManifestFailure::Encoding
            }
            Yaml::IOError { .. } => ManifestFailure::Read,
            Yaml::Eof { .. } | Yaml::ExternalMessage { .. } => ManifestFailure::Syntax,
            _ => ManifestFailure::InvalidValue,
        };
        let cause = match error {
            Yaml::ExternalMessage { source, .. } => match source.as_ref() {
                serde_saphyr::ExternalMessageSource::Parser(parser) => {
                    Some(ManifestParserFailure::sanitized(parser.kind()))
                }
                _ => None,
            },
            _ => None,
        };
        Self {
            failure,
            location: error.location(),
            cause,
        }
    }
}

impl fmt::Display for ManifestDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "decode Helm release manifest: {}", self.failure)?;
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

impl Error for ManifestDecodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause.as_ref().map(|cause| cause as &dyn Error)
    }
}

/// Read objects from a Helm release manifest.
pub fn manifest_documents<'a>(
    manifest: &'a mut &[u8],
) -> impl Iterator<Item = Result<Value, ManifestDecodeError>> + 'a {
    serde_saphyr::read_with_options(
        manifest,
        serde_saphyr::options! {
            duplicate_keys: serde_saphyr::DuplicateKeyPolicy::LastWins,
            with_snippet: false,
        },
    )
    .map(|document| document.map_err(|error| ManifestDecodeError::from(&error)))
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

#[derive(Debug)]
struct ManifestCommandError {
    status: ExitStatus,
    cause: io::Error,
}

impl ManifestCommandError {
    fn from_output(output: &Output) -> Self {
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        let contains = |messages: &[&str]| messages.iter().any(|message| stderr.contains(message));
        // Helm can report denied access as an unreachable cluster.
        let (category, message) = if contains(&["release: not found", "release not found"]) {
            (io::ErrorKind::NotFound, "Helm revision is absent")
        } else if contains(&[
            "forbidden",
            "unauthorized",
            "permission denied",
            "provide credentials",
        ]) {
            (io::ErrorKind::PermissionDenied, "Kubernetes access denied")
        } else if contains(&[
            "cluster unreachable",
            "connection refused",
            "connection reset",
            "i/o timeout",
            "no such host",
        ]) {
            (io::ErrorKind::NotConnected, "Kubernetes connection failed")
        } else {
            (io::ErrorKind::Other, "Helm reported an unclassified error")
        };
        Self {
            status: output.status,
            cause: io::Error::new(category, message),
        }
    }
}

impl fmt::Display for ManifestCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "helm get manifest failed with {}", self.status)
    }
}

impl Error for ManifestCommandError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.cause)
    }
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
    let revision_arg = revision.to_string();
    let arguments = ["get", "manifest", name, "--revision", &revision_arg].map(OsStr::new);
    let read_error =
        || format!("read the Helm manifest for {namespace}/{name} revision {revision}");
    let output = output(&target_arguments(target, &namespace, &arguments))
        .await
        .with_context(read_error)?;
    if !output.status.success() {
        return Err(ManifestCommandError::from_output(&output)).with_context(read_error);
    }
    let manifest = output.stdout;
    require_app_service_route(&manifest, &target.namespace, name)
        .with_context(|| format!("application Helm revision {revision} cannot be restored"))?;
    Ok((revision, manifest))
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
            check_app_replica_sets(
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
    let output = run(&target_arguments(
        target,
        namespace,
        &[
            "history".as_ref(),
            name.as_ref(),
            "-o".as_ref(),
            "json".as_ref(),
        ],
    ))
    .await?;
    serde_json::from_slice(&output).context("decode Helm history")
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
        Some(Recovery::Rollback) => rollback(target, namespace, name, None, wait).await,
        None => Ok(()),
    }
}

pub(crate) async fn rollback(
    target: &Target,
    namespace: &str,
    name: &str,
    app_revision: Option<(u32, &[u8])>,
    wait: Wait,
) -> anyhow::Result<()> {
    let operation = if app_revision.is_some() {
        "helm rollback"
    } else {
        "helm"
    };
    let revision_arg = app_revision.map(|(revision, _)| revision.to_string());
    let mut arguments = Vec::new();
    arguments.extend(revision_arg.as_deref().map(OsStr::new));
    arguments.push(OsStr::new("--server-side=true"));
    let (helm_wait, check) = if let Some((_, manifest)) = app_revision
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
        check_app_replica_sets(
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
    fn manifest_error_reports_a_safe_category_and_location() {
        let mut manifest = b"kind: Secret\nstringData: {token: sample-only]".as_slice();
        let error = manifest_documents(&mut manifest)
            .next()
            .unwrap()
            .unwrap_err();
        assert!(matches!(error.failure, ManifestFailure::Syntax));
        assert_eq!(error.location.as_ref().unwrap().line(), 2);
        let cause = error
            .source()
            .unwrap()
            .downcast_ref::<ManifestParserFailure>()
            .unwrap();
        assert!(matches!(
            cause.0,
            ParserKind::MismatchedFlowCollectionEnd { .. }
        ));
        assert!(!format!("{error:#?} {error} {cause}").contains("sample-only"));
    }

    #[test]
    fn manifest_reader_reports_invalid_utf8_as_a_decode_failure() {
        let mut manifest = b"kind: Secret\nstringData: {token: \xff}".as_slice();
        let error = manifest_documents(&mut manifest)
            .next()
            .unwrap()
            .unwrap_err();
        assert!(matches!(error.failure, ManifestFailure::Encoding));
    }

    #[cfg(unix)]
    #[test]
    fn failed_manifest_command_retains_status_and_safe_cause() {
        use std::os::unix::process::ExitStatusExt as _;

        for (stderr, expected) in [
            ("Error: release: not found", io::ErrorKind::NotFound),
            (
                "Error: Kubernetes cluster unreachable: forbidden",
                io::ErrorKind::PermissionDenied,
            ),
            (
                "Error: Kubernetes cluster unreachable: connection refused",
                io::ErrorKind::NotConnected,
            ),
            ("Error: unknown failure", io::ErrorKind::Other),
        ] {
            let output = Output {
                status: ExitStatus::from_raw(17 << 8),
                stdout: b"sample-stdout".to_vec(),
                stderr: format!("{stderr}\nsample-stderr").into_bytes(),
            };
            let error = ManifestCommandError::from_output(&output);
            assert_eq!(error.status.code(), Some(17));
            let cause = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
            assert_eq!(cause.kind(), expected);
            assert!(!format!("{error:?} {error}").contains("sample-"));
        }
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
}
