#![expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]
#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]
mod operations;

wit_bindgen::generate!({
    world: "edge-caller:component/caller@0.1.0",
    path: [
        "../../../../wit/wamn-connection",
        "../../../../wit/wamn-node",
        "../../../target/wamn/edge_caller/wit",
        "wit/authored.wit",
    ],
    generate_all,
    async: true,
});

struct Component;

#[cfg(target_arch = "wasm32")]
export!(Component);
