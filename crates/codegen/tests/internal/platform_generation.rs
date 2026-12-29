use serde_json::{Value, json};
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::ManifestErrorType as GenerateErrorType;
use wamn_package::manifest::validate_operation_vocabulary;
use wamn_schema::ir::{
    CatalogIr, Exclusion, ExclusionAccessMethod, ExclusionElement, ExclusionKey,
};

use super::{AuthoredSql, GeneratedPackage, derive_model};

#[path = "../support/platform_fixture.rs"]
mod fixture;
#[path = "../support/platform_claim.rs"]
mod platform_claim;

#[path = "../support/platform_protocol.rs"]
mod platform_protocol;

#[path = "../support/platform_errors.rs"]
mod platform_errors;

fn description_json(package: &GeneratedPackage, local: &str, part: &str) -> Value {
    serde_json::to_value(&package.operations[local]).unwrap()[part].clone()
}

fn parsed(value: &Value) -> PackageManifest {
    PackageManifest::from_slice(&serde_json::to_vec(value).expect("serialize manifest"))
        .expect("parse manifest")
}

#[test]
fn the_generated_update_lists_its_exclusion_constraint() {
    let name = "widget_maker_id_excl";
    let catalog = fixture::catalog();
    let tables = catalog
        .tables()
        .iter()
        .cloned()
        .map(|table| {
            if table.name() == "widget" {
                let constraint = Exclusion::new(
                    name,
                    ExclusionAccessMethod::Gist,
                    vec![ExclusionKey::new(ExclusionElement::column("maker_id"), "=")],
                    ["maker_id"],
                )
                .expect("valid exclusion constraint");
                table.with_exclusions(vec![constraint])
            } else {
                table
            }
        })
        .collect();
    let catalog = CatalogIr::new(tables).with_views(catalog.views().to_vec());
    let package = fixture::generate_with(&catalog, &fixture::manifest());
    let source = package
        .files()
        .iter()
        .find(|file| file.path() == "generated/wamn/widget.rs")
        .expect("generated widget accessors");
    let source = std::str::from_utf8(source.bytes()).expect("generated Rust is UTF-8");
    let module = syn::parse_file(source).expect("generated Rust parses");
    let exclusions = module
        .items
        .into_iter()
        .find_map(|item| match item {
            syn::Item::Const(item) if item.ident == "UPDATE_EXCLUSION_CONSTRAINTS" => {
                Some(item.expr)
            }
            _ => None,
        })
        .expect("generated update exclusion list");
    let syn::Expr::Reference(reference) = *exclusions else {
        panic!("the exclusion list must be a slice");
    };
    let syn::Expr::Array(array) = *reference.expr else {
        panic!("the exclusion list must name its constraints");
    };
    assert!(array.elems.iter().any(|element| {
        matches!(
            element,
            syn::Expr::Lit(literal) if matches!(&literal.lit, syn::Lit::Str(value) if value.value() == name)
        )
    }));
}

#[test]
fn business_error_details_are_closed() {
    let baseline = fixture::manifest();
    let mut platform_detail = baseline.clone();
    platform_detail["custom_operations"]["widget.archive"]["error_details"]["invalid_input"] =
        json!({"required": ["operation"]});
    assert_eq!(
        validate_operation_vocabulary(&parsed(&platform_detail))
            .expect_err("platform error detail was authored")
            .error_type(),
        GenerateErrorType::InvalidOperation
    );

    let mut missing_business_detail = baseline;
    missing_business_detail["custom_operations"]["widget.archive"]["error_details"] = json!({});
    assert_eq!(
        validate_operation_vocabulary(&parsed(&missing_business_detail))
            .expect_err("business error detail was omitted")
            .error_type(),
        GenerateErrorType::InvalidOperation
    );
}

