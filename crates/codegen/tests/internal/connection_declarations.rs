//! Connection declarations carry shape, never deployed catalog authority.
use serde_json::json;
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::ConnectionMode;

use crate::build::{apply_statement_types, prepare_source};

fn manifest() -> serde_json::Value {
    json!({"package":{"id":"fixture","version":"1.0.0"},
        "models":{},"components":{"fixture":{}},
        "custom_operations":{"fixture.call":{
            "type":"command","visibility":"public","permission":"fixture.call",
            "idempotent_by":"stateless","input":{"fields":[]},
            "result":{"class":"one","fields":[{"path":"id","type":"uuid","nullable":false}]},
            "errors":["invalid_input","permission_denied","internal_error"]}},
        "connections":{"signed-server":{"interface":"wamn:modbus/read@1.0.0","mode":"read"}}})
}

#[test]
fn edge_connections_need_no_catalog_requirement() {
    let mut value = manifest();
    value["connections"] = json!({});
    value["components"]["fixture"]["edge_connections"] = json!(true);
    let parsed =
        PackageManifest::from_authored_slice(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(parsed.components["fixture"].edge_connections);
    assert!(parsed.connections.is_empty());
}

#[test]
fn connection_shape_round_trips_without_a_catalog() {
    let value = manifest();
    let parsed =
        PackageManifest::from_authored_slice(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(
        parsed.connections["signed-server"].mode,
        ConnectionMode::Read
    );
    assert_eq!(
        serde_json::to_value(parsed).unwrap()["connections"],
        value["connections"]
    );
}

#[test]
fn connection_shape_refuses_missing_invalid_and_value_fields() {
    for entry in [
        json!({"mode":"read"}),
        json!({"interfaces":["wamn:connection/http@0.1.0"]}),
        json!({"integration_type":"http","mode":"read"}),
        json!({"integration":"http","mode":"read"}),
        json!({"interface":"invalid","mode":"read"}),
        json!({"interfaces":[],"mode":"read"}),
        json!({"interface":"wamn:connection/http@0.1.0","mode":"execute"}),
        json!({"interface":"wamn:connection/http@0.1.0","mode":"read","url":"https://example.com"}),
        json!({"interface":"wamn:connection/http@0.1.0","mode":"read","credential":"secret"}),
        json!({"interface":"wamn:connection/http@0.1.0","mode":"read","parameters":{}}),
    ] {
        let mut value = manifest();
        value["connections"]["signed-server"] = entry;
        assert!(
            PackageManifest::from_authored_slice(&serde_json::to_vec(&value).unwrap()).is_err(),
            "{value}"
        );
    }
}

#[test]
fn kcl_requires_interfaces_mode_and_no_values() {
    let directory =
        std::env::temp_dir().join(format!("wamn-connections-kcl-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("wamn.k");
    let wit = directory.join("component/wit/deps/fixture-fixture");
    std::fs::create_dir_all(&wit).unwrap();
    std::fs::write(
        wit.join("custom.wit"),
        r"
interface call {
    use wamn:node/types@0.2.0.{node-context, node-error};
    type uuid = string;
    enum call-request { request }
    record invalid-input-detail { field: string }
    record permission-denied-detail { operation: string }
    variant call-error {
        internal-error,
        invalid-input(invalid-input-detail),
        permission-denied(permission-denied-detail),
    }
    record call-item { request-id: string, input: result<call-request, invalid-input-detail> }
    record call-result { id: uuid }
    record call-outcome { request-id: string, outcome: result<call-result, call-error> }
    run: async func(ctx: node-context, input: list<call-item>) -> result<list<call-outcome>, node-error>;
}
",
    )
    .unwrap();
    for (entry, valid) in [
        (
            r#"interface = "example:meter/read@1.0.0", mode = "read""#,
            true,
        ),
        (
            r#"interface = "wamn:connection/http@0.1.0", mode = "write""#,
            true,
        ),
        (
            r#"interface = "wasmcloud:blobstore/blobstore@0.1.0", mode = "write""#,
            true,
        ),
        (r#"integration = "http""#, false),
        (r#"mode = "read""#, false),
        (r#"interfaces = [], mode = "read""#, false),
        (r#"interface = "", mode = "read""#, false),
        (r#"integration = "http", mode = "execute""#, false),
        (
            r#"integration = "http", mode = "read", url = "https://example.com""#,
            false,
        ),
    ] {
        std::fs::write(
            &path,
            format!(
                r#"import manifest
manifest.Package {{
 package = {{id = "fixture", version = "1.0.0"}}
 models = {{}}
 components = {{fixture = {{}}}}
 custom_operations = {{"fixture.call" = manifest.Command("fixture.call") {{
  connection = None
  transaction = None
  automatic_retry = None
  idempotent_by = "stateless"
 }}}}
 connections = {{erp = {{{entry}}}}}
}}
"#
            ),
        )
        .unwrap();
        let compiled = prepare_source(&directory).and_then(|source| {
            let manifest = apply_statement_types(
                source.manifest().clone(),
                &std::collections::BTreeMap::new(),
            )?;
            manifest.refuse_authored_stamps()?;
            manifest.validate()?;
            Ok(manifest)
        });
        assert_eq!(compiled.is_ok(), valid, "{entry}: {compiled:?}");
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn connection_names_use_the_same_label_rule_as_install() {
    for (name, valid) in [
        ("a".to_owned(), true),
        ("a".repeat(63), true),
        ("a".repeat(64), false),
        ("with-digits-42".to_owned(), true),
        (String::new(), false),
        ("Upper".to_owned(), false),
        ("has_underscore".to_owned(), false),
        ("1first".to_owned(), false),
        ("two.words".to_owned(), false),
    ] {
        let mut value = manifest();
        let declaration = value["connections"]["signed-server"].clone();
        value["connections"] = json!({name.clone(): declaration});
        let parsed = PackageManifest::from_authored_slice(&serde_json::to_vec(&value).unwrap());
        assert_eq!(parsed.is_ok(), valid, "{name:?}: {parsed:?}");
    }
}
