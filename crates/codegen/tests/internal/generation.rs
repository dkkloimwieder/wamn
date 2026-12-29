use super::AuthoredSql;
use serde_json::{Value, json};
use sqlx::Row as _;
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::ManifestErrorType as GenerateErrorType;
use wamn_package::manifest::{CrudAction, validate_operation_vocabulary};
use wamn_scalar::SqlValueType;
use wamn_schema::ir::{CatalogIr, Column, Constraint, ConstraintType, Table};

use super::generation_fixture::{
    QUERY_SOURCES, catalog, description_json, manifest, parsed_manifest, platform_user_key,
    projection_operation, published_input, rebuilt_table, replacing_table, run, table,
};

async fn query_fixture(pool: &sqlx::PgPool) {
    sqlx::raw_sql("CREATE TABLE gadget (id uuid PRIMARY KEY, part_code text NOT NULL, stock_id uuid NOT NULL, status text NOT NULL, row_version bigint NOT NULL, created_at timestamptz NOT NULL, note text, weight numeric);
        INSERT INTO gadget VALUES
        ('00000000-0000-0000-0000-000000000001','AX-12','00000000-0000-0000-0000-000000000010','open',1,now()-interval '1 day','red',1),
        ('00000000-0000-0000-0000-000000000002','12-BY','00000000-0000-0000-0000-000000000010','open',1,now()-interval '40 days','BLUE',2),
        ('00000000-0000-0000-0000-000000000003','AX-120','00000000-0000-0000-0000-000000000020','open',1,now(),NULL,3)")
        .execute(pool).await.unwrap();
}

#[test]
fn strict_manifest_and_ir_references_fail_loudly() {
    let ir = catalog(false);
    let mut unknown = manifest();
    unknown["future"] = json!(true);
    assert_eq!(
        run(&ir, &unknown, &QUERY_SOURCES).unwrap_err().error_type(),
        GenerateErrorType::InvalidManifest
    );

    let mut mismatch = manifest();
    mismatch["models"]["gadget"]["table"] = json!("missing");
    let error = run(&ir, &mismatch, &QUERY_SOURCES).unwrap_err();
    assert_eq!(error.error_type(), GenerateErrorType::UnknownRelation);
    assert!(error.to_string().contains("inventory.missing"));

    let mut model = manifest();
    model["models"]["gadget"]["operations"]
        .as_object_mut()
        .unwrap()
        .remove("query");
    model["models"]["gadget"]["default_sort"]["field"] = json!("missing");
    let error = run(&ir, &model, &[]).unwrap_err();
    assert_eq!(error.error_type(), GenerateErrorType::UnknownColumn);

    let mut unknown_action = manifest();
    unknown_action["models"]["gadget"]["operations"]["merge"] =
        json!({"permission": "gadget.merge", "result": "one"});
    assert_eq!(
        run(&ir, &unknown_action, &QUERY_SOURCES)
            .unwrap_err()
            .error_type(),
        GenerateErrorType::InvalidManifest
    );
}

#[test]
fn custom_sql_generated_rust_symbols_are_unique_before_emission() {
    let mut row_collision = manifest();
    let mut operation = projection_operation();
    let statement = operation["statements"]["load_gadget_part"].clone();
    operation["statements"] = json!({
        "foo1": statement,
        "foo_1": {
            "path": "query/other_gadget_part.sql",
            "fetch": "optional_one",
            "parameters": [{"name": "id", "type": "uuid", "nullable": false}],
            "row": [{"name": "id", "type": "uuid", "nullable": false}]
        }
    });
    row_collision["custom_operations"]["quality.load_gadget_part"] = operation;
    assert_eq!(
        validate_operation_vocabulary(&parsed_manifest(&row_collision))
            .expect_err("two statements collapsed to one Rust row symbol")
            .error_type(),
        GenerateErrorType::InvalidOperation
    );
}

/// A custom projection or command cannot declare the page result class. No
/// paging contract exists for it, so page belongs to the generated query.
#[test]
fn a_custom_operation_refuses_the_page_result_class() {
    let projection = projection_operation();
    let mut command = projection_operation();
    command["type"] = json!("command");
    command["transaction"] = json!("explicit_per_input");
    command["automatic_retry"] = json!(false);
    command["idempotent_by"] = json!({"state": {"guards": {"gadget": "gadget_id"}}});
    for (type_, mut operation) in [("projection", projection), ("command", command)] {
        let mut admitted = manifest();
        admitted["custom_operations"]["quality.load_gadget_part"] = operation.clone();
        validate_operation_vocabulary(&parsed_manifest(&admitted))
            .unwrap_or_else(|error| panic!("the {type_} fixture is valid with class one: {error}"));

        operation["result"]["class"] = json!("page");
        let mut paged = manifest();
        paged["custom_operations"]["quality.load_gadget_part"] = operation;
        let refusal = run(&catalog(false), &paged, &QUERY_SOURCES)
            .expect_err("a custom operation declaring page generated");
        assert_eq!(
            refusal.error_type(),
            GenerateErrorType::InvalidOperation,
            "{type_}"
        );
    }
}

#[test]
fn a_component_with_no_operation_refuses_over_base_sql() {
    let mut adapter = manifest();
    adapter["models"] = json!({});
    adapter["base_dependencies"] = json!({"integration": {
        "package": "wamn_integration", "version": "0.1.0",
        "digest": (format!("sha256:{}", "a".repeat(64))).parse::<wamn_digest::Digest>().unwrap(),
        "operations": ["setting.read", "setting.write"]
    }});
    assert_eq!(
        validate_operation_vocabulary(&parsed_manifest(&adapter))
            .unwrap_err()
            .error_type(),
        GenerateErrorType::InvalidComponent
    );
    adapter["base_dependencies"] = json!({});
    assert_eq!(
        validate_operation_vocabulary(&parsed_manifest(&adapter))
            .unwrap_err()
            .error_type(),
        GenerateErrorType::InvalidComponent
    );
    adapter["base_dependencies"] = json!({"integration": {
        "package": "wamn_integration", "version": "0.1.0",
        "digest": (format!("sha256:{}", "a".repeat(64))).parse::<wamn_digest::Digest>().unwrap(), "operations": ["setting.read"]
    }});
    adapter["connections"] =
        json!({"reporting": {"interface":"wamn:connection/http@0.1.0", "mode": "read"}});
    adapter["components"]["reporting"] = json!({});
    assert_eq!(
        validate_operation_vocabulary(&parsed_manifest(&adapter))
            .unwrap_err()
            .error_type(),
        GenerateErrorType::InvalidComponent
    );
}

#[test]
fn component_grouping_defaults_one_group_and_refuses_invalid_splits() {
    let single = parsed_manifest(&manifest());
    let expected = single
        .models
        .iter()
        .flat_map(|(model, definition)| {
            definition
                .operations
                .keys()
                .map(move |action| format!("{model}.{}", action.as_str()).parse().unwrap())
        })
        .collect();
    assert_eq!(validate_operation_vocabulary(&single).unwrap(), expected);
    assert!(
        single.models["gadget"].operations[&CrudAction::Get]
            .component
            .is_none()
    );

    let mut empty = manifest();
    empty["models"]["gadget"]["operations"]["get"]["component"] = json!("");
    PackageManifest::from_slice(&serde_json::to_vec(&empty).unwrap())
        .expect_err("an empty component name was accepted");

    let mut unknown = manifest();
    unknown["models"]["gadget"]["operations"]["get"]["component"] = json!("missing");
    let error = validate_operation_vocabulary(&parsed_manifest(&unknown))
        .expect_err("an unknown component was accepted");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidComponent);

    let mut identical = manifest();
    identical["components"]["duplicate"] = json!({});
    for operation in ["get", "query", "update"] {
        identical["models"]["gadget"]["operations"][operation]["component"] =
            json!(if operation == "query" {
                "duplicate"
            } else {
                "inventory"
            });
    }
    validate_operation_vocabulary(&parsed_manifest(&identical)).unwrap();

    let mut distinct = manifest();
    distinct["connections"] =
        json!({"reporting": {"interface":"wamn:connection/http@0.1.0", "mode": "read"}});
    distinct["components"]["reporting"] = json!({});
    distinct["models"]["gadget"]["operations"]["query"]["component"] = json!("reporting");
    let error = validate_operation_vocabulary(&parsed_manifest(&distinct))
        .expect_err("a multi-component manifest omitted explicit operation grouping");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidComponent);

    for operation in ["get", "update"] {
        distinct["models"]["gadget"]["operations"][operation]["component"] = json!("inventory");
    }
    validate_operation_vocabulary(&parsed_manifest(&distinct))
        .expect("distinct requirement groups with explicit operation membership");
}

#[test]
fn shared_operation_vocabulary_refuses_permission_identity_drift() {
    let mut mismatch = manifest();
    mismatch["models"]["gadget"]["operations"]["get"]["permission"] = json!("gadget.query");
    assert_eq!(
        validate_operation_vocabulary(&parsed_manifest(&mismatch))
            .expect_err("permission identity drift was accepted")
            .error_type(),
        GenerateErrorType::InvalidOperation
    );
    assert_eq!(
        run(&catalog(false), &mismatch, &QUERY_SOURCES)
            .expect_err("generation accepted permission identity drift")
            .error_type(),
        GenerateErrorType::InvalidOperation
    );
}

#[test]
fn server_owned_fields_are_not_writable() {
    let ir = catalog(false);
    let mut server_owned = manifest();
    server_owned["models"]["gadget"]["operations"]["update"]["writable_fields"] = json!(["status"]);
    assert_eq!(
        run(&ir, &server_owned, &QUERY_SOURCES)
            .unwrap_err()
            .error_type(),
        GenerateErrorType::InvalidOperation
    );
}

