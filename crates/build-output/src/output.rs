//! Paths between a package's source and build output.

use anyhow::{Context as _, Result, ensure};
use std::path::{Path, PathBuf};

/// Each package has a directory under `packages/target/wamn` in the workspace.
const BUILD_OUTPUT: &str = "target/wamn";

/// Directories that contain authored packages in the workspace.
pub const PACKAGE_DIRECTORIES: [&str; 3] = ["apps", "fixtures", "integrations"];

/// The directory that holds the build output of the package at `package_root`.
///
/// Every reader of build output, and the writer that materializes it, resolves
/// the directory here. A logical path such as `generated/sql/...`, which a
/// contract or a release names, keeps its spelling. Its file lies at the same
/// path below this directory, without the `generated/` prefix.
///
/// The directory is, in order:
/// - `<package_root>/generated` when it exists. An unpacked package artifact
///   keeps its `generated/` layer paths, and so does a test fixture.
/// - `package_root` itself when it is a build output directory, that is when
///   it lies directly below a `target/wamn` directory. A manifest in the build
///   output names its own directory as its package root.
/// - otherwise `<workspace>/target/wamn/<name>`, where `<name>` is the package
///   directory's name. Applications use one workspace. The name equals the package id.
#[must_use]
pub fn output_root(package_root: &Path) -> PathBuf {
    let unpacked = package_root.join("generated");
    if unpacked.is_dir() {
        return unpacked;
    }
    if is_build_output(package_root) {
        return package_root.to_owned();
    }
    match package_root.file_name() {
        Some(name) => package_workspace(package_root)
            .join(BUILD_OUTPUT)
            .join(name),
        None => match package_root.canonicalize() {
            Ok(canonical) if canonical.file_name().is_some() => output_root(&canonical),
            _ => package_root.join("..").join(BUILD_OUTPUT),
        },
    }
}

/// Find the nearest Cargo workspace above the package.
/// If no ancestor declares a workspace, use the package's parent.
pub fn package_workspace(package_root: &Path) -> PathBuf {
    if package_root.is_relative()
        && let Ok(absolute) = std::path::absolute(package_root)
    {
        return package_workspace(&absolute);
    }
    if package_root.file_name().is_none() {
        if let Ok(canonical) = package_root.canonicalize()
            && canonical.file_name().is_some()
        {
            return package_workspace(&canonical);
        }
        return package_root.join("..");
    }
    let parent = package_root.parent().unwrap_or(Path::new(""));
    parent
        .ancestors()
        .find(|directory| {
            std::fs::read_to_string(directory.join("Cargo.toml"))
                .ok()
                .and_then(|manifest| manifest.parse::<toml::Table>().ok())
                .is_some_and(|manifest| {
                    manifest.get("workspace").is_some_and(toml::Value::is_table)
                })
        })
        .unwrap_or(parent)
        .to_owned()
}

/// Whether `directory` lies directly below a `target/wamn` directory.
fn is_build_output(directory: &Path) -> bool {
    let Some(wamn) = directory.parent() else {
        return false;
    };
    wamn.file_name().is_some_and(|name| name == "wamn")
        && wamn
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "target")
}

/// Whether a path belongs to the source tree, excluding generated output and dependencies.
///
/// The path can name a new or deleted file or directory.
#[must_use]
pub fn is_input_path(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        !relative.ancestors().any(|path| path.ends_with("web/dist"))
            && relative.components().all(|component| {
                !matches!(
                    component.as_os_str().to_str(),
                    Some("target" | "generated" | "node_modules" | ".git")
                )
            })
    })
}

/// Resolve a workspace build directory to its package source root.
///
/// # Errors
///
/// When the path does not name `<workspace>/target/wamn/<package>`.
pub fn source_root(output: &Path) -> Result<PathBuf> {
    ensure!(
        is_build_output(output),
        "{} is not a workspace package output under target/wamn",
        output.display()
    );
    let workspace = output
        .ancestors()
        .nth(3)
        .filter(|path| !path.as_os_str().is_empty())
        .with_context(|| format!("{} has no package workspace parent", output.display()))?;
    let package = output
        .file_name()
        .and_then(|name| name.to_str())
        .with_context(|| format!("{} has no UTF-8 package name", output.display()))?
        .parse::<wamn_package::PackageName>()?;
    for group in PACKAGE_DIRECTORIES {
        let source = workspace.join(group).join(package.as_str());
        if crate::is_authored(&source) {
            return Ok(source);
        }
    }
    Ok(workspace.join(package.as_str()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::output_root;

    #[test]
    fn relative_package_finds_the_workspace_above_the_current_directory() {
        let package = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let relative = Path::new(package.path().file_name().unwrap());
        assert_eq!(output_root(relative), output_root(package.path()));
    }

    #[test]
    fn nested_package_uses_the_nearest_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().join("packages");
        let package = workspace.join("apps/example");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join(crate::AUTHORED_MANIFEST), "").unwrap();
        for root in [directory.path(), &workspace] {
            std::fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        }
        let output = workspace.join("target/wamn/example");
        assert_eq!(output_root(&package), output);
        assert_eq!(super::source_root(&output).unwrap(), package);
    }

    #[test]
    fn standalone_packages_use_the_parent_and_outputs_are_their_own() {
        assert_eq!(
            output_root(Path::new("/repository/example")),
            Path::new("/repository/target/wamn/example")
        );
        let output = Path::new("/repository/packages/target/wamn/example");
        assert_eq!(output_root(output), output);
    }

    #[test]
    fn an_unpacked_artifact_keeps_its_generated_directory() {
        let root = std::env::temp_dir().join(format!("wamn-output-root-{}", std::process::id()));
        std::fs::create_dir_all(root.join("generated")).expect("create the unpacked tree");
        assert_eq!(output_root(&root), root.join("generated"));
        std::fs::remove_dir_all(&root).expect("remove the unpacked tree");
    }
}
