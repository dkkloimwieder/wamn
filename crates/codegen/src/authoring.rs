//! The authored manifest, `wamn.k`, and its compiled form, `wamn.json` in the
//! package's build output (logical path `generated/wamn.json`).
//!
//! A package authors its manifest in KCL. The generator compiles `wamn.k` with
//! the pinned `kcl` CLI against the `manifest` schema module that ships in this
//! crate. Generation adds the members it derives, such as each custom
//! operation's relations, and writes the JSON to the package's
//! [output directory](wamn_build_output::output_root).
//! The author states none of these generated members. Consumers read that file, while authored
//! publication facts come from the compiled operation description.
//! Every package under `packages/` authors `wamn.k`.
//! `compile_authored_manifest` refuses an authored `wamn.json` beside `wamn.k`.
//! Unpacked artifacts retain their compiled `generated/wamn.json`.

#[cfg(test)]
use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use wamn_build_output::COMPILED_MANIFEST_NAME;
use wamn_package::manifest::AuthoredManifest;
use wamn_package::manifest::{CommandIdempotence, ENVELOPE, RAW_BODY_MAXIMUM};

const SCHEMA_MODULE: &str = include_str!("../kcl/manifest/manifest.k");
const SCHEMA_MODULE_DECLARATION: &str = include_str!("../kcl/manifest/kcl.mod");