/// An application integer is int32 by default, and int64 is opt-in, so a
/// revision carries the width of its own column. The request member, the JSON
/// typed export and the refusal detail all follow that column.
#[test]
fn a_revision_carries_the_width_its_column_declares() {
    let base = catalog(false);
    let gadget = table(&base, "gadget");
    let columns = gadget
        .columns()
        .iter()
        .map(|column| {
            if column.name() == "row_version" {
                Column::new(
                    "row_version",
                    SqlValueType::Int32,
                    false,
                    Some("1".into()),
                    None,
                )
            } else {
                column.clone()
            }
        })
        .collect::<Vec<_>>();
    let narrow = replacing_table(
        &base,
        rebuilt_table(gadget, columns, gadget.constraints().to_vec()),
    );
    let package = run(&narrow, &manifest(), &QUERY_SOURCES).expect("an int32 revision generates");

    let input = description_json(&package, "gadget.update", "input");
    assert_eq!(input["expected_row_version"]["type"], "int32");

    // A revision of any other type is still refused, and the message names the
    // two widths an application can declare.
    let columns = gadget
        .columns()
        .iter()
        .map(|column| {
            if column.name() == "row_version" {
                Column::new("row_version", SqlValueType::Text, false, None, None)
            } else {
                column.clone()
            }
        })
        .collect::<Vec<_>>();
    let wrong = replacing_table(
        &base,
        rebuilt_table(gadget, columns, gadget.constraints().to_vec()),
    );
    let refusal = run(&wrong, &manifest(), &QUERY_SOURCES).expect_err("a text revision generated");
    assert_eq!(refusal.error_type(), GenerateErrorType::InvalidOperation);
}

/// A filter on a text field can match by contains, and exact stays the
/// default, which the contract leaves unstated (wamn-yxm6). The contract
/// states the mode and the generated SQL matches a part of the column.
#[tokio::test]
#[ignore = "requires: docker"]
async fn a_contains_filter_matches_a_part_of_a_text_field() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    let pool = wamn_postgres::pool(database.as_str(), 4).await.unwrap();
    query_fixture(&pool).await;
    let ir = catalog(false);
    let mut contains = manifest();
    let query = &mut contains["models"]["gadget"]["operations"]["query"];
    query.as_object_mut().unwrap().remove("authored_sql");
    query["filters"] = json!([
        {"field": "stock_id"},
        {"field": "part_code", "match": "contains"}
    ]);
    let package = run(&ir, &contains, &[]).unwrap();
    let input = description_json(&package, "gadget.query", "input");
    {
        let observed = &(input["filters"]);
        assert_eq!(observed.as_array().expect("array").len(), 2);
        assert_eq!(observed[0]["field"], serde_json::json!("stock_id"));
        assert_eq!(observed[0]["binding"], serde_json::json!("json_array"));
        assert_eq!(observed[0]["type"], serde_json::json!("uuid"));
        assert_eq!(observed[1]["field"], serde_json::json!("part_code"));
        assert_eq!(observed[1]["binding"], serde_json::json!("json_array"));
        assert_eq!(observed[1]["type"], serde_json::json!("text"));
        assert_eq!(observed[1]["match"], serde_json::json!("contains"));
    };
    let sql = std::str::from_utf8(
        package
            .files()
            .iter()
            .find(|file| file.path() == "generated/sql/gadget/query_created_at_ascending.sql")
            .unwrap()
            .bytes(),
    )
    .unwrap();
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(json!(["00000000-0000-0000-0000-000000000010"]))
        .bind(json!(["12"]))
        .bind(None::<sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>>)
        .bind(None::<uuid::Uuid>)
        .bind(100_i64)
        .fetch_all(&pool)
        .await
        .unwrap();
    let ids: Vec<uuid::Uuid> = rows.iter().map(|row| row.get("id")).collect();
    assert_eq!(ids, [uuid::Uuid::from_u128(2), uuid::Uuid::from_u128(1)]);

    // A uuid holds no part, and a declared value domain is matched whole.
    for field in ["stock_id", "status"] {
        let mut refused = contains.clone();
        refused["models"]["gadget"]["operations"]["query"]["filters"] =
            json!([{"field": field, "match": "contains"}]);
        let error = run(&ir, &refused, &[]).unwrap_err();
        assert_eq!(
            error.error_type(),
            GenerateErrorType::InvalidOperation,
            "{field}"
        );
    }
}

/// A filter can match by prefix, by a range of two inclusive bounds, or by
/// whether its field is empty (wamn-3nsf.1). The contract states each mode and
/// its binding, the route admits each value's shape, and the generated SQL
/// matches it. Each mode refuses a field that cannot hold it.
#[test]
fn prefix_range_and_is_null_filters_match_their_fields() {
    let ir = catalog_with_columns(&[
        ("note", SqlValueType::Text, true),
        ("weight", SqlValueType::Numeric, false),
        ("metadata", SqlValueType::Json, true),
    ]);
    let mut modes = manifest();
    let query = &mut modes["models"]["gadget"]["operations"]["query"];
    query.as_object_mut().unwrap().remove("authored_sql");
    query["filters"] = json!([
        {"field": "part_code", "match": "prefix"},
        {"field": "created_at", "match": "range"},
        {"field": "weight", "match": "range"},
        {"field": "note", "match": "is_null"}
    ]);
    let package = run(&ir, &modes, &[]).unwrap();
    let input = description_json(&package, "gadget.query", "input");
    {
        let observed = &(input["filters"]);
        assert_eq!(observed.as_array().expect("array").len(), 4);
        assert_eq!(observed[0]["field"], serde_json::json!("part_code"));
        assert_eq!(observed[0]["binding"], serde_json::json!("json_array"));
        assert_eq!(observed[0]["type"], serde_json::json!("text"));
        assert_eq!(observed[0]["match"], serde_json::json!("prefix"));
        assert_eq!(observed[1]["field"], serde_json::json!("created_at"));
        assert_eq!(observed[1]["binding"], serde_json::json!("json_range"));
        assert_eq!(observed[1]["type"], serde_json::json!("timestamptz"));
        assert_eq!(observed[1]["match"], serde_json::json!("range"));
        assert_eq!(observed[2]["field"], serde_json::json!("weight"));
        assert_eq!(observed[2]["binding"], serde_json::json!("json_range"));
        assert_eq!(observed[2]["type"], serde_json::json!("numeric"));
        assert_eq!(observed[2]["match"], serde_json::json!("range"));
        assert_eq!(observed[3]["field"], serde_json::json!("note"));
        assert_eq!(observed[3]["binding"], serde_json::json!("json_boolean"));
        assert_eq!(observed[3]["type"], serde_json::json!("text"));
        assert_eq!(observed[3]["match"], serde_json::json!("is_null"));
    };
    let route = published_input(&package, "gadget.query");
    let filter = &route["items"]["properties"]["filter"]["properties"];
    {
        let observed = &(filter["part_code"]);
        assert_eq!(observed["type"], serde_json::json!("array"));
        assert_eq!(observed["items"]["type"], serde_json::json!("string"));
    };
    {
        let observed = &(filter["created_at"]);
        assert_eq!(observed["type"], serde_json::json!("object"));
        assert_eq!(observed["additionalProperties"], serde_json::json!(false));
        assert_eq!(
            observed["properties"]["min"]["type"],
            serde_json::json!("string")
        );
        assert_eq!(
            observed["properties"]["min"]["format"],
            serde_json::json!("date-time")
        );
        assert_eq!(
            observed["properties"]["max"]["type"],
            serde_json::json!("string")
        );
        assert_eq!(
            observed["properties"]["max"]["format"],
            serde_json::json!("date-time")
        );
    };
    {
        let observed = &(filter["note"]);
        assert_eq!(observed["type"], serde_json::json!("boolean"));
    };
    // A uuid holds no prefix, text has no order a range reads, and a column
    // that is never empty takes no is-null filter.
    for (field, mode) in [
        ("metadata", "exact"),
        ("stock_id", "prefix"),
        ("status", "prefix"),
        ("part_code", "range"),
        ("row_version", "range"),
        ("part_code", "is_null"),
    ] {
        let mut refused = modes.clone();
        refused["models"]["gadget"]["operations"]["query"]["filters"] =
            json!([{"field": field, "match": mode}]);
        let error = run(&ir, &refused, &[]).unwrap_err();
        assert_eq!(
            error.error_type(),
            GenerateErrorType::InvalidOperation,
            "{field}"
        );
    }
}

/// A query can search its declared text fields on the server (wamn-3nsf.2).
/// The search binds after the filters and before the cursor, and it matches
/// a part of any field in any case.
#[tokio::test]
#[ignore = "requires: docker"]
async fn a_query_searches_its_declared_text_fields() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    let pool = wamn_postgres::pool(database.as_str(), 4).await.unwrap();
    query_fixture(&pool).await;
    let ir = catalog_with_columns(&[("note", SqlValueType::Text, true)]);
    let mut search = manifest();
    let query = &mut search["models"]["gadget"]["operations"]["query"];
    query.as_object_mut().unwrap().remove("authored_sql");
    query["filters"] = json!([{"field": "status"}]);
    query["search"] = json!({"fields": ["part_code", "note"]});
    let package = run(&ir, &search, &[]).unwrap();
    let input = description_json(&package, "gadget.query", "input");
    {
        let observed = &(input["search"]);
        assert_eq!(observed["fields"].as_array().expect("array").len(), 2);
        assert_eq!(observed["fields"][0], serde_json::json!("part_code"));
        assert_eq!(observed["fields"][1], serde_json::json!("note"));
        assert_eq!(observed["binding"], serde_json::json!("text"));
    };
    let route = published_input(&package, "gadget.query");
    {
        let observed = &(route["items"]["properties"]["search"]);
        assert_eq!(observed["type"], serde_json::json!("string"));
        assert_eq!(observed["minLength"], serde_json::json!(1));
    };
    let sql = std::str::from_utf8(
        package
            .files()
            .iter()
            .find(|file| file.path() == "generated/sql/gadget/query_created_at_ascending.sql")
            .unwrap()
            .bytes(),
    )
    .unwrap();
    for (search, limit, expected) in [
        ("ReD", 100, vec![uuid::Uuid::from_u128(1)]),
        (
            "ax",
            100,
            vec![uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(3)],
        ),
        ("ax", 1, vec![uuid::Uuid::from_u128(1)]),
    ] {
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(None::<Value>)
            .bind(search)
            .bind(None::<sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>>)
            .bind(None::<uuid::Uuid>)
            .bind(limit)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row.get::<uuid::Uuid, _>("id"))
                .collect::<Vec<_>>(),
            expected
        );
    }
    // A query without a search keeps its contract bytes.
    let plain = run(&ir, &manifest(), &QUERY_SOURCES).unwrap();
    assert!(
        description_json(&plain, "gadget.query", "input")
            .get("search")
            .is_none()
    );

    // A search reads text, names each field once, and names at least one.
    for fields in [json!(["stock_id"]), json!(["note", "note"]), json!([])] {
        let mut refused = search.clone();
        refused["models"]["gadget"]["operations"]["query"]["search"] = json!({"fields": fields});
        let error = run(&ir, &refused, &[]).unwrap_err();
        assert_eq!(
            error.error_type(),
            GenerateErrorType::InvalidOperation,
            "{fields}"
        );
    }
    // Only a query takes a search.
    let mut get = search.clone();
    get["models"]["gadget"]["operations"]["get"]["search"] = json!({"fields": ["part_code"]});
    assert_eq!(
        run(&ir, &get, &[]).unwrap_err().error_type(),
        GenerateErrorType::InvalidOperation
    );
}

