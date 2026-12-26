#![expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]
#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]
use exports::edge_repeater::reading::repeat;
use serde_json::{Value, json};
use wamn::connection::http::{self, Request};
use wamn::event::event::EventInput;
use wamn::node::types::{ErrorDetail, NodeError};

wit_bindgen::generate!({
    world: "edge-repeater:component/repeater@0.1.0",
    path: [
        "../../../../wit/wamn-connection",
        "../../../../wit/wamn-event",
        "../../../../wit/wamn-node",
        "../../../target/wamn/edge_repeater/wit",
        "wit/authored.wit",
    ],
    generate_all,
    async: true,
});

struct Component;

#[cfg(target_arch = "wasm32")]
export!(Component);

fn failure(message: &str) -> NodeError {
    NodeError::Terminal(ErrorDetail {
        message: message.into(),
        code: None,
    })
}

impl repeat::Guest for Component {
    async fn run(input: EventInput) -> Result<(), NodeError> {
        let reading: Value =
            serde_json::from_str(&input.body).map_err(|_| failure("invalid reading"))?;
        if reading["frame"] != "repeat" {
            return Ok(());
        }
        let device = input.device.ok_or_else(|| failure("missing device"))?;
        let response = http::send(Request {
            requirement: device,
            method: "POST".into(),
            path_and_query: "/reading/publish".into(),
            headers: Vec::new(),
            body: Some(
                json!([{"request_id": input.message_id, "value": reading}])
                    .to_string()
                    .into_bytes(),
            ),
            idempotency_key: None,
        })
        .await
        .map_err(|_| failure("device call failed"))?;
        if response.status == 200 {
            Ok(())
        } else {
            Err(failure("device refused the call"))
        }
    }
}