#[test]
fn state_idempotence_requires_its_exact_shape() {
    for guards in [
        json!({}),
        json!({"missing": "expected_edit_version"}),
        json!({"widget": "missing"}),
    ] {
        let mut manifest = fixture::manifest();
        manifest["custom_operations"]["widget.archive"]["idempotent_by"]["state"]["guards"] =
            guards;
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let parsed = PackageManifest::from_slice(&bytes).unwrap();
        assert_eq!(
            validate_operation_vocabulary(&parsed)
                .expect_err("invalid state guard was accepted")
                .error_type(),
            GenerateErrorType::InvalidOperation
        );
    }

    let mut absent = fixture::manifest();
    absent["custom_operations"]["widget.archive"]
        .as_object_mut()
        .unwrap()
        .remove("idempotent_by");
    let error = validate_operation_vocabulary(&parsed(&absent))
        .expect_err("command without idempotence was accepted");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
}

/// `stateless` is for a command with no SQL, whose replay guard is the
/// engine's per request element intent. A command with SQL still names claim or state
/// (owner ruling, `wamn-hxow`).
#[test]
fn stateless_idempotence_is_only_for_a_command_without_sql() {
    let mut manifest = fixture::manifest();
    manifest["custom_operations"]["widget.inspect"] = json!({
        "type": "command",
        "visibility": "public",
        "permission": "widget.inspect",
        "idempotent_by": "stateless",
        "input": {"fields": [
            {"path": "request_id", "type": "text", "nullable": false},
            {"path": "value.note", "type": "text", "nullable": false}
        ]},
        "result": {"class": "one", "fields": [
            {"path": "note", "type": "text", "nullable": false}
        ]},
        "errors": ["invalid_input", "permission_denied", "internal_error"],
        "error_details": {}
    });
    validate_operation_vocabulary(&parsed(&manifest))
        .expect("a stateless command without SQL is accepted");

    let mut with_sql = fixture::manifest();
    with_sql["custom_operations"]["widget.archive"]["idempotent_by"] = json!("stateless");
    let error = validate_operation_vocabulary(&parsed(&with_sql))
        .expect_err("a stateless command with SQL was accepted");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
}

/// The fixture manifest with [`fixture::UNREAD_TABLE`] as an internal relation.
fn with_internal_relation() -> serde_json::Value {
    let mut manifest = fixture::manifest();
    manifest["internal_relations"] = json!({
        (fixture::UNREAD_TABLE): {
            "schema": "inventory", "table": fixture::UNREAD_TABLE, "cdc": "excluded"
        }
    });
    manifest
}

/// Validation refuses the `claim` object: `idempotent_by: claim` is the whole
/// declaration. A claim command must carry the key it claims, and it commits
/// its claim and its work together.
#[test]
fn a_claim_command_declares_no_claim_object() {
    let manifest = platform_claim::manifest();
    fixture::generate_with(&fixture::catalog(), &manifest);

    let mut claim_object = manifest.clone();
    claim_object["custom_operations"]["widget.archive"]["claim"] = json!({
        "table": "widget_command", "identities": {"id": "widget_id"},
        "claim": "claim", "replay": "replay", "finalize": "finalize"
    });
    let error = fixture::try_generate_with(&fixture::catalog(), &claim_object)
        .expect_err("a claim object refuses");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidManifest);

    let mut keyless = manifest.clone();
    keyless["custom_operations"]["widget.archive"]["input"]["fields"][0]["path"] = json!("key");
    let error = validate_operation_vocabulary(&parsed(&keyless)).unwrap_err();
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);

    let mut no_transaction = manifest;
    let operation = no_transaction["custom_operations"]["widget.archive"]
        .as_object_mut()
        .unwrap();
    operation.remove("transaction");
    operation.remove("automatic_retry");
    let error = validate_operation_vocabulary(&parsed(&no_transaction)).unwrap_err();
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
}

/// A model can say how its rows leave without publishing a route that removes
/// them: only its command SQL deletes. A delete action still needs its mode.
#[test]
fn a_delete_mode_needs_no_delete_route() {
    let mut manifest = fixture::manifest();
    manifest["models"]["widget"]["operations"]
        .as_object_mut()
        .unwrap()
        .remove("delete");
    let package = fixture::generate_with(&fixture::catalog(), &manifest);
    assert!(!package.operations.contains_key("widget.delete"));

    let mut action_without_mode = fixture::manifest();
    action_without_mode["models"]["widget"]
        .as_object_mut()
        .unwrap()
        .remove("delete_mode");
    let error = validate_operation_vocabulary(&parsed(&action_without_mode)).unwrap_err();
    assert_eq!(error.error_type(), GenerateErrorType::InvalidModel);
}

