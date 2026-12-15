//! The compile step of `wamn.k`
//! (docs/architecture/data-access.md#application-declarations).
//!
//! Each test writes a package with a `wamn.k` to its own directory and runs the
//! pinned `kcl` CLI. Run `mise install` to install it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use wamn_build_output::COMPILED_MANIFEST_NAME;
use wamn_component_policy::PackageManifest;

use crate::build::{apply_statement_types, prepare_source};

struct Package(PathBuf);

impl Package {
    fn new(source: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // The package lies in its own scratch directory, beside the
        // `target/wamn` directory that holds its build output.
        let root = std::env::temp_dir()
            .join(format!(
                "wamn-manifest-authoring-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))
            .join("package");
        std::fs::create_dir_all(&root).expect("create the package");
        std::fs::write(root.join("wamn.k"), source).expect("write wamn.k");
        let wit = root.join("component/wit/deps/fixture-widget");
        std::fs::create_dir_all(&wit).unwrap();
        std::fs::write(wit.join("custom.wit"), r"
interface archive {
    use wamn:node/types@0.2.0.{node-context, node-error};
    type uuid = string;
    record archive-request { id: uuid }
    record invalid-input-detail { field: string }
    record permission-denied-detail { operation: string }
    variant archive-error {
        invalid-input(invalid-input-detail),
        permission-denied(permission-denied-detail),
        internal-error,
    }
    record archive-item { request-id: string, input: result<archive-request, invalid-input-detail> }
    record archive-result { id: uuid }
    record archive-outcome { request-id: string, outcome: result<archive-result, archive-error> }
    run: async func(ctx: node-context, input: list<archive-item>) -> result<list<archive-outcome>, node-error>;
}
").unwrap();
        Self(root)
    }

    fn root(&self) -> &Path {
        &self.0
    }

    fn compile(&self) -> anyhow::Result<PackageManifest> {
        let source = prepare_source(self.root())?;
        let manifest = apply_statement_types(
            source.manifest().clone(),
            &std::collections::BTreeMap::new(),
        )?;
        manifest.refuse_authored_stamps()?;
        manifest.validate()?;
        Ok(manifest)
    }

    fn refusal(&self) {
        self.compile().expect_err("wamn.k must not compile");
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        if let Some(scratch) = self.0.parent() {
            let _ = std::fs::remove_dir_all(scratch);
        }
    }
}

/// A package with one model and one command. `{model}` and `{command}` stand
/// for extra lines of each.
fn source(model: &str, command: &str) -> String {
    format!(
        r#"import manifest

manifest.Package {{
    package = {{id = "fixture", version = "1.0.0"}}
    models = {{
        widget = manifest.Model("widget", "fixture") {{
            table = "widget"
            owner = "fixture"
            default_sort = {{field = "id", direction = "descending"}}
            audit_log = {{columns = ["created_at"], retention = "P30D"}}
            operations: {{
                get: {{result = "one", revision_field = "row_version"}}
                query: {{result = "page"}}
            }}
{model}
        }}
    }}
    custom_operations = {{
        "widget.archive" = manifest.Command("widget.archive") {{
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
{command}
        }}
    }}
    connections = {{}}
    components = {{fixture = {{}}}}
}}
"#
    )
}

#[test]
fn changes_declarations_round_trip() {
    let defaults = Package::new(&source("", "")).compile().unwrap();
    assert!(defaults.models["widget"].changes_enabled());

    let explicit = Package::new(&source(
        "            operations: {query: {changes = False}}",
        "",
    ))
    .compile()
    .unwrap();
    assert!(!explicit.models["widget"].changes_enabled());
}

#[test]
fn a_model_changes_declaration_is_refused() {
    Package::new(&source("            changes = False", "")).refusal();
}

#[test]
fn a_stated_stamp_column_is_refused() {
    let package = Package::new(&source(
        r#"            server_owned_fields = ["updated_by"]"#,
        "",
    ));
    package.refusal();
}

#[test]
fn a_derived_member_is_refused() {
    let relations = Package::new(&source(
        "",
        r#"            relations = [{$schema = "fixture", table = "widget"}]"#,
    ));
    relations.refusal();

    let conflict = Package::new(&source(
        "",
        r#"            error_details = {idempotency_conflict = {required = ["field"]}}"#,
    ));
    conflict.refusal();
}
#[test]
fn a_wrong_enum_value_fails_at_compile_with_its_path() {
    for (model, command, _) in [
        (
            "",
            r#"            statements = {archive = {fetch = "several", binds = []}}"#,
            "several",
        ),
        ("", r#"            transaction = "always""#, "always"),
        (
            r#"            operations: {query: {filters = [{field = "code", match = "fuzzy"}]}}"#,
            "",
            "fuzzy",
        ),
    ] {
        let package = Package::new(&source(model, command));
        package.refusal();
    }
}

#[test]
fn an_operation_assigned_with_equals_is_refused() {
    let package = Package::new(&source("", "").replace(
        "            operations: {\n                get: {result = \"one\", revision_field = \"row_version\"}\n                query: {result = \"page\"}\n            }",
        "            operations = {get = {result = \"one\"}}",
    ));
    package.refusal();
}

#[test]
fn a_hand_written_wamn_json_beside_wamn_k_is_refused() {
    let package = Package::new(&source("", ""));
    std::fs::write(package.root().join(COMPILED_MANIFEST_NAME), "{}")
        .expect("write the hand-written manifest");
    package.refusal();
}

pub(crate) fn tracker_output() -> PathBuf {
    let package =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/apps/wamn_issue_tracker");
    wamn_build_output::output_root(&package)
}

#[test]
fn tracker_published_request_bounds() -> anyhow::Result<()> {
    use anyhow::Context as _;

    let path = tracker_output().join(COMPILED_MANIFEST_NAME);
    let manifest = std::fs::read_to_string(&path)
        .with_context(|| format!("read the built tracker manifest {}", path.display()))?;
    let manifest: PackageManifest = serde_json::from_str(&manifest)?;
    let deploy = manifest
        .deploy
        .as_ref()
        .context("tracker has HTTP routes")?;
    for (name, route) in &deploy.routes {
        assert_eq!(
            route.definition["raw-body-bytes"]["maximum"].as_u64(),
            Some(1_048_576),
            "{name}"
        );
    }

    for command in manifest
        .compiled_operations
        .values()
        .filter(|entry| entry.operation.type_ == wamn_package::OperationType::Command)
    {
        let envelope = command
            .input
            .envelope
            .as_ref()
            .context("command has request bounds")?;
        assert_eq!(
            (envelope.limit.minimum, envelope.limit.maximum),
            (1, 1),
            "{}",
            command.operation.operation
        );
    }
    Ok(())
}
