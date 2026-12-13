use anyhow::{Context as _, ensure};
use std::path::{Component, Path, PathBuf};
use wamn_package::package_schema::{MigrationSource, PackageDirectory};

const MIGRATION_DIRECTORIES: [&str; 2] = ["migrations", "history"];

/// A package tree and the digest of the verified package artifact it was
/// opened from. The opener holds the digest in memory and passes it here; no
/// file in the tree carries it (docs/operations/building.md#reading-a-pushed-package).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRoot {
    pub path: PathBuf,
    pub artifact_digest: Option<wamn_digest::Digest>,
}

/// Read the exact package bytes of `root`, with the artifact digest it carries.
pub fn read_package_root(root: &PackageRoot) -> anyhow::Result<PackageDirectory> {
    Ok(PackageDirectory {
        artifact_digest: root.artifact_digest,
        ..read_package_directory(&root.path)?
    })
}

/// Read the exact package bytes under `root`. The migrations are sorted by
/// file name, so the result does not depend on the file system order. A tree
/// carries no artifact digest, so the result has none
/// ([`read_package_root`] adds it).
pub fn read_package_directory(root: &Path) -> anyhow::Result<PackageDirectory> {
    let manifest_path = wamn_build_output::package_manifest_path(root);
    let manifest_bytes = std::fs::read(&manifest_path)
        .with_context(|| format!("read {}", manifest_path.display()))?;
    Ok(PackageDirectory {
        manifest_bytes,
        migrations: read_migrations(root)?,
        artifact_digest: None,
    })
}

pub fn migration_root(root: &Path) -> PathBuf {
    if wamn_build_output::is_authored(root) && !root.join("generated").is_dir() {
        wamn_build_output::output_root(root)
    } else {
        root.to_owned()
    }
}

pub(super) fn is_migration_path(path: &Path) -> bool {
    let mut components = path.components();
    matches!(
        (components.next(), components.next(), components.next()),
        (Some(Component::Normal(directory)), Some(Component::Normal(_)), None)
            if MIGRATION_DIRECTORIES.iter().any(|name| directory == *name)
    )
}

/// Read regular files at the depth SQLx uses for migrations.
pub(super) fn read_migrations(root: &Path) -> anyhow::Result<Vec<MigrationSource>> {
    let root = migration_root(root);
    migration_paths(&root)?
        .into_iter()
        .map(|relative_path| {
            let path = root.join(&relative_path);
            Ok(MigrationSource {
                relative_path,
                bytes: std::fs::read(&path).with_context(|| format!("read {}", path.display()))?,
            })
        })
        .collect()
}

/// List migration files relative to a resolved migration directory.
pub fn migration_paths(root: &Path) -> anyhow::Result<Vec<String>> {
    let mut migrations = Vec::new();
    for relative in MIGRATION_DIRECTORIES {
        let directory = root.join(relative);
        let metadata = match std::fs::symlink_metadata(&directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", directory.display()));
            }
        };
        ensure!(
            metadata.is_dir(),
            "{} is not a directory",
            directory.display()
        );
        let entries = std::fs::read_dir(&directory)
            .with_context(|| format!("read {}", directory.display()))?;
        for entry in entries {
            let entry = entry.context("read package migration directory entry")?;
            let path = entry.path();
            let type_ = entry
                .file_type()
                .with_context(|| format!("inspect {}", path.display()))?;
            if type_.is_dir() {
                continue;
            }
            ensure!(type_.is_file(), "{} is not a regular file", path.display());
            let name = entry.file_name();
            let file_name = name
                .to_str()
                .with_context(|| format!("{} is not UTF-8", path.display()))?;
            migrations.push(format!("{relative}/{file_name}"));
        }
    }
    migrations.sort_unstable();
    Ok(migrations)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::{MigrationSource, read_migrations};

    #[test]
    fn read_migrations_skips_subdirectories_and_refuses_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("migrations");
        let nested = directory.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("2_nested.sql"), b"SELECT 2;").unwrap();
        let direct = directory.join("1_initial.sql");
        std::fs::write(&direct, b"SELECT 1;").unwrap();

        assert_eq!(
            read_migrations(root.path()).unwrap(),
            [MigrationSource {
                relative_path: "migrations/1_initial.sql".to_owned(),
                bytes: b"SELECT 1;".to_vec(),
            }]
        );

        symlink(&direct, directory.join("3_link.sql")).unwrap();
        assert!(read_migrations(root.path()).is_err());
    }
}