/// EXIT CONDITION for `wamn-c2y5.1`: authored text is optional everywhere, it is
/// carried where the author wrote it, and a misspelled key is refused.
///
/// The refusal matters more than the parse. A label that silently disappears
/// because its key is `labels` would reach an operator as a field path, and
/// nothing would say why.
#[test]
fn authored_text_is_optional_and_its_key_is_closed() {
    let authored = fixture::manifest();
    let declared = parsed(&fixture::manifest());
    let widget = &declared.models["widget"];
    assert_eq!(
        widget.field_text["code"].label.as_deref(),
        authored["models"]["widget"]["field_text"]["code"]["label"].as_str()
    );
    assert!(widget.field_text["code"].description.is_some());
    assert_eq!(
        widget.field_text["note"].label.as_deref(),
        authored["models"]["widget"]["field_text"]["note"]["label"].as_str()
    );
    assert_eq!(
        widget.field_text["note"].description, None,
        "a label alone is a complete declaration"
    );
    assert_eq!(
        widget.operations[&wamn_package::manifest::CrudAction::Query]
            .label
            .as_deref(),
        authored["models"]["widget"]["operations"]["query"]["label"].as_str()
    );
    let batch = &declared.custom_operations["widget.record_batch"];
    assert_eq!(
        batch.label.as_deref(),
        authored["custom_operations"]["widget.record_batch"]["label"].as_str()
    );
    assert!(batch.description.is_some());
    let line = batch
        .input
        .fields
        .iter()
        .find(|field| field.path == "value.line[].amount")
        .expect("the repeated line amount");
    assert_eq!(
        line.label.as_deref(),
        authored["custom_operations"]["widget.record_batch"]["input"]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["path"] == "value.line[].amount")
            .unwrap()["label"]
            .as_str()
    );

    // Every text member removed: the same manifest still parses, and the
    // whole vocabulary reads as absent rather than as empty text.
    let mut silent = fixture::manifest();
    silent["models"]["widget"]
        .as_object_mut()
        .expect("the widget model")
        .remove("field_text");
    silent["models"]["widget"]["operations"]["query"]
        .as_object_mut()
        .expect("the query operation")
        .remove("label");
    for key in ["label", "description"] {
        silent["custom_operations"]["widget.record_batch"]
            .as_object_mut()
            .expect("the batch command")
            .remove(key);
        // The line bound carries the repeated group's own text.
        silent["custom_operations"]["widget.record_batch"]["input"]["line"]
            .as_object_mut()
            .expect("the line bound")
            .remove(key);
        for pointer in [
            "/custom_operations/widget.record_batch/input/fields",
            "/custom_operations/widget.list/result/fields",
        ] {
            for field in silent
                .pointer_mut(pointer)
                .expect("declared fields")
                .as_array_mut()
                .expect("declared fields")
            {
                field.as_object_mut().expect("a field object").remove(key);
            }
        }
    }
    let quiet = parsed(&silent);
    assert!(quiet.models["widget"].field_text.is_empty());
    assert_eq!(
        quiet.custom_operations["widget.record_batch"].label, None,
        "an absent label is absent, never an empty string"
    );

    // A misspelled key is refused by the closed vocabulary, at each carrier.
    let mut model_text = fixture::manifest();
    model_text["models"]["widget"]["field_text"]["code"]["labels"] = json!("Widget code");
    let error =
        PackageManifest::from_slice(&serde_json::to_vec(&model_text).expect("serialize manifest"))
            .expect_err("a misspelled model label key was accepted");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidManifest);

    let mut field_text = fixture::manifest();
    field_text["custom_operations"]["widget.record_batch"]["input"]["fields"][0]["labels"] =
        json!("Request");
    let error =
        PackageManifest::from_slice(&serde_json::to_vec(&field_text).expect("serialize manifest"))
            .expect_err("a misspelled field label key was accepted");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidManifest);

    for path in [
        "/models/widget/operations/query",
        "/custom_operations/widget.record_batch",
    ] {
        let mut spelling = fixture::manifest();
        *spelling.pointer_mut(path).expect("the operation") = {
            let mut operation = spelling.pointer(path).expect("the operation").clone();
            operation
                .as_object_mut()
                .expect("an operation object")
                .insert("labels".to_owned(), json!("Find widgets"));
            operation
        };
        let error = PackageManifest::from_slice(
            &serde_json::to_vec(&spelling).expect("serialize manifest"),
        )
        .expect_err("a misspelled operation label key was accepted");
        assert_eq!(error.error_type(), GenerateErrorType::InvalidManifest);
    }
}

