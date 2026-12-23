//! Bundle the same finished packages that prepare-tests builds.

use std::fs;
use std::path::{Path, PathBuf};
use wamn_component_admission::EngineComponentAdmission;
use wamn_release::release_package::{edge_bundle::write, verify_package};

fn prepared(package: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/target/wamn")
        .join(package)
}

#[test]
fn repeated_builds_pin_the_same_files_and_refuse_an_existing_directory() {
    let directory = tempfile::tempdir().unwrap();
    let package = prepared("edge_device");
    let grants = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/fixtures/edge_device/grants.yaml");
    let build = |name: &str| {
        write(
            &EngineComponentAdmission,
            &package,
            &grants,
            &directory.path().join(name),
        )
    };
    let first = build("first").expect("Run `cargo xtask prepare-tests` first.");
    assert_eq!(first, build("second").unwrap());
    let existing = directory.path().join("existing");
    fs::create_dir(&existing).unwrap();
    assert!(build("existing").is_err());
    assert!(existing.read_dir().unwrap().next().is_none());
}

#[test]
fn invalid_roles_and_unknown_operations_leave_no_bundle() {
    let directory = tempfile::tempdir().unwrap();
    let package = prepared("edge_device");
    verify_package(&EngineComponentAdmission, &package)
        .expect("Run `cargo xtask prepare-tests` first.");
    let grants = directory.path().join("grants.yaml");
    let output = directory.path().join("bundle");
    for input in ["admin: [unknown.operation]", "invalid role: [label.print]"] {
        fs::write(&grants, input).unwrap();
        assert!(write(&EngineComponentAdmission, &package, &grants, &output).is_err());
        assert!(!output.exists());
    }
}

#[test]
fn a_package_with_sql_cannot_run_on_the_edge() {
    assert_refused("platform_fixture");
}

#[test]
fn a_component_that_calls_other_devices_cannot_run_on_the_edge() {
    assert_refused("edge_caller");
}

fn assert_refused(package: &str) {
    let directory = tempfile::tempdir().unwrap();
    let package = prepared(package);
    verify_package(&EngineComponentAdmission, &package)
        .expect("Run `cargo xtask prepare-tests` first.");
    let grants = directory.path().join("grants.yaml");
    fs::write(&grants, "{}").unwrap();
    let output = directory.path().join("bundle");
    assert!(write(&EngineComponentAdmission, &package, &grants, &output).is_err());
    assert!(!output.exists());
}
