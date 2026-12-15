//! `jsonata` — evaluate one JSONata expression on the node input.
//!
//! The expression is the graph parameter `expression`: configuration, not
//! input. Deliveries evaluate it in the guest sandbox. The node holds no effect authority.
//!
//! The node emits the expression's result as it is. A result that JSONata
//! calls undefined, for example a path that matches nothing, emits `null`.
//!
//! The graph declares `input-schema` and `output-schema` for its port contracts.
//!
//! Malformed JSON input produces `invalid_input`. An invalid expression or a
//! failed evaluation produces a terminal error.
#![cfg_attr(target_arch = "wasm32", expect(unsafe_code, reason = "wit-bindgen"))]
#[allow(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]
mod bindings {
    wit_bindgen::generate!({
        world: "wamn:jsonata/jsonata@0.1.0",
        path: ["../../../wit/wamn-log", "../../../wit/wamn-node", "wit"],
        generate_all,
    });
}

use bindings::exports::wamn::node::handler::{Emission, Guest, NodeContext, NodeError};
use node_errors::{invalid_config, parse_config, parse_input, terminal};
use wamn_jsonata::{EvaluationErrorType, evaluate_with_parameters};

#[path = "../../node-errors.rs"]
mod node_errors;

struct Component;

impl Guest for Component {
    fn run(context: NodeContext, input: String) -> Result<Emission, NodeError> {
        let input = parse_input(&input, |error| format!("input is not JSON: {error}"))?;
        let config = parse_config(&context.config, |error| {
            format!("config is not JSON: {error}")
        })?;
        let expression = config
            .get("expression")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| invalid_config("expression must be a string"))?;
        let port = config
            .get("port")
            .map(|port| {
                port.as_str()
                    .filter(|port| [MAIN_PORT, REQUEST_ELEMENTS_PORT].contains(port))
                    .ok_or_else(|| invalid_config("port must be main or items"))
            })
            .transpose()?;
        if config
            .get("parameters")
            .is_some_and(|value| !value.is_object())
        {
            return Err(invalid_config("parameters must be an object"));
        }
        let payload = evaluate_with_parameters(expression, &input, &config["parameters"]).map_err(
            |error| match error.error_type() {
                EvaluationErrorType::Expression => terminal(
                    "invalid_expression",
                    format!("the expression does not parse: {}", error.message()),
                ),
                EvaluationErrorType::Evaluation => {
                    terminal("evaluation_failed", error.message().to_owned())
                }
            },
        )?;
        let selected_port = select_port(&config, &payload)?;
        let port = selected_port.as_deref().or(port);
        Ok(Emission {
            payload,
            port: port.map(str::to_owned),
        })
    }
}

/// Select an existing output port from the expression result.
fn select_port(config: &serde_json::Value, payload: &str) -> Result<Option<String>, NodeError> {
    let Some(pointer) = config.get("port-input-pointer") else {
        return Ok(None);
    };
    let pointer = pointer
        .as_str()
        .ok_or_else(|| invalid_config("port-input-pointer must be a string"))?;
    let value: serde_json::Value = serde_json::from_str(payload)
        .map_err(|error| terminal("invalid_result", error.to_string()))?;
    let port = value
        .pointer(pointer)
        .and_then(serde_json::Value::as_str)
        .filter(|port| [MAIN_PORT, REQUEST_ELEMENTS_PORT].contains(port))
        .ok_or_else(|| {
            terminal(
                "invalid_port",
                "port-input-pointer must select main or items",
            )
        })?;
    Ok(Some(port.to_owned()))
}

/// The default output port.
const MAIN_PORT: &str = "main";
/// The alternate output port.
const REQUEST_ELEMENTS_PORT: &str = "items";

#[cfg(target_arch = "wasm32")]
bindings::export!(Component with_types_in bindings);

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn port_pointer_selects_only_existing_ports() {
        let config = json!({"port-input-pointer":"/0/port"});
        for port in ["main", "items"] {
            assert_eq!(
                super::select_port(&config, &json!([{"port":port}]).to_string())
                    .unwrap()
                    .as_deref(),
                Some(port)
            );
        }
        for input in [json!([]), json!([{"port":42}]), json!([{"port":"unknown"}])] {
            assert!(super::select_port(&config, &input.to_string()).is_err());
        }
        assert!(super::select_port(&json!({"port-input-pointer":7}), "[]").is_err());
        assert_eq!(super::select_port(&json!({}), "[]").unwrap(), None);
    }
}