#[test]
fn generated_query_display_fields_require_a_returned_field() {
    for field in ["missing", ""] {
        let mut manifest = fixture::manifest();
        manifest["models"]["widget"]["operations"]["query"]["display_field"] = json!(field);
        let error = fixture::try_generate_with(&fixture::catalog(), &manifest)
            .expect_err("a query label must name a returned field");
        assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
    }
    for action in ["get", "create", "update", "delete"] {
        let mut manifest = fixture::manifest();
        if manifest["models"]["widget"]["operations"]
            .get(action)
            .is_none()
        {
            continue;
        }
        manifest["models"]["widget"]["operations"][action]["display_field"] = json!("code");
        let error = fixture::try_generate_with(&fixture::catalog(), &manifest)
            .expect_err("only a query declares a list label");
        assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
    }
}

#[test]
fn authored_query_display_fields_require_a_declared_result_field() {
    for field in ["missing", ""] {
        let mut manifest = fixture::manifest();
        manifest["custom_operations"]["widget.list"]["lists"]["display_field"] = json!(field);
        let error = fixture::try_generate_with(&fixture::catalog(), &manifest)
            .expect_err("an authored list label must name a returned field");
        assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
    }
    let mut manifest = fixture::manifest();
    manifest["custom_operations"]["widget.list"]["lists"]["display_field"] = json!("note");
    let error = fixture::try_generate_with(&fixture::catalog(), &manifest)
        .expect_err("a model field omitted from the authored result cannot label its rows");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);

    let mut manifest = fixture::manifest();
    manifest["custom_operations"]["widget.archive"]["lists"] =
        json!({"key_field": "id", "display_field": "note"});
    let error = fixture::try_generate_with(&fixture::catalog(), &manifest)
        .expect_err("a command cannot declare a query label");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
}

/// EXIT CONDITION for `wamn-rm14.6`: the envelope bound carries no screen text.
///
/// The line bound owns the repeated group a form renders. The envelope is the
/// submission itself, so text on it would be a member nothing reads, and
/// generation refuses it instead of accepting it.
#[test]
fn screen_text_on_the_envelope_bound_refuses() {
    let mut misplaced = fixture::manifest();
    misplaced["custom_operations"]["widget.record_batch"]["input"]["envelope"]["label"] =
        json!("Batch");
    let error = fixture::try_generate_with(&fixture::catalog(), &misplaced)
        .expect_err("screen text on the envelope bound was accepted");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
}

/// A route member that publish could not serve refuses, and names the member.
#[test]
fn a_route_member_publish_cannot_serve_refuses() {
    for (member, value) in [
        ("auth_modes", json!(["none"])),
        ("auth_modes", json!(["session", "pat"])),
        ("path_prefix", json!("acme")),
        ("path_prefix", json!("/acme/")),
        ("id_prefix", json!("Acme")),
        ("id_prefix", json!("acme-")),
    ] {
        let mut manifest = fixture::manifest();
        manifest["routes"][member] = value.clone();
        let error = fixture::try_generate_with(&fixture::catalog(), &manifest)
            .expect_err("the route member refuses");
        assert_eq!(
            error.error_type(),
            GenerateErrorType::InvalidManifest,
            "{value}"
        );
    }
}