/// A range on a time field can be a required band with a default
/// (wamn-3nsf.3). A read without the band reads the default one, as of the
/// statement. A read that sends the band states its minimum, and a band with
/// no default is always sent.
#[tokio::test]
#[ignore = "requires: docker"]
async fn a_required_band_reads_its_default_and_states_its_minimum() {
    let server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = server.create_database("tests").await.unwrap();
    let pool = wamn_postgres::pool(database.as_str(), 4).await.unwrap();
    query_fixture(&pool).await;
    let ir = catalog(false);
    let mut band = manifest();
    let query = &mut band["models"]["gadget"]["operations"]["query"];
    query.as_object_mut().unwrap().remove("authored_sql");
    query["filters"] = json!([{
        "field": "created_at",
        "match": "range",
        "required": true,
        "default": {"last_days": 30}
    }]);
    let package = run(&ir, &band, &[]).unwrap();
    let input = description_json(&package, "gadget.query", "input");
    {
        let observed = &(input["filters"]);
        assert_eq!(observed.as_array().expect("array").len(), 1);
        assert_eq!(observed[0]["field"], serde_json::json!("created_at"));
        assert_eq!(observed[0]["binding"], serde_json::json!("json_range"));
        assert_eq!(observed[0]["type"], serde_json::json!("timestamptz"));
        assert_eq!(observed[0]["match"], serde_json::json!("range"));
        assert_eq!(observed[0]["required"], serde_json::json!(true));
        assert_eq!(observed[0]["default"]["last_days"], serde_json::json!(30));
    };
    let route = published_input(&package, "gadget.query");
    let item = &route["items"];
    {
        let observed = &(item["properties"]["filter"]["properties"]["created_at"]["required"]);
        assert_eq!(observed.as_array().expect("array").len(), 1);
        assert_eq!(observed[0], serde_json::json!("min"));
    };
    assert!(
        item.get("required").is_none(),
        "a band with a default is not sent: {item}"
    );
    let sql = std::str::from_utf8(
        package
            .files()
            .iter()
            .find(|file| file.path() == "generated/sql/gadget/query_created_at_ascending.sql")
            .unwrap()
            .bytes(),
    )
    .unwrap();
    for (range, expected) in [
        (
            None,
            vec![uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(3)],
        ),
        (
            Some(json!({"min":"1970-01-01T00:00:00Z"})),
            vec![
                uuid::Uuid::from_u128(2),
                uuid::Uuid::from_u128(1),
                uuid::Uuid::from_u128(3),
            ],
        ),
        (Some(json!({"min":"2999-01-01T00:00:00Z"})), vec![]),
    ] {
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(range)
            .bind(None::<sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>>)
            .bind(None::<uuid::Uuid>)
            .bind(100_i64)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row.get::<uuid::Uuid, _>("id"))
                .collect::<Vec<_>>(),
            expected
        );
    }

    // A band with no default is always sent.
    let mut always = band.clone();
    always["models"]["gadget"]["operations"]["query"]["filters"][0]
        .as_object_mut()
        .unwrap()
        .remove("default");
    let package = run(&ir, &always, &[]).unwrap();
    let route = published_input(&package, "gadget.query");
    {
        let observed = &(route["items"]["required"]);
        assert_eq!(observed.as_array().expect("array").len(), 1);
        assert_eq!(observed[0], serde_json::json!("filter"));
    };
    {
        let observed = &(route["items"]["properties"]["filter"]["required"]);
        assert_eq!(observed.as_array().expect("array").len(), 1);
        assert_eq!(observed[0], serde_json::json!("created_at"));
    };

    // Only a required range over time is a band, and only a band has a
    // default of at least one day.
    for filter in [
        json!({"field": "part_code", "required": true}),
        json!({"field": "created_at", "required": true}),
        json!({"field": "created_at", "match": "range", "default": {"last_days": 30}}),
        json!({"field": "created_at", "match": "range", "required": true, "default": {"last_days": 0}}),
    ] {
        let mut refused = band.clone();
        refused["models"]["gadget"]["operations"]["query"]["filters"] = json!([filter]);
        let error = run(&ir, &refused, &[]).unwrap_err();
        assert_eq!(
            error.error_type(),
            GenerateErrorType::InvalidOperation,
            "{filter}"
        );
    }
}

#[test]
fn authored_model_query_records_control_relations_in_a_sort_variant() {
    let mut sources = QUERY_SOURCES;
    sources[0] = AuthoredSql::new(
        sources[0].path(),
        b"SELECT $3, $4, $5 FROM gadget
          WHERE ($1::jsonb IS NULL OR stock_id::text IN (SELECT jsonb_array_elements_text($1::jsonb)))
            AND ($2::jsonb IS NULL OR status IN (SELECT jsonb_array_elements_text($2::jsonb)))
            AND EXISTS (SELECT 1 FROM wamn_entity)",
    );
    let package = run(&catalog(false), &manifest(), &sources).unwrap();
    let relations = &package.operations["gadget.query"].operation.relations;
    assert!(
        relations
            .iter()
            .any(|relation| relation.table.as_str() == "wamn_entity")
    );
}

#[test]
fn duplicate_filters_and_schema_qualified_authored_sql_refuse() {
    let ir = catalog(false);
    let mut duplicate = manifest();
    duplicate["models"]["gadget"]["operations"]["query"]["filters"] = json!([
        {"field": "status"},
        {"field": "status"}
    ]);
    assert_eq!(
        run(&ir, &duplicate, &QUERY_SOURCES)
            .unwrap_err()
            .error_type(),
        GenerateErrorType::InvalidOperation
    );

    let qualified = QUERY_SOURCES.map(|source| {
        if source.path() == "query/open_gadget.sql" {
            AuthoredSql::new(source.path(), b"SELECT * FROM inventory.gadget;\n")
        } else {
            source
        }
    });
    let error = run(&ir, &manifest(), &qualified).unwrap_err();
    assert_eq!(error.error_type(), GenerateErrorType::SchemaQualifiedSql);
    assert!(error.to_string().contains("query/open_gadget.sql"));

    let quoted = QUERY_SOURCES.map(|source| {
        if source.path() == "query/open_gadget.sql" {
            AuthoredSql::new(source.path(), b"SELECT * FROM \"inventory\".\"gadget\";\n")
        } else {
            source
        }
    });
    assert_eq!(
        run(&ir, &manifest(), &quoted).unwrap_err().error_type(),
        GenerateErrorType::SchemaQualifiedSql
    );

    let inert = QUERY_SOURCES.map(|source| {
        if source.path() == "query/open_gadget.sql" {
            AuthoredSql::new(
                source.path(),
                b"-- inventory.gadget\nSELECT 'inventory.gadget', $$\"inventory\".\"gadget\"$$, $3, $4, $5\nWHERE ($1::jsonb IS NULL OR stock_id::text IN (SELECT jsonb_array_elements_text($1::jsonb)))\n    AND ($2::jsonb IS NULL OR status IN (SELECT jsonb_array_elements_text($2::jsonb)))\n/* inventory.gadget */;\n",
            )
        } else {
            source
        }
    });
    run(&ir, &manifest(), &inert).unwrap();
}

/// An authored query implements the match mode that each filter declares
/// (wamn-efxf). The refusal names the file and the line of the predicate.
#[test]
fn authored_query_sql_that_does_not_implement_a_filter_mode_refuses() {
    let ir = catalog(false);
    let mut contains = manifest();
    contains["models"]["gadget"]["operations"]["query"]["filters"][1] =
        json!({"field": "part_code", "match": "contains"});
    let error = run(&ir, &contains, &QUERY_SOURCES).unwrap_err();
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
    assert!(
        error
            .to_string()
            .contains("query/open_gadget_by_part_code_ascending.sql")
    );

    let substring = QUERY_SOURCES.map(|source| {
        AuthoredSql::new(
            source.path(),
            b"SELECT $3, $4, $5\nWHERE ($1::jsonb IS NULL OR stock_id::text IN (SELECT jsonb_array_elements_text($1::jsonb)))\n    AND ($2::jsonb IS NULL OR EXISTS (\n        SELECT 1 FROM jsonb_array_elements_text($2::jsonb) AS filter(value)\n        WHERE strpos(part_code, filter.value) > 0\n    ));\n",
        )
    });
    run(&ir, &contains, &substring).unwrap();
    let _error = run(&ir, &manifest(), &substring).unwrap_err();

    let unread = QUERY_SOURCES.map(|source| {
        AuthoredSql::new(source.path(), b"SELECT $1, $3, $4, $5 WHERE $2 IS NULL;\n")
    });
    assert_eq!(
        run(&ir, &manifest(), &unread).unwrap_err().error_type(),
        GenerateErrorType::InvalidOperation
    );
}

// ---------------------------------------------------------------------------
// Generated create: the write log
// (docs/architecture/data-access.md#the-write-log).
//
// A create claims its key in `platform.write_log`, inserts its row and
// stores its result in one transaction that its typed export holds. The binding
// supplies the id, and `RETURNING` hands the row back.
// ---------------------------------------------------------------------------

fn create_manifest() -> Value {
    let mut manifest = manifest();
    manifest["models"]["gadget"]["operations"]["create"] = json!({
        "permission": "gadget.create",
        "writable_fields": ["stock_id"],
        "result": "one"
    });
    manifest
}

#[test]
fn id_is_client_owned_and_never_a_writable_field() {
    let mut declared = create_manifest();
    declared["models"]["gadget"]["server_owned_fields"] = json!(["id"]);
    let error = run(&catalog(false), &declared, &QUERY_SOURCES).unwrap_err();
    assert_eq!(error.error_type(), GenerateErrorType::InvalidModel);
    let mut declared = create_manifest();
    declared["models"]["gadget"]["fields"] = json!({"id": {"role": "actor"}});
    let _error = run(&catalog(false), &declared, &QUERY_SOURCES).unwrap_err();
    for action in ["create", "update"] {
        let mut declared = create_manifest();
        declared["models"]["gadget"]["operations"][action]["writable_fields"] = json!(["id"]);
        let error = run(&catalog(false), &declared, &QUERY_SOURCES).unwrap_err();
        assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
    }
}

