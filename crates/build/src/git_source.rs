//! Git worktree discovery for the development watcher.

pub(super) mod plan;
use plan::{one_output_line, trim_ascii};

use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::process::Output;

use tokio::process::Command;

/// Failure to discover or inspect one originating Git repository.
#[derive(Debug)]
pub struct GitSourceError {
    operation: &'static str,
    repository: PathBuf,
    detail: Box<str>,
    source: Option<io::Error>,
}

impl GitSourceError {
    /// A Git process that could not be executed at all.
    pub fn io(operation: &'static str, repository: &Path, source: io::Error) -> Self {
        Self {
            operation,
            repository: repository.to_owned(),
            detail: "Git process could not be executed".into(),
            source: Some(source),
        }
    }

    /// A Git process that ran and refused, rendered from its own diagnostics.
    pub fn command(operation: &'static str, repository: &Path, output: &Output) -> Self {
        let detail = String::from_utf8_lossy(trim_ascii(&output.stderr));
        let detail = if detail.is_empty() {
            format!("git exited with {}", output.status)
        } else {
            detail.into_owned()
        };
        Self {
            operation,
            repository: repository.to_owned(),
            detail: detail.into_boxed_str(),
            source: None,
        }
    }

    /// A Git process that succeeded and returned output this reader cannot use.
    pub fn output(operation: &'static str, repository: &Path, detail: impl Into<Box<str>>) -> Self {
        Self {
            operation,
            repository: repository.to_owned(),
            detail: detail.into(),
            source: None,
        }
    }
}

impl fmt::Display for GitSourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "cannot {} Git repository {}: {}",
            self.operation,
            self.repository.display(),
            self.detail
        )?;
        if let Some(source) = &self.source {
            write!(formatter, ": {source}")?;
        }
        Ok(())
    }
}

impl Error for GitSourceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_ref().map(|source| source as _)
    }
}

/// Discover the repository worktree root from `path`.
pub async fn discover_repository_root(path: &Path) -> Result<PathBuf, GitSourceError> {
    git_path_output(
        path,
        &["rev-parse", "--path-format=absolute", "--show-toplevel"],
        "discover worktree root",
    )
    .await
}

async fn git_path_output(
    repository: &Path,
    args: &[&str],
    operation: &'static str,
) -> Result<PathBuf, GitSourceError> {
    let output = git_output(repository, args, operation).await?;
    let bytes = one_output_line(&output.stdout, operation, repository)?;
    Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())))
}

async fn git_output(
    repository: &Path,
    args: &[&str],
    operation: &'static str,
) -> Result<Output, GitSourceError> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(repository)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|source| GitSourceError::io(operation, repository, source))?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(GitSourceError::command(operation, repository, &output))
    }
}