/// A minimum length needs the CHECK that guards it, and generation writes no
/// migration: the refusal names the column and the expression the author
/// writes (wamn-iowb.4).
#[test]
fn a_minimum_length_without_its_check_refuses() {
    let mut manifest = fixture::manifest();
    manifest["models"]["widget"]["min_lengths"] = json!({"code": 1});
    let error = fixture::try_generate_with(&fixture::catalog(), &manifest)
        .expect_err("the fixture table has no CHECK on code");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidModel);

    for (field, minimum) in [("code", 0), ("edit_version", 1)] {
        let mut manifest = fixture::manifest();
        manifest["models"]["widget"]["min_lengths"] = json!({field: minimum});
        let _error = fixture::try_generate_with(&fixture::catalog(), &manifest)
            .expect_err("a minimum length is at least 1 on text");
    }
}

/// The fixture's authored declarations, as the compiler reads them from
/// `wamn.k` before it derives any member.
fn authored() -> Value {
    let root = wamn_fixture_package::package_root();
    let source = crate::build::prepare_source(&root).expect("compile the fixture's wamn.k");
    let evidence: crate::describe_cache::Evidence =
        serde_json::from_slice(&crate::describe_cache::read(&root).unwrap()).unwrap();
    let manifest =
        crate::build::apply_statement_types(source.manifest().clone(), &evidence.statements)
            .unwrap();
    let mut document = serde_json::to_value(manifest).unwrap();
    for operation in document["custom_operations"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        operation.as_object_mut().unwrap().remove("relations");
    }
    document
}

fn derive(document: &Value) -> Result<Value, wamn_package::manifest::ManifestError> {
    let sql = fixture::authored_sql();
    let sources = sql
        .iter()
        .map(|(path, bytes)| AuthoredSql::new(path, bytes))
        .collect::<Vec<_>>();
    let mut manifest = PackageManifest::parse_authored(&serde_json::to_vec(document).unwrap())?;
    derive_model(
        &fixture::catalog(),
        &mut manifest,
        &sources,
        &[parsed(&fixture::manifest())],
    )?;
    Ok(serde_json::to_value(manifest).expect("compiled JSON"))
}

/// The compiler accepts authored declarations and refuses computed members in input.
#[test]
fn the_compiled_manifest_carries_the_relations_the_statements_reach() {
    let mut authored = authored();
    derive(&authored).expect("derive the authored manifest");
    for (member, value) in [("relations", json!([])), ("changes_source", Value::Null)] {
        authored["custom_operations"]["widget.list"][member] = value;
        assert!(derive(&authored).is_err());
        authored["custom_operations"]["widget.list"]
            .as_object_mut()
            .unwrap()
            .remove(member);
    }
    assert!(derive(&fixture::manifest()).is_err());
}

/// A constraint that a command maps to an error belongs to the relation that
/// its SQL reaches and that defines it. One that no reached relation defines
/// refuses.
#[test]
fn a_mapped_constraint_lands_on_the_relation_that_defines_it() {
    let mut manifest = authored();
    let archive = &mut manifest["custom_operations"]["widget.archive"];
    archive["errors"]
        .as_array_mut()
        .expect("errors")
        .push(json!("code_taken"));
    archive["error_details"]["code_taken"] = json!({"required": ["constraint"]});
    archive["constraint_errors"] = json!({"widget_code_key": "code_taken"});
    let compiled = derive(&manifest).expect("derive the manifest");
    {
        let observed =
            &(compiled["custom_operations"]["widget.archive"]["relations"][0]["constraints"]);
        assert_eq!(observed.as_array().expect("array").len(), 1);
        assert_eq!(observed[0], serde_json::json!("widget_code_key"));
    };

    manifest["custom_operations"]["widget.archive"]["constraint_errors"] =
        json!({"widget_maker_id_pkey": "code_taken"});
    let _error = derive(&manifest).expect_err("widget.archive reaches no widget_maker");
}

/// The stamp columns are server-owned from the table, so an authored list
/// that names one refuses.
#[test]
fn a_stated_stamp_column_refuses() {
    let mut authored = authored();
    authored["models"]["widget"]["server_owned_fields"] = json!(["created_at"]);
    let _error = derive(&authored).expect_err("a stamp is not authored");
}