/// A second model covers every create field presence state. Its revision field is `sequence_number`.
fn second_model_fixture() -> (CatalogIr, Value) {
    let model = Table::new(
        "inventory",
        "inventory_item",
        vec![
            Column::new(
                "id",
                SqlValueType::Uuid,
                false,
                Some("uuidv7()".into()),
                None,
            ),
            Column::new("sku", SqlValueType::Text, false, None, None),
            Column::new("note", SqlValueType::Text, true, None, None),
            Column::new(
                "priority",
                SqlValueType::Int64,
                false,
                Some("0".into()),
                None,
            ),
            Column::new(
                "sequence_number",
                SqlValueType::Int64,
                false,
                Some("1".into()),
                None,
            ),
            Column::new(
                "created_at",
                SqlValueType::Timestamptz,
                false,
                Some("CURRENT_TIMESTAMP".into()),
                None,
            ),
        ],
        vec![Constraint::primary_key("inventory_item_id_pkey", ["id"]).unwrap()],
        Vec::new(),
    );
    let manifest = json!({
        "package": {"id": "wamn_inventory", "version": "1.0.0"},
        "models": {
            "inventory_item": {
                "schema": "inventory",
                "table": "inventory_item",
                "owner": "wamn_inventory",
                "default_sort": {"field": "created_at", "direction": "ascending"},
                "server_owned_fields": ["sequence_number"],
                "audit_log": {"columns": ["created_at"], "retention": "none"},
                "delete_mode": "hard",
                "operations": {
                    "create": {
                        "permission": "inventory_item.create",
                        "writable_fields": ["sku", "note", "priority"],
                        "result": "one"
                    },
                    "update": {
                        "permission": "inventory_item.update",
                        "writable_fields": ["priority"],
                        "revision_field": "sequence_number",
                        "result": "one"
                    },
                    "delete": {
                        "permission": "inventory_item.delete",
                        "revision_field": "sequence_number",
                        "result": "one"
                    }
                }
            }
        },
        "connections": {},
        "components": {"inventory": {}}
    });
    (CatalogIr::new(vec![model]), manifest)
}

#[test]
fn typed_crud_contracts_follow_a_second_model_declaration() {
    let (catalog, manifest) = second_model_fixture();
    run(&catalog, &manifest, &[]).expect("the UUID CRUD fixture generates");
    for ty in [SqlValueType::Int32, SqlValueType::Int64] {
        let model = table(&catalog, "inventory_item");
        let columns = model
            .columns()
            .iter()
            .map(|column| {
                if column.name() == "id" {
                    Column::new(
                        "id",
                        ty,
                        false,
                        None,
                        Some(wamn_schema::ir::ColumnGeneration::Identity {
                            mode: wamn_schema::ir::IdentityMode::Always,
                        }),
                    )
                } else {
                    column.clone()
                }
            })
            .collect();
        let catalog = replacing_table(
            &catalog,
            rebuilt_table(model, columns, model.constraints().to_vec()),
        );
        run(&catalog, &manifest, &[]).expect("the integer CRUD fixture generates");
    }
}

/// Validation refuses the `claim` object of a create:
/// `idempotent_by: claim` is the whole declaration.
#[test]
fn a_create_that_declares_a_claim_refuses() {
    run(&catalog(false), &create_manifest(), &QUERY_SOURCES)
        .expect("a create without one generates");
    let mut manifest = create_manifest();
    manifest["models"]["gadget"]["operations"]["create"]["claim"] =
        json!({"table": "gadget_command", "identities": {"id": "gadget_id"}});
    let refusal =
        run(&catalog(false), &manifest, &QUERY_SOURCES).expect_err("a claim object refuses");
    assert_eq!(refusal.error_type(), GenerateErrorType::InvalidManifest);
}

// ---------------------------------------------------------------------------
// Record history, level 1: the audit_log declaration (spec section 2, test 6).
// ---------------------------------------------------------------------------

/// The support catalog, with each named column added to `gadget`.
fn catalog_with_columns(columns: &[(&str, SqlValueType, bool)]) -> CatalogIr {
    catalog_with_columns_and_keys(columns, &[])
}

fn catalog_with_columns_and_keys(
    columns: &[(&str, SqlValueType, bool)],
    keys: &[&str],
) -> CatalogIr {
    let base = catalog(false);
    let gadget = table(&base, "gadget");
    let stamped = rebuilt_table(
        gadget,
        gadget
            .columns()
            .iter()
            .cloned()
            .chain(
                columns
                    .iter()
                    .map(|(name, ty, nullable)| Column::new(*name, *ty, *nullable, None, None)),
            )
            .collect(),
        gadget
            .constraints()
            .iter()
            .cloned()
            .chain(keys.iter().map(|field| platform_user_key("gadget", field)))
            .collect(),
    );
    replacing_table(&base, stamped)
}

fn all_stamps_catalog() -> CatalogIr {
    catalog_with_columns_and_keys(&AUDIT_ACTOR_COLUMNS, &["created_by", "updated_by"])
}

const AUDIT_ACTOR_COLUMNS: [(&str, SqlValueType, bool); 3] = [
    ("created_by", SqlValueType::Uuid, false),
    ("updated_at", SqlValueType::Timestamptz, false),
    ("updated_by", SqlValueType::Uuid, false),
];

fn with_audit_log(columns: &Value, retention: &str) -> Value {
    let mut manifest = manifest();
    let model = &mut manifest["models"]["gadget"];
    model["audit_log"] = json!({"columns": columns, "retention": retention});
    if retention != "none" {
        // Keep the authored list SQL when these tests enable history.
        model["operations"]["query"]["changes"] = json!(false);
    }
    manifest
}

fn all_stamps_manifest() -> Value {
    with_audit_log(
        &json!(["created_at", "created_by", "updated_at", "updated_by"]),
        "none",
    )
}

/// A package that overlays the `platform_gadget` purchase order.
fn overlay_manifest() -> Value {
    let mut manifest = manifest();
    manifest["package"]["id"] = json!("acme_inventory");
    manifest["base_dependencies"] = json!({"base_inventory": {
        "package": "platform_gadget",
        "version": "1.0.0",
        "digest": (format!("sha256:{}", "a".repeat(64))).parse::<wamn_digest::Digest>().unwrap(),
        "operations": ["gadget.get"]
    }});
    manifest["models"]["gadget"]
        .as_object_mut()
        .unwrap()
        .remove("audit_log");
    manifest
}

#[test]
fn an_overlay_with_only_a_handler_without_sql_generates() {
    let mut overlay = overlay_manifest();
    overlay["models"] = json!({});
    overlay["custom_operations"] = json!({"gadget.observe": {
        "type": "event_handler", "transaction": "explicit_per_input", "visibility": "private", "input": {"fields": []},
        "role": "admin", "topics": ["platform_gadget.wamn.cdc.gadget.update"]
    }});
    let schemas = crate::materialize::app_schemas(&parsed_manifest(&overlay)).unwrap();
    assert!(schemas.is_empty());
    let package = run(&CatalogIr::new(Vec::new()), &overlay, &[]).unwrap();
    assert!(package.operations.contains_key("gadget.observe"));
}

#[test]
fn outside_calls_generate_without_transactions_alongside_a_pinned_sql_read() {
    let mut overlay = overlay_manifest();
    overlay["custom_operations"] = json!({
        "gadget.notify": {
            "type": "command", "visibility": "private", "idempotent_by": "claim",
            "input": {"fields": [{"path": "idempotency_key", "type": "text", "nullable": false}],
                "raw_body_maximum": 1024, "envelope": {"minimum": 1, "maximum": 10}},
            "result": {"class": "one", "fields": [{"path":"id","type":"uuid","nullable":false}]},
            "errors": ["invalid_input", "idempotency_conflict", "retry", "timeout", "internal_error"]
        },
        "gadget.observe": {
            "type": "event_handler", "visibility": "private", "input": {"fields": []},
            "role": "admin", "topics": ["platform_gadget.wamn.cdc.gadget.update"]
        }
    });
    // The compiled platform_gadget base supplies the generated gadget.get SQL read.
    let package = run(&catalog(false), &overlay, &QUERY_SOURCES).unwrap();
    for name in overlay["custom_operations"].as_object().unwrap().keys() {
        assert!(package.operations.contains_key(name.as_str()));
    }
}

/// One declared delete, in the shape the closed error-detail set requires.
///
/// The fixture relation carries no inbound foreign key, so no constraint code
/// belongs in the set.
fn delete_operation() -> Value {
    json!({
        "permission": "gadget.delete",

        "revision_field": "row_version",
        "result": "one"
    })
}

fn deleting_manifest(mode: &str) -> Value {
    let mut manifest = manifest();
    manifest["models"]["gadget"]["delete_mode"] = json!(mode);
    manifest["models"]["gadget"]["operations"]["delete"] = delete_operation();
    manifest
}

fn tombstone_catalog() -> CatalogIr {
    catalog_with_columns_and_keys(&TOMBSTONE_COLUMNS, &["deleted_by"])
}

const TOMBSTONE_COLUMNS: [(&str, SqlValueType, bool); 2] = [
    ("deleted_at", SqlValueType::Timestamptz, true),
    ("deleted_by", SqlValueType::Uuid, true),
];

#[test]
fn a_tombstone_requires_its_principal_key() {
    let refusal = run(
        &catalog_with_columns(&TOMBSTONE_COLUMNS),
        &deleting_manifest("tombstone"),
        &QUERY_SOURCES,
    )
    .unwrap_err();
    assert_eq!(refusal.error_type(), GenerateErrorType::InvalidModel);
    assert!(refusal.to_string().contains("inventory.gadget.deleted_by"));
}

