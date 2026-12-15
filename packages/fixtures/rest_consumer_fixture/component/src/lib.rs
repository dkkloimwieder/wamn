//! Store fixture items under their stable upstream keys.
#![expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits equal length and capacity"
)]
#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]
wit_bindgen::generate!({
    world: "rest-consumer-fixture:component/rest-consumer-fixture@0.1.0",
    path: [
        "../../../../wit/wamn-node",
        "../../../../wit/wamn-log",
        "../../../../wit/wamn-postgres",
        "../../../target/wamn/rest_consumer_fixture/wit",
        "wit/authored.wit",
    ],
    generate_all,
    generate_unused_types: true,
    async: true,
});

struct Component;
#[cfg(target_arch = "wasm32")]
export!(Component);

use exports::rest_consumer_fixture::item::record as contract;
mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/rest_consumer_fixture/wit/item_record_operation.rs"
    ));
}
#[expect(
    dead_code,
    reason = "The SQL returns provenance columns to derive its conflict-key SELECT grants."
)]
mod statements {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/rest_consumer_fixture/wamn/item_record.rs"
    ));
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    key: String,
    name: String,
}

fn items(value: &str) -> Result<Vec<Item>, contract::RecordError> {
    let items: Vec<Item> = serde_json::from_str(value)
        .map_err(|_| operation::map_error("invalid_input", |_| Some("value.items".into())))?;
    if items
        .iter()
        .any(|item| item.key.is_empty() || item.name.is_empty())
    {
        return Err(operation::map_error("invalid_input", |_| {
            Some("value.items".into())
        }));
    }
    Ok(items)
}

async fn handle(
    transaction: &mut wamn_guest::postgres_statements::Transaction,
    request: contract::RecordRequest,
) -> Result<contract::RecordResult, contract::RecordError> {
    use wamn_guest::postgres_statements::StatementErrorType;
    let mut keys = Vec::new();
    for item in items(&request.items.encoded_json)? {
        let row = statements::record_item(
            transaction,
            item.key.clone(),
            item.name,
            wamn_guest::postgres_statements::Uuid(request.external_system_id.clone()),
        )
        .await
        .map_err(|error| {
            let code = match error.type_() {
                StatementErrorType::SerializationFailure
                | StatementErrorType::ConnectionUnavailable => "retry",
                StatementErrorType::StatementTimeout => "timeout",
                _ => "internal_error",
            };
            operation::map_error(code, |_| None)
        })?;
        keys.push(row.map_or(item.key, |row| row.key));
    }
    Ok(contract::RecordResult {
        keys: wamn::node::types::JsonValue {
            encoded_json: serde_json::json!(keys).to_string(),
        },
    })
}
operation::export_operation!(Component, contract, wamn::node::types, handle, operation);

#[cfg(test)]
mod tests {
    #[test]
    fn an_empty_batch_succeeds_and_malformed_items_refuse() {
        assert!(super::items("[]").unwrap().is_empty());
        assert!(super::items(r#"[{"key":"1","name":"one"}]"#).is_ok());
        assert!(super::items(r#"[{"key":"1"}]"#).is_err());
        assert!(super::items(r#"[{"key":"","name":"one"}]"#).is_err());
    }
}