/// A read needs changes to use sync.
#[test]
fn a_sync_screen_requires_changes_on_its_read() {
    let mut manifest = fixture::manifest();
    manifest["custom_operations"]["changes_line.screen"]["sync"] = json!(true);
    parsed(&manifest)
        .validate()
        .expect("a read with changes accepts sync");

    manifest["custom_operations"]["widget.list"]["sync"] = json!(true);
    let error = parsed(&manifest)
        .validate()
        .expect_err("a read without changes refuses sync");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
}

#[test]
fn custom_statement_paths_must_be_unique() {
    let mut document = fixture::manifest();
    let operation = document["custom_operations"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .find(|operation| {
            operation["statements"]
                .as_object()
                .is_some_and(|statements| !statements.is_empty())
        })
        .unwrap();
    let statements = operation["statements"].as_object_mut().unwrap();
    let duplicate = statements.values().next().unwrap().clone();
    statements.insert("duplicate".to_owned(), duplicate);
    assert!(fixture::try_generate_with(&fixture::catalog(), &document).is_err());
}

#[test]
fn internal_relations_are_not_models_and_their_vocabulary_is_closed() {
    let mut overlap = with_internal_relation();
    overlap["internal_relations"][fixture::UNREAD_TABLE]["table"] = json!("widget");
    let bytes = serde_json::to_vec(&overlap).unwrap();
    let error = PackageManifest::from_slice(&bytes)
        .and_then(|manifest| manifest.validate())
        .expect_err("model/internal relation overlap was accepted");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidManifest);

    let mut open = with_internal_relation();
    open["internal_relations"][fixture::UNREAD_TABLE]["cdc"] = json!("ignored");
    assert!(fixture::try_generate_with(&fixture::catalog_with_unread_table(), &open).is_err());
}

#[test]
fn authored_changes_refuse_platform_row_and_parameter_names() {
    use super::authored_changes::prepare_sql;

    let catalog = fixture::catalog();
    let mut manifest = parsed(&fixture::manifest());
    let (name, mut operation) = manifest
        .custom_operations
        .remove_entry("changes_line.screen")
        .unwrap();
    let mut corpus = fixture::authored_sql().into_iter().collect();
    let prepared = prepare_sql(&mut corpus, &catalog, &name, &operation)
        .unwrap()
        .unwrap()
        .sql;
    for statement in prepared.statements.into_values() {
        for (parameters, fields) in [(false, statement.row), (true, statement.parameters)] {
            for field in fields {
                let original = operation.statements.values_mut().next().unwrap();
                let target = if parameters {
                    &mut original.parameters
                } else {
                    &mut original.row
                };
                if target.iter().any(|existing| existing.name == field.name) {
                    continue;
                }
                target.push(field);
                let error = prepare_sql(&mut corpus, &catalog, &name, &operation).unwrap_err();
                assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
                let original = operation.statements.values_mut().next().unwrap();
                if parameters {
                    original.parameters.pop();
                } else {
                    original.row.pop();
                }
            }
        }
    }
}

#[tokio::test]
async fn changes_reads_use_each_model_table_once() -> anyhow::Result<()> {
    use crate::build::{BuildRequest, DescribeMode, generate_prepared, prepare_source};

    let root = wamn_fixture_package::package_root();
    let output = tempfile::tempdir()?;
    let request = BuildRequest::new(&root, output.path(), DescribeMode::Cached);
    let source = prepare_source(&root)?;
    let (mut manifest, _) = generate_prepared(&request, &source, &[], None).await?;
    let generated = &manifest.compiled_operations["widget.query"];
    let authored = &manifest.compiled_operations["changes_line.screen"];
    assert!(generated.input.changes.is_some());
    assert!(authored.input.changes.is_some());
    assert_eq!(
        serde_json::to_value(&generated.operation.read_tables)?,
        json!([{"schema":"inventory","table":"widget"}])
    );
    let expected = &mut manifest
        .custom_operations
        .get_mut("changes_line.screen")
        .unwrap()
        .changes_source
        .as_mut()
        .unwrap()
        .read_set;
    expected.sort_by(|a, b| (&a.schema, &a.table).cmp(&(&b.schema, &b.table)));
    assert_eq!(authored.operation.read_tables.as_ref().unwrap(), expected);
    Ok(())
}