#[test]
fn generated_errors_exclude_only_stamp_principal_keys() {
    let columns = [AUDIT_ACTOR_COLUMNS.as_slice(), TOMBSTONE_COLUMNS.as_slice()].concat();
    let catalog = catalog_with_columns_and_keys(
        &columns,
        &["created_by", "updated_by", "deleted_by", "stock_id"],
    );
    let stock_key = table(&catalog, "gadget")
        .constraints()
        .iter()
        .find(|constraint| {
            matches!(constraint.constraint_type(), ConstraintType::ForeignKey { columns, .. }
                if columns.iter().any(|column| column.column() == "stock_id"))
        })
        .unwrap();
    let mut manifest = deleting_manifest("tombstone");
    let model = &mut manifest["models"]["gadget"];
    model["audit_log"]["columns"] = json!(ALL_STAMP_COLUMNS);
    model["operations"]["create"] = json!({
        "permission": "gadget.create",
        "writable_fields": ["stock_id"],
        "result": "one"
    });
    let package = run(&catalog, &manifest, &QUERY_SOURCES).unwrap();
    for operation in ["gadget.create", "gadget.update", "gadget.delete"] {
        let foreign_keys = package.operations[operation]
            .errors
            .cases
            .iter()
            .filter(|case| case.literal == "foreign_key_violation")
            .map(|case| case.constraint.as_deref().unwrap())
            .collect::<Vec<_>>();
        if operation == "gadget.delete" {
            assert!(foreign_keys.is_empty(), "{operation}: {foreign_keys:?}");
        } else {
            assert_eq!(foreign_keys, [stock_key.name()], "{operation}");
        }
    }
}

