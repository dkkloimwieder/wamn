//! Reject tracked files in `generated` and `.sqlx` directories under `apps/`.
//!
//! `wamn build` writes package output to `apps/target/wamn/<package>`.
//!
//! Committed PostgreSQL describe evidence under `.wamn/describe/` is a build input.
//! Git also tracks fixtures and expected results under `tests/`.

use std::path::Path;
use std::process::Command;

use super::Problems;

pub(super) fn report_problems(root: &Path, problems: &mut Problems) {
    let output = match Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output()
    {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            problems.push(format!(
                "git ls-files failed:\n{}",
                String::from_utf8_lossy(&output.stderr)
            ));
            return;
        }
        Err(error) => {
            problems.push(format!("list tracked files: {error}"));
            return;
        }
    };
    for path in output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|path| std::str::from_utf8(path).ok())
    {
        problems.require(!is_build_output(path), || {
            format!("{path}: generated output is build output, not a tracked file")
        });
    }
}

fn is_build_output(path: &str) -> bool {
    let components = path.split('/').collect::<Vec<_>>();
    components.first() == Some(&"apps")
        && components
            .iter()
            .any(|component| *component == "generated" || *component == ".sqlx")
}