/// Compile a package's `wamn.k` to its authored form: every fact the author
/// states and no derived member
/// (docs/architecture/data-access.md#application-declarations).
///
/// The authored form may leave out the type of a statement parameter or row
/// value. The build derives those types from PostgreSQL.
///
/// # Errors
///
/// When the package also holds a hand-written `wamn.json`, when no `kcl` runs,
/// when KCL refuses the file, or when the file states a derived member.
pub(crate) fn compile_authored_manifest(package_root: &Path) -> Result<AuthoredManifest> {
    ensure!(
        !package_root.join(COMPILED_MANIFEST_NAME).exists(),
        "{}: the manifest is authored in wamn.k; {COMPILED_MANIFEST_NAME} is generated",
        package_root.display()
    );
    let bytes =
        crate::kcl::compile_package(package_root, SCHEMA_MODULE_DECLARATION, SCHEMA_MODULE)?;
    let mut manifest: AuthoredManifest =
        serde_json::from_slice(&bytes).context("parse the authored manifest")?;
    for operation in manifest.custom_operations.values_mut() {
        if operation.idempotent_by == Some(CommandIdempotence::Claim) {
            operation
                .input
                .raw_body_maximum
                .get_or_insert(RAW_BODY_MAXIMUM);
            operation.input.envelope.get_or_insert(ENVELOPE);
        }
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{apply_statement_types, prepare_source};
    use crate::generate::{
        GenerationInput, StatementTransactionality, derive_model, generate_described, sql_corpus,
    };
    use wamn_build_output::AUTHORED_MANIFEST;
    use wamn_component_policy::PackageManifest;
    use wamn_schema::ir::CatalogIr;

    #[test]
    fn screen_topic_overlay_needs_no_component_or_sql() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::write(
            root.path().join(AUTHORED_MANIFEST),
            r#"import manifest
manifest.Package {
    package = {id = "overlay", version = "1.0.0"}
    custom_operations = {
        "reading.live" = manifest.ScreenTopic("reading.live") {
            topics = ["edge_device.reading.*"]
        }
    }
}
"#,
        )?;
        let source = prepare_source(root.path())?;
        let mut manifest = apply_statement_types(
            source.manifest().clone(),
            &std::collections::BTreeMap::new(),
        )?;
        let catalog = CatalogIr::new(Vec::new());
        derive_model(&catalog, &mut manifest, &[], &[])?;
        let transactions = StatementTransactionality::default();
        let input = GenerationInput::new(&catalog, &[], &transactions);
        let corpus = sql_corpus(&input, &manifest)?;
        assert!(corpus.statements.is_empty());
        let mut package = generate_described(&input, &manifest, &corpus)?;
        let operations = package.take_operations();
        assert_eq!(
            operations["reading.live"].operation.operation.as_str(),
            "overlay:reading/live@1.0.0"
        );
        for file in package.files() {
            assert!(!file.path().starts_with("generated/wit/"));
            match file.path() {
                crate::generate::publication::ATTACHMENTS
                | crate::generate::publication::COMPONENTS => {
                    assert!(
                        serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(
                            file.bytes()
                        )?
                        .is_empty()
                    );
                }
                "generated/openapi.json" => {
                    let api: serde_json::Value = serde_json::from_slice(file.bytes())?;
                    assert!(api["paths"].as_object().unwrap().is_empty());
                }
                _ => {}
            }
        }
        Ok(())
    }

    #[test]
    fn handler_transaction_reaches_the_manifest() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/fixtures");
        for (package, handler, expected) in [
            ("platform_fixture_overlay", "notice.forward", true),
            ("edge_repeater", "reading.repeat", false),
        ] {
            let source = prepare_source(&fixtures.join(package)).unwrap();
            let manifest = apply_statement_types(
                source.manifest().clone(),
                &std::collections::BTreeMap::new(),
            )
            .unwrap();
            assert_eq!(
                manifest.custom_operations[handler].begins_host_transaction(),
                expected
            );
        }
    }

    #[test]
    fn authored_signed_reads_reach_the_generated_result() {
        let root = std::env::temp_dir().join(format!("wamn-signed-result-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let source = r#"import manifest
manifest.Package {
    package = {id = "files", version = "1.0.0"}
    models = {}
    custom_operations = {
        "file.read" = manifest.Command("file.read") {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            result = {signed_reads = {document = {lifetime_seconds = 300}}}
        }
    }
    components = {files = {}}
}
"#;
        fs::write(root.join(AUTHORED_MANIFEST), source).unwrap();
        let wit = root.join("component/wit/deps/files-file");
        fs::create_dir_all(&wit).unwrap();
        fs::write(wit.join("custom.wit"), r"
interface read {
    use wamn:node/types@0.2.0.{node-context, node-error};
    type uuid = string;
    enum read-request { request }
    record invalid-input-detail { field: string }
    record permission-denied-detail { operation: string }
    variant read-error {
        internal-error,
        invalid-input(invalid-input-detail),
        permission-denied(permission-denied-detail),
    }
    record read-item { request-id: string, input: result<read-request, invalid-input-detail> }
    record read-result { document: uuid }
    record read-outcome { request-id: string, outcome: result<read-result, read-error> }
    run: async func(ctx: node-context, input: list<read-item>) -> result<list<read-outcome>, node-error>;
}
").unwrap();
        let source = prepare_source(&root);
        fs::remove_dir_all(&root).unwrap();
        let source = source.unwrap();
        let mut manifest = apply_statement_types(
            source.manifest().clone(),
            &std::collections::BTreeMap::new(),
        )
        .unwrap();
        let mut document = serde_json::to_value(&manifest).unwrap();
        document["custom_operations"]["file.read"]
            .as_object_mut()
            .unwrap()
            .remove("relations");
        let catalog = CatalogIr::new(Vec::new());
        derive_model(&catalog, &mut manifest, &[], &[]).unwrap();
        let transactions = StatementTransactionality::default();
        let input = GenerationInput::new(&catalog, &[], &transactions);
        let corpus = sql_corpus(&input, &manifest).unwrap();
        let mut package = generate_described(&input, &manifest, &corpus).unwrap();
        let result = package
            .take_operations()
            .remove("file.read")
            .unwrap()
            .result
            .unwrap();
        assert_eq!(
            result.signed_reads["document"].lifetime_seconds().unwrap(),
            300
        );

        for (member, value) in [
            ("relations", serde_json::json!([])),
            ("changes_source", serde_json::Value::Null),
        ] {
            let mut invalid = document.clone();
            invalid["custom_operations"]["file.read"][member] = value;
            let bytes = serde_json::to_vec(&invalid).unwrap();
            assert!(PackageManifest::from_authored_slice(&bytes).is_err());
        }
        for seconds in [0, 901] {
            let mut invalid = document.clone();
            invalid["custom_operations"]["file.read"]["result"]["signed_reads"]["document"]["lifetime_seconds"] =
                seconds.into();
            assert!(
                PackageManifest::from_authored_slice(&serde_json::to_vec(&invalid).unwrap())
                    .is_err()
            );
        }
        for (member, value) in [
            ("visibility", serde_json::json!("private")),
            (
                "result.fields",
                serde_json::json!([{ "path": "other", "type": "uuid", "nullable": false }]),
            ),
            (
                "result.fields",
                serde_json::json!([{ "path": "document", "type": "text", "nullable": false }]),
            ),
        ] {
            let mut invalid = document.clone();
            if member == "visibility" {
                invalid["custom_operations"]["file.read"][member] = value;
            } else {
                invalid["custom_operations"]["file.read"]["result"]["fields"] = value;
            }
            assert!(
                PackageManifest::from_authored_slice(&serde_json::to_vec(&invalid).unwrap())
                    .is_err()
            );
        }
        for field in ["workflows", "registration"] {
            let mut invalid = document.clone();
            if field == "workflows" {
                invalid[field] = serde_json::json!({});
            } else {
                invalid["custom_operations"]["file.read"][field] = serde_json::json!({});
            }
            assert!(
                PackageManifest::from_authored_slice(&serde_json::to_vec(&invalid).unwrap())
                    .is_err()
            );
        }
    }
}