#[test]
fn authored_deletes_do_not_depend_on_the_generated_delete_mode() {
    let authored = AuthoredSql::new(
        "query/quality_gadget_part.sql",
        b"WITH removed AS (DELETE FROM gadget WHERE id = $1 AND row_version = $2 RETURNING id) SELECT removed.id FROM removed;",
    );
    let mut operation = projection_operation();
    operation["type"] = json!("command");
    operation["transaction"] = json!("explicit_per_input");
    operation["automatic_retry"] = json!(false);
    operation["idempotent_by"] = json!({"state": {"guards": {"gadget": "expected_row_version"}}});
    let revision = json!({"path": "expected_row_version", "type": "int64", "nullable": false});
    operation["input"]["fields"]
        .as_array_mut()
        .unwrap()
        .push(revision);
    operation["statements"]["load_gadget_part"]["parameters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "expected_row_version", "type": "int64", "nullable": false}));
    let mut sources = QUERY_SOURCES.to_vec();
    sources.push(authored);

    let generate = |manifest: &Value, catalog: &CatalogIr, operation: &Value| {
        let mut with_operation = manifest.clone();
        with_operation["custom_operations"]["quality.load_gadget_part"] = operation.clone();
        run(catalog, &with_operation, &sources)
    };
    generate(&deleting_manifest("hard"), &catalog(false), &operation)
        .expect("an authored hard delete generates with its declared access");

    generate(
        &deleting_manifest("tombstone"),
        &tombstone_catalog(),
        &operation,
    )
    .unwrap();
    generate(&manifest(), &catalog(false), &operation).unwrap();
    generate(
        &deleting_manifest("hard"),
        &catalog(false),
        &projection_operation(),
    )
    .unwrap();

    // A delete with no column reads still declares relation access.
    let mut delete_only = deleting_manifest("hard");
    delete_only["custom_operations"]["quality.load_gadget_part"] = operation;
    sources.pop();
    sources.push(AuthoredSql::new(
        "query/quality_gadget_part.sql",
        b"WITH removed AS (DELETE FROM gadget) SELECT $1::uuid AS id WHERE $2::int8 IS NOT NULL;",
    ));
    run(&catalog(false), &delete_only, &sources).expect("delete alone is nonempty relation access");
}

#[test]
fn a_delete_mode_travels_with_its_owner_and_its_marker_columns() {
    let mut overlay = overlay_manifest();
    overlay["models"]["gadget"]["delete_mode"] = json!("tombstone");
    assert_eq!(
        validate_operation_vocabulary(&parsed_manifest(&overlay))
            .expect_err("an overlay that declares a delete_mode")
            .error_type(),
        GenerateErrorType::InvalidModel,
    );

    for (marker, ty, nullable) in TOMBSTONE_COLUMNS {
        let keys = [marker];
        let keys = if ty == SqlValueType::Uuid {
            &keys[..]
        } else {
            &[]
        };
        assert_eq!(
            run(
                &catalog_with_columns_and_keys(&[(marker, ty, nullable)], keys),
                &manifest(),
                &QUERY_SOURCES,
            )
            .expect_err(marker)
            .error_type(),
            GenerateErrorType::InvalidModel,
            "{marker}"
        );
    }
}

/// A catalog-free defect refuses in the shared vocabulary as well as in generation.
#[test]
fn audit_log_shape_refuses_without_a_catalog() {
    let mut missing = manifest();
    missing["models"]["gadget"]
        .as_object_mut()
        .unwrap()
        .remove("audit_log");
    let mut on_overlay = overlay_manifest();
    on_overlay["models"]["gadget"]["audit_log"] = json!({"columns": [], "retention": "none"});
    let cases = [
        ("a relation-owning model without the key", missing),
        ("an overlay model with the key", on_overlay),
        (
            "a repeated name",
            with_audit_log(
                &json!([
                    "created_at",
                    "created_at",
                    "created_by",
                    "updated_at",
                    "updated_by"
                ]),
                "none",
            ),
        ),
        (
            "created_by without created_at",
            with_audit_log(&json!(["created_by", "updated_at", "updated_by"]), "none"),
        ),
        (
            "updated_by without updated_at",
            with_audit_log(&json!(["created_at", "created_by", "updated_by"]), "none"),
        ),
    ];
    for (label, manifest) in cases {
        assert_eq!(
            validate_operation_vocabulary(&parsed_manifest(&manifest))
                .expect_err(label)
                .error_type(),
            GenerateErrorType::InvalidModel,
            "{label}"
        );
        assert_eq!(
            run(&all_stamps_catalog(), &manifest, &QUERY_SOURCES)
                .expect_err(label)
                .error_type(),
            GenerateErrorType::InvalidModel,
            "{label}"
        );
    }

    let outside = with_audit_log(&json!(["created_at", "deleted_at"]), "none");
    assert_eq!(
        run(&all_stamps_catalog(), &outside, &QUERY_SOURCES)
            .expect_err("a name outside the four refuses")
            .error_type(),
        GenerateErrorType::InvalidManifest
    );
}

/// A catalog defect names the column that the trigger cannot stamp.
#[test]
fn audit_log_columns_refuse_against_the_catalog() {
    let timestamps_only = with_audit_log(&json!(["created_at", "updated_at"]), "none");
    let mut overlay_added = overlay_manifest();
    overlay_added["models"]["gadget"]["field_owners"] = json!({"updated_by": "acme_inventory"});
    let cases = [
        (
            "an absent selected column",
            catalog(false),
            timestamps_only.clone(),
            "updated_at",
        ),
        (
            "a wrongly typed time",
            catalog_with_columns(&[("updated_at", SqlValueType::Text, false)]),
            timestamps_only.clone(),
            "updated_at",
        ),
        (
            "a wrongly typed actor",
            catalog_with_columns(&[("created_by", SqlValueType::Text, false)]),
            with_audit_log(&json!(["created_at", "created_by"]), "none"),
            "created_by",
        ),
        (
            "a selected created_by with no principal key",
            catalog_with_columns_and_keys(&AUDIT_ACTOR_COLUMNS, &["updated_by"]),
            all_stamps_manifest(),
            "created_by",
        ),
        (
            "a selected updated_by with no principal key",
            catalog_with_columns_and_keys(&AUDIT_ACTOR_COLUMNS, &["created_by"]),
            all_stamps_manifest(),
            "updated_by",
        ),
        (
            "a nullable selected column",
            catalog_with_columns(&[("updated_at", SqlValueType::Timestamptz, true)]),
            timestamps_only.clone(),
            "updated_at",
        ),
        (
            "an unselected reserved-name column",
            all_stamps_catalog(),
            timestamps_only,
            "created_by",
        ),
        (
            "an off declaration over a reserved-name column",
            catalog(false),
            with_audit_log(&json!([]), "none"),
            "created_at",
        ),
        (
            "an overlay-added reserved-name column",
            catalog_with_columns_and_keys(
                &[("updated_by", SqlValueType::Uuid, false)],
                &["updated_by"],
            ),
            overlay_added,
            "updated_by",
        ),
    ];
    for (label, catalog, manifest, column) in cases {
        validate_operation_vocabulary(&parsed_manifest(&manifest))
            .unwrap_or_else(|error| panic!("{label} is a catalog defect: {error:?}"));
        let refusal = run(&catalog, &manifest, &QUERY_SOURCES).expect_err(label);
        assert_eq!(
            refusal.error_type(),
            GenerateErrorType::InvalidModel,
            "{label}"
        );
        let object = format!("inventory.gadget.{column}");
        assert!(refusal.to_string().contains(&object), "{label}");
    }

    let mut writable = all_stamps_manifest();
    writable["models"]["gadget"]["operations"]["update"]["writable_fields"] =
        json!(["stock_id", "updated_by"]);
    assert_eq!(
        run(&all_stamps_catalog(), &writable, &QUERY_SOURCES)
            .expect_err("a selected column declared writable refuses")
            .error_type(),
        GenerateErrorType::InvalidOperation
    );
}

// ---------------------------------------------------------------------------
// Record history, level 2: retention, history tables, and the log trigger.
// ---------------------------------------------------------------------------

const ALL_STAMP_COLUMNS: [&str; 4] = ["created_at", "created_by", "updated_at", "updated_by"];

/// Spec test 12: a retention is none, unlimited, or whole days, with or without stamp columns.
#[test]
fn audit_log_retention_is_none_unlimited_or_whole_days() {
    for retention in ["none", "unlimited", "P1D", "P30D", "P365D"] {
        for columns in [json!([]), json!(ALL_STAMP_COLUMNS)] {
            validate_operation_vocabulary(&parsed_manifest(&with_audit_log(&columns, retention)))
                .unwrap_or_else(|error| panic!("{retention} with {columns} refused: {error:?}"));
        }
        run(
            &all_stamps_catalog(),
            &with_audit_log(&json!(ALL_STAMP_COLUMNS), retention),
            &QUERY_SOURCES,
        )
        .unwrap_or_else(|error| panic!("{retention} did not generate: {error:?}"));
    }
    for retention in [
        "",
        "forever",
        "P0D",
        "P01D",
        "P-1D",
        "P+1D",
        "P1.5D",
        "P1W",
        "P1M",
        "P1Y",
        "PT24H",
        "P1DT1H",
        "p30d",
        "UNLIMITED",
    ] {
        let manifest = with_audit_log(&json!(ALL_STAMP_COLUMNS), retention);
        assert_eq!(
            validate_operation_vocabulary(&parsed_manifest(&manifest))
                .expect_err(retention)
                .error_type(),
            GenerateErrorType::InvalidModel,
            "{retention}"
        );
        assert_eq!(
            run(&all_stamps_catalog(), &manifest, &QUERY_SOURCES)
                .expect_err(retention)
                .error_type(),
            GenerateErrorType::InvalidModel,
            "{retention}"
        );
    }
}

/// A custom operation reads the declared history table.
#[test]
fn a_custom_operation_reads_a_history_table() {
    let mut manifest = with_audit_log(&json!(ALL_STAMP_COLUMNS), "unlimited");
    let mut operation = projection_operation();
    operation["statements"]["load_gadget_part"]["row"] =
        json!([{"name": "changed_by", "type": "uuid", "nullable": false}]);
    operation["result"]["fields"] =
        json!([{"path": "changed_by", "type": "uuid", "nullable": false}]);
    manifest["custom_operations"]["quality.load_gadget_part"] = operation;
    let mut sources = QUERY_SOURCES.to_vec();
    sources.push(AuthoredSql::new(
        "query/quality_gadget_part.sql",
        b"SELECT changed_by FROM gadget_history WHERE row_key = $1::text;\n",
    ));

    run(&all_stamps_catalog(), &manifest, &sources)
        .expect("a declared read of a history table generates");
    let unlogged = with_audit_log(&json!(ALL_STAMP_COLUMNS), "none");
    let mut reads_unlogged = unlogged;
    reads_unlogged["custom_operations"] = manifest["custom_operations"].clone();
    assert_eq!(
        run(&all_stamps_catalog(), &reads_unlogged, &sources)
            .expect_err("a relation that keeps no log has no history table to read")
            .error_type(),
        GenerateErrorType::UnknownRelation
    );
}

/// Spec test 17: generation refuses an authored history name and an overlong relation.
#[test]
fn history_names_are_reserved_and_fit_in_a_postgres_name() {
    let mut model_table = all_stamps_manifest();
    model_table["models"]["gadget"]["table"] = json!("gadget_history");
    let mut internal_table = manifest();
    internal_table["internal_relations"] =
        json!({"command": {"schema": "inventory", "table": "command_history", "cdc": "excluded"}});
    let mut internal_id = manifest();
    internal_id["internal_relations"] =
        json!({"command_history": {"schema": "inventory", "table": "command", "cdc": "excluded"}});
    let mut cases = vec![
        (
            "a model table",
            model_table,
            GenerateErrorType::InvalidManifest,
            "inventory.gadget_history",
        ),
        (
            "an internal relation table",
            internal_table,
            GenerateErrorType::InvalidManifest,
            "inventory.command_history",
        ),
        (
            "an internal relation id",
            internal_id,
            GenerateErrorType::InvalidManifest,
            "inventory.command",
        ),
    ];
    let long_relation = "r".repeat(32);
    let mut overlong = with_audit_log(&json!([]), "P30D");
    overlong["models"]["gadget"]["table"] = json!(long_relation);
    let long_object = format!("inventory.{long_relation}");
    cases.push((
        "a logged relation of 32 bytes",
        overlong,
        GenerateErrorType::InvalidModel,
        &long_object,
    ));
    for (label, manifest, type_, object) in cases {
        let refusal = validate_operation_vocabulary(&parsed_manifest(&manifest)).expect_err(label);
        assert_eq!(refusal.error_type(), type_, "{label}");
        assert!(refusal.to_string().contains(object), "{label}");
        assert_eq!(
            run(&all_stamps_catalog(), &manifest, &QUERY_SOURCES)
                .expect_err(label)
                .error_type(),
            type_,
            "{label}"
        );
    }

    let mut fits = with_audit_log(&json!([]), "P30D");
    fits["models"]["gadget"]["table"] = json!("r".repeat(31));
    validate_operation_vocabulary(&parsed_manifest(&fits))
        .expect("a logged relation of 31 bytes fits its history names");
    let mut unlogged_long = with_audit_log(&json!([]), "none");
    unlogged_long["models"]["gadget"]["table"] = json!("r".repeat(32));
    validate_operation_vocabulary(&parsed_manifest(&unlogged_long))
        .expect("a relation that keeps no log derives no history name");
}

/// A logged relation needs a primary key.
#[test]
fn a_logged_relation_needs_a_primary_key() {
    let logged = with_audit_log(&json!(ALL_STAMP_COLUMNS), "P30D");
    let stamped = all_stamps_catalog();
    let gadget = table(&stamped, "gadget");
    let keyless = replacing_table(
        &stamped,
        rebuilt_table(
            gadget,
            gadget.columns().to_vec(),
            gadget
                .constraints()
                .iter()
                .filter(|constraint| constraint.name() != "gadget_id_pkey")
                .cloned()
                .collect(),
        ),
    );
    let refusal = run(&keyless, &logged, &QUERY_SOURCES).expect_err("a keyless logged relation");
    assert_eq!(refusal.error_type(), GenerateErrorType::InvalidModel);
    assert!(refusal.to_string().contains("inventory.gadget"));
}

#[test]
fn integer_keys_use_typed_data_and_server_generated_create_ids() {
    use wamn_schema::ir::{ColumnGeneration, IdentityMode};

    let base = catalog(false);
    let gadget = table(&base, "gadget");
    for (ty, rust, default) in [
        (SqlValueType::Int32, "i32", "42"),
        (SqlValueType::Int64, "i64", "9007199254740993"),
    ] {
        for generation in [
            None,
            Some(ColumnGeneration::Identity {
                mode: IdentityMode::Always,
            }),
            Some(ColumnGeneration::Identity {
                mode: IdentityMode::ByDefault,
            }),
        ] {
            let columns = gadget
                .columns()
                .iter()
                .map(|column| {
                    if column.name() == "id" {
                        Column::new(
                            "id",
                            ty,
                            false,
                            generation.is_none().then(|| default.into()),
                            generation.clone(),
                        )
                    } else {
                        column.clone()
                    }
                })
                .collect();
            let catalog = replacing_table(
                &base,
                rebuilt_table(gadget, columns, gadget.constraints().to_vec()),
            );
            let mut manifest = manifest();
            let model = &mut manifest["models"]["gadget"];
            model["server_owned_fields"]
                .as_array_mut()
                .unwrap()
                .retain(|field| field != "id");
            model["delete_mode"] = json!("hard");
            model["operations"]["query"]
                .as_object_mut()
                .unwrap()
                .remove("authored_sql");
            model["operations"]["create"] = json!({"permission": "gadget.create", "writable_fields": ["stock_id"], "result": "one"});
            model["operations"]["delete"] = json!({"permission": "gadget.delete", "revision_field": "row_version", "result": "one"});
            let package = run(&catalog, &manifest, &[]).unwrap();
            let data = std::str::from_utf8(
                package
                    .files()
                    .iter()
                    .find(|file| file.path() == "generated/data/gadget.rs")
                    .unwrap()
                    .bytes(),
            )
            .unwrap();
            let parsed = syn::parse_file(data).unwrap();
            for (local, description) in &package.operations {
                if !local.as_str().starts_with("gadget.")
                    || !["get", "update", "delete"].contains(&description.operation.type_.as_str())
                {
                    continue;
                }
                let action = local.as_str().split_once('.').unwrap().1;
                let function = parsed
                    .items
                    .iter()
                    .find_map(|item| match item {
                        syn::Item::Fn(function) if function.sig.ident == action => Some(function),
                        _ => None,
                    })
                    .expect("the declared operation has a data interface");
                let argument = function.sig.inputs.iter().find_map(|argument| match argument {
                    syn::FnArg::Typed(argument) if matches!(argument.pat.as_ref(), syn::Pat::Ident(name) if name.ident=="id") => Some(argument),
                    _ => None,
                }).expect("the data interface takes its declared key");
                let syn::Type::Path(type_) = argument.ty.as_ref() else {
                    panic!("id has no scalar type")
                };
                assert!(type_.path.is_ident(rust));
            }
            let create = std::str::from_utf8(
                package
                    .files()
                    .iter()
                    .find(|file| file.path() == "generated/sql/gadget/create.sql")
                    .unwrap()
                    .bytes(),
            )
            .unwrap();
            let parsed = pg_query::parse(create, pg_query::ParserOptions::DEFAULT).unwrap();
            let Some(pg_query::NodeEnum::InsertStmt(insert)) = parsed.protobuf.stmts[0]
                .stmt
                .as_ref()
                .unwrap()
                .node
                .as_ref()
            else {
                panic!("create must insert")
            };
            let columns: Vec<_> = insert
                .cols
                .iter()
                .map(|node| match node.node.as_ref().unwrap() {
                    pg_query::NodeEnum::ResTarget(column) => column.name.as_str(),
                    _ => panic!("insert column must name a field"),
                })
                .collect();
            let writable = manifest["models"]["gadget"]["operations"]["create"]["writable_fields"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| name.as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(columns, writable);
            let selected = insert
                .returning_clause
                .as_ref()
                .expect("create must return fields")
                .exprs
                .iter()
                .filter_map(|node| match node.node.as_ref()? {
                    pg_query::NodeEnum::ResTarget(target) => target.val.as_ref()?.node.as_ref(),
                    _ => None,
                })
                .filter_map(|node| match node {
                    pg_query::NodeEnum::ColumnRef(column) => column.fields.last()?.node.as_ref(),
                    _ => None,
                })
                .any(|node| matches!(node, pg_query::NodeEnum::String(name) if name.sval == "id"));
            assert!(selected);
            let input = description_json(&package, "gadget.create", "input");
            assert!(input.get("id").is_none());
            assert_eq!(input["request"]["over"], "writable_fields");
            for declared in [false, true] {
                manifest["models"]["gadget"]["server_owned_fields"] =
                    if declared { json!(["id"]) } else { json!([]) };
                let package = run(&catalog, &manifest, &[])
                    .expect("the database owns a generated integer key");
                for action in ["create", "get", "update", "delete", "query"] {
                    let input = description_json(&package, &format!("gadget.{action}"), "input");
                    assert_eq!(
                        input["server_owned_fields"]["fields"]
                            .as_array()
                            .unwrap()
                            .contains(&json!("id")),
                        action == "create",
                        "{action}: {input}"
                    );
                    if matches!(action, "get" | "update" | "delete") {
                        assert_eq!(input["id"]["required"], true, "{action}: {input}");
                    }
                }
            }
            manifest["models"]["gadget"]["operations"]["create"]["writable_fields"] =
                json!(["id", "stock_id"]);
            let _error = run(&catalog, &manifest, &[]).unwrap_err();
        }
    }
}

#[test]
fn text_keys_use_string_data_and_operation_contracts() {
    let catalog = catalog_with_gadget_key(&catalog(false), SqlValueType::Text);
    let mut manifest = manifest();
    let model = &mut manifest["models"]["gadget"];
    model["min_lengths"] = json!({"id": 1});
    model["delete_mode"] = json!("hard");
    model["operations"]["query"]
        .as_object_mut()
        .unwrap()
        .remove("authored_sql");
    model["operations"]["delete"] = json!({
        "permission": "gadget.delete", "revision_field": "row_version", "result": "one"
    });
    let package = run(&catalog, &manifest, &[]).unwrap();
    let source = |path| {
        package
            .files()
            .iter()
            .find(|file| file.path() == path)
            .unwrap()
            .bytes()
    };
    let accessors =
        syn::parse_file(std::str::from_utf8(source("generated/wamn/gadget.rs")).unwrap()).unwrap();
    let row_id = accessors.items.iter().find_map(|item| match item {
        syn::Item::Struct(row) if row.ident == "GadgetRow" => row
            .fields
            .iter()
            .find(|field| field.ident.as_ref().is_some_and(|name| name == "id")),
        _ => None,
    });
    assert!(matches!(&row_id.unwrap().ty, syn::Type::Path(ty) if ty.path.is_ident("String")));

    let mut wit = wit_parser::Resolve::default();
    wit.push_source(
        "node.wit",
        include_str!("../../../../wit/wamn-node/package.wit"),
    )
    .unwrap();
    let wit_package = wit
        .push_source(
            "gadget.wit",
            std::str::from_utf8(source(
                "generated/wit/deps/platform-gadget-gadget/package.wit",
            ))
            .unwrap(),
        )
        .unwrap();
    let openapi: Value = serde_json::from_slice(source("generated/openapi.json")).unwrap();
    for (local, operation) in &package.operations {
        let (model, action) = local.as_str().split_once('.').unwrap();
        let interface = &wit.interfaces[wit.packages[wit_package].interfaces[action]];
        let record = if action == "query" {
            "query-row".to_owned()
        } else {
            format!("{action}-request")
        };
        let wit_parser::TypeDefKind::Record(record) = &wit.types[interface.types[&record]].kind
        else {
            panic!("{local} must expose an ID field");
        };
        assert_eq!(
            record
                .fields
                .iter()
                .find(|field| field.name == "id")
                .unwrap()
                .ty,
            wit_parser::Type::String
        );

        let bind = if action == "query" { "cursor_id" } else { "id" };
        for statement in &operation.operation.statements {
            let parameter = statement
                .binds
                .iter()
                .find(|parameter| parameter.name == bind)
                .unwrap();
            assert_eq!(parameter.ty, SqlValueType::Text, "{local}");
        }
        let path = wamn_routes::route_path("", model, action);
        let method = operation.operation.type_.http_method().to_ascii_lowercase();
        let route = &openapi["paths"][path][method];
        let key = if action == "query" {
            let result = operation.result.as_ref().unwrap();
            assert_eq!(
                result
                    .fields
                    .iter()
                    .find(|field| field.path == "id")
                    .unwrap()
                    .ty,
                SqlValueType::Text
            );
            route.pointer(concat!(
                "/responses/200/content/application~1json/schema/items/oneOf/0/properties/value",
                "/properties/item/items/properties/id"
            )).unwrap()
        } else {
            assert_eq!(operation.input.scalar_inputs["id"].ty, "text");
            if operation.operation.type_.is_read() {
                &route["parameters"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|parameter| parameter["name"] == "id")
                    .unwrap()["content"]["application/json"]["schema"]
            } else {
                route
                    .pointer("/requestBody/content/application~1json/schema/items/properties/id")
                    .unwrap()
            }
        };
        assert_eq!(key["type"], "string", "{local}");
        assert!(
            key.get("pattern").is_none() && key.get("format").is_none(),
            "{local}"
        );
    }

    let root = tempfile::tempdir().unwrap();
    for file in package.files() {
        let path = root.path().join(file.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file.bytes()).unwrap();
    }
    let source = root.path().join("consumer.rs");
    std::fs::write(
        &source,
        r#"
        #[path = "generated/data/mod.rs"]
        pub mod data;

        use wamn_guest::postgres_statements::{Connection, Transaction};

        pub async fn access(connection: &mut Connection, transaction: &mut Transaction, id: &str) {
            let _ = data::gadget::get(connection, id.to_owned()).await;
            let _ = data::gadget::query(connection, data::gadget::QueryInput::default()).await;
            let _ = data::gadget::update(transaction, id.to_owned(), 1, None).await;
            let _ = data::gadget::delete(transaction, id.to_owned(), 1).await;
        }
    "#,
    )
    .unwrap();
    let (libraries, dependencies) =
        super::sql_layout_tests::guest_artifacts(&[("wamn_guest", None)]);
    super::sql_layout_tests::compile_guest_source(
        &source,
        &libraries,
        &dependencies,
        &["--crate-type=lib", "--emit=metadata"],
    );
}

#[test]
fn authored_command_accepts_text_key_references_and_line_revision_guards() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("wamn.k"),
        r#"
import manifest

manifest.Package {
    package = {id = "fixture", version = "1.0.0"}
    models = {
        gadget = manifest.Model("gadget", "inventory") {
            table = "gadget"
            owner = "fixture"
            default_sort = {field = "id", direction = "ascending"}
            audit_log = {columns = ["created_at"], retention = "none"}
            min_lengths = {id = 1}
            operations: {get: {result = "one"}}
        }
    }
    custom_operations = {
        "gadget.merge" = manifest.Command("gadget.merge") {
            connection = None
            transaction = None
            automatic_retry = None
            idempotent_by = "stateless"
            input: {
                line = {minimum = 2, maximum = 100}
                revision_guards = {"line[].expected_revision" = "line[].gadget_id"}
                labels = {
                    "destination_id" = {references = {model = "gadget"}}
                    "line[].gadget_id" = {references = {model = "gadget"}}
                }
            }
        }
    }
    components = {fixture = {}}
}
"#,
    )
    .unwrap();
    let wit = root.path().join("component/wit/deps/fixture-gadget");
    std::fs::create_dir_all(&wit).unwrap();
    std::fs::write(wit.join("custom.wit"), r"
interface merge {
    use wamn:node/types@0.2.0.{node-context, node-error};
    type revision-long = s64;
    record merge-line { gadget-id: string, expected-revision: revision-long }
    record merge-request { destination-id: string, line: list<merge-line> }
    record invalid-input-detail {
        field: string,
        minimum: option<string>,
        maximum: option<string>,
        observed: option<string>,
    }
    record permission-denied-detail { operation: string }
    variant merge-error {
        invalid-input(invalid-input-detail),
        permission-denied(permission-denied-detail),
        internal-error,
    }
    record merge-item { request-id: string, input: result<merge-request, invalid-input-detail> }
    record merge-result { id: string }
    record merge-outcome { request-id: string, outcome: result<merge-result, merge-error> }
    run: async func(ctx: node-context, input: list<merge-item>) -> result<list<merge-outcome>, node-error>;
}
").unwrap();
    let source = crate::build::prepare_source(root.path()).unwrap();
    let mut manifest = crate::build::apply_statement_types(
        source.manifest().clone(),
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    let catalog = catalog_with_gadget_key(&catalog(false), SqlValueType::Text);
    super::derive_model(&catalog, &mut manifest, &[], &[]).unwrap();
    let transactions = super::StatementTransactionality::default();
    let input = super::GenerationInput::new(&catalog, &[], &transactions);
    let corpus = super::sql_corpus(&input, &manifest).unwrap();
    let package = super::generate_described(&input, &manifest, &corpus).unwrap();
    let fields = package.operations["gadget.merge"]
        .input
        .fields
        .as_ref()
        .unwrap();
    let field = |path| fields.iter().find(|field| field.path == path).unwrap();
    let line = field("value.line[].gadget_id");
    for reference in [field("value.destination_id"), line] {
        assert_eq!(reference.ty, SqlValueType::Text);
        assert_eq!(
            reference.references.as_ref().unwrap().model.as_str(),
            "gadget"
        );
    }
    let revision = field("value.line[].expected_revision");
    assert_eq!(revision.ty, SqlValueType::Int64);
    assert_eq!(revision.revision.guards(), Some(line.path.as_str()));
}

#[test]
fn generated_operations_require_a_supported_single_column_key() {
    let base = catalog(false);
    let gadget = table(&base, "gadget");
    for ty in [
        SqlValueType::Uuid,
        SqlValueType::Int32,
        SqlValueType::Int64,
        SqlValueType::Text,
        SqlValueType::Boolean,
        SqlValueType::Float64,
        SqlValueType::Bytes,
        SqlValueType::Numeric,
        SqlValueType::Timestamptz,
        SqlValueType::Json,
    ] {
        let catalog = catalog_with_gadget_key(&base, ty);
        let mut manifest = manifest();
        if ty == SqlValueType::Text {
            manifest["models"]["gadget"]["min_lengths"] = json!({"id": 1});
        }
        let result = run(&catalog, &manifest, &QUERY_SOURCES);
        if matches!(ty, SqlValueType::Uuid | SqlValueType::Text) {
            result.unwrap();
        } else {
            let error = result.unwrap_err();
            assert_eq!(
                error.error_type(),
                GenerateErrorType::InvalidModel,
                "{ty:?}"
            );
        }
    }
    let manifest = manifest();
    for keys in [vec![], vec!["id", "stock_id"], vec!["stock_id"]] {
        let mut constraints = gadget
            .constraints()
            .iter()
            .filter(|constraint| {
                !matches!(
                    constraint.constraint_type(),
                    ConstraintType::PrimaryKey { .. }
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        if !keys.is_empty() {
            constraints.push(Constraint::primary_key("gadget_id_pkey", keys).unwrap());
        }
        let catalog = replacing_table(
            &base,
            rebuilt_table(gadget, gadget.columns().to_vec(), constraints),
        );
        let error = run(&catalog, &manifest, &QUERY_SOURCES).unwrap_err();
        assert_eq!(error.error_type(), GenerateErrorType::InvalidModel);
    }
}

#[test]
fn generated_create_refuses_a_text_key() {
    let catalog = catalog_with_gadget_key(&catalog(false), SqlValueType::Text);
    let mut manifest = manifest();
    manifest["models"]["gadget"]["min_lengths"] = json!({"id": 1});
    manifest["models"]["gadget"]["operations"] = json!({
        "create": {"permission": "gadget.create", "writable_fields": ["stock_id"], "result": "one"}
    });
    let error = run(&catalog, &manifest, &[]).expect_err("a text key forbids generated create");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);

    manifest["models"]["gadget"]["operations"]["query"] = json!({
        "permission": "gadget.query", "result": "page", "filters": [{"field": "unknown"}]
    });
    let error = run(&catalog, &manifest, &[]).expect_err("query validation runs before create");
    assert_eq!(error.error_type(), GenerateErrorType::UnknownColumn);
}

#[test]
fn a_text_key_requires_a_declared_id_minimum_length() {
    let catalog = catalog_with_gadget_key(&catalog(false), SqlValueType::Text);
    let error = run(&catalog, &manifest(), &QUERY_SOURCES)
        .expect_err("a text key requires a declared id minimum length");
    assert_eq!(error.error_type(), GenerateErrorType::InvalidModel);
}

fn catalog_with_gadget_key(base: &CatalogIr, ty: SqlValueType) -> CatalogIr {
    let gadget = table(base, "gadget");
    let columns = gadget
        .columns()
        .iter()
        .map(|column| {
            if column.name() == "id" {
                Column::new("id", ty, false, None, None)
            } else {
                column.clone()
            }
        })
        .collect();
    let mut constraints = gadget.constraints().to_vec();
    if ty == SqlValueType::Text {
        constraints
            .push(Constraint::check("gadget_id_check", "(char_length(btrim(id)) >= 1)").unwrap());
    }
    replacing_table(base, rebuilt_table(gadget, columns, constraints))
}

fn changes_manifest() -> Value {
    let mut value = manifest();
    let model = &mut value["models"]["gadget"];
    model["audit_log"]["retention"] = json!("unlimited");
    model["operations"]["query"]
        .as_object_mut()
        .unwrap()
        .remove("authored_sql");
    value
}

#[test]
fn changes_accept_an_int64_write_revision() {
    run(&catalog(false), &changes_manifest(), &[]).unwrap();
}

#[test]
fn create_columns_cannot_use_the_idempotency_key() {
    use wamn_package::manifest::IDEMPOTENCY_KEY_FIELD;

    let catalog = catalog_with_columns(&[(IDEMPOTENCY_KEY_FIELD, SqlValueType::Text, true)]);
    let mut document = create_manifest();
    document["models"]["gadget"]["operations"]["create"]["writable_fields"] =
        json!(["stock_id", IDEMPOTENCY_KEY_FIELD]);
    let error = run(&catalog, &document, &QUERY_SOURCES).unwrap_err();
    assert_eq!(error.error_type(), GenerateErrorType::InvalidOperation);
}

#[test]
fn query_filters_cannot_use_platform_request_names() {
    let mut document = changes_manifest();
    let query = &mut document["models"]["gadget"]["operations"]["query"];
    query["filters"] = json!([]);
    query["search"] = json!({"fields": ["part_code"]});
    let package = run(&catalog(false), &document, &[]).unwrap();
    let source = package
        .files()
        .iter()
        .find(|file| file.path() == "generated/wit/deps/platform-gadget-gadget/package.wit")
        .unwrap();
    let mut wit = wit_parser::Resolve::default();
    wit.push_source(
        "node.wit",
        include_str!("../../../../wit/wamn-node/package.wit"),
    )
    .unwrap();
    let package = wit
        .push_source("gadget.wit", std::str::from_utf8(source.bytes()).unwrap())
        .unwrap();
    let query = &wit.interfaces[wit.packages[package].interfaces["query"]];
    let wit_parser::TypeDefKind::Record(request) = &wit.types[query.types["query-request"]].kind
    else {
        panic!("query request must be a record");
    };
    for with_sort_and_search in [true, false] {
        let query = &mut document["models"]["gadget"]["operations"]["query"];
        if !with_sort_and_search {
            let fields = query.as_object_mut().unwrap();
            fields.remove("sort");
            fields.remove("search");
        }
        for field in &request.fields {
            let name = field.name.replace('-', "_");
            let catalog = catalog_with_columns(&[(&name, SqlValueType::Text, true)]);
            document["models"]["gadget"]["operations"]["query"]["filters"] =
                json!([{"field": name, "match": "is_null"}]);
            let result = run(&catalog, &document, &[]);
            if !with_sort_and_search && name == "search" {
                result.unwrap();
            } else {
                let error = result.expect_err(&name);
                // PostgreSQL reserves `limit`, so column validation rejects it first.
                let expected = if name == "limit" {
                    GenerateErrorType::InvalidIdentity
                } else {
                    GenerateErrorType::InvalidOperation
                };
                assert_eq!(error.error_type(), expected, "{name}");
            }
        }
    }
}

#[test]
fn model_columns_cannot_use_platform_changes_row_names() {
    let document = changes_manifest();
    let manifest = parsed_manifest(&document);
    let catalog = catalog(false);
    let gadget = table(&catalog, "gadget");
    let rows = super::rust::changes_rows(
        &"gadget".parse().unwrap(),
        &manifest.models["gadget"],
        gadget,
        crate::key::key_type(gadget).unwrap(),
    );
    for field in rows.into_iter().flat_map(|row| row.fields) {
        let name = field.name.as_str();
        if gadget.columns().iter().any(|column| column.name() == name) {
            continue;
        }
        let collision = catalog_with_columns(&[(name, SqlValueType::Text, true)]);
        let error = run(&collision, &document, &[]).expect_err(name);
        assert_eq!(
            error.error_type(),
            GenerateErrorType::InvalidOperation,
            "{name}"
        );
    }
}

#[test]
fn changes_statement_and_data_rows_have_distinct_names() {
    let package = run(&catalog(false), &changes_manifest(), &[]).unwrap();
    let sql = package
        .files()
        .iter()
        .find(|file| file.path() == "generated/wamn/gadget.rs")
        .unwrap();
    let sql = syn::parse_file(std::str::from_utf8(sql.bytes()).unwrap()).unwrap();
    assert!(sql.items.iter().any(
        |item| matches!(item, syn::Item::Fn(function) if function.sig.ident == super::CHANGES_STATEMENT)
    ));
    let mut names = std::collections::BTreeSet::new();
    for item in &sql.items {
        if let syn::Item::Struct(row) = item {
            assert!(names.insert(&row.ident), "duplicate row type {}", row.ident);
        }
    }
}

#[test]
fn a_query_with_history_supports_changes_by_default() {
    let package = run(&catalog(false), &changes_manifest(), &[]).unwrap();
    assert!(package.operations["gadget.query"].input.changes.is_some());
}

#[test]
fn a_query_without_history_omits_changes_by_default() {
    let mut value = changes_manifest();
    value["models"]["gadget"]["audit_log"]["retention"] = json!("none");
    let package = run(&catalog(false), &value, &[]).unwrap();
    assert!(package.operations["gadget.query"].input.changes.is_none());
}

#[test]
fn explicitly_enabled_changes_require_history() {
    let mut value = changes_manifest();
    value["models"]["gadget"]["audit_log"]["retention"] = json!("none");
    value["models"]["gadget"]["operations"]["query"]["changes"] = json!(true);
    let refusal = run(&catalog(false), &value, &[]).unwrap_err();
    assert_eq!(refusal.error_type(), GenerateErrorType::InvalidModel);
}

#[test]
fn changes_refuse_authored_list_sql() {
    for explicit in [false, true] {
        let mut value = manifest();
        value["models"]["gadget"]["audit_log"]["retention"] = json!("unlimited");
        if explicit {
            value["models"]["gadget"]["operations"]["query"]["changes"] = json!(true);
        }
        let refusal = run(&catalog(false), &value, &QUERY_SOURCES).unwrap_err();
        assert_eq!(refusal.error_type(), GenerateErrorType::InvalidModel);
    }
}

#[test]
fn an_authored_list_defaults_to_no_changes_and_refuses_a_table() {
    let mut value = manifest();
    let mut operation = projection_operation();
    operation["result"]["class"] = json!("bounded_list");
    operation["lists"] = json!({"model": "gadget", "key_field": "id"});
    operation["statements"]["load_gadget_part"]["fetch"] = json!("bounded_list");
    value["custom_operations"]["quality.load_gadget_part"] = operation;
    let mut sources = QUERY_SOURCES.to_vec();
    sources.push(AuthoredSql::new(
        "query/quality_gadget_part.sql",
        b"SELECT id FROM gadget WHERE id = $1;",
    ));
    let default = run(&catalog(false), &value, &sources).unwrap();
    value["custom_operations"]["quality.load_gadget_part"]["changes"] = json!(false);
    assert_eq!(default, run(&catalog(false), &value, &sources).unwrap());
    value["custom_operations"]["quality.load_gadget_part"]["changes"] = json!(true);
    let refusal = run(&catalog(false), &value, &sources).unwrap_err();
    assert_eq!(refusal.error_type(), GenerateErrorType::InvalidOperation);
}

#[test]
fn a_model_without_a_list_read_has_no_changes() {
    let mut value = changes_manifest();
    value["models"]["gadget"]["operations"]
        .as_object_mut()
        .unwrap()
        .remove("query");
    run(&catalog(false), &value, &[]).expect("no list read means no default changes");
    assert!(!parsed_manifest(&value).models["gadget"].changes_enabled());
}

#[test]
fn the_model_level_changes_is_refused() {
    let mut value = changes_manifest();
    value["models"]["gadget"]["changes"] = json!(false);
    let refusal = run(&catalog(false), &value, &[]).unwrap_err();
    assert_eq!(refusal.error_type(), GenerateErrorType::InvalidManifest);
}
