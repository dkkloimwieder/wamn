#![expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]

//! One package-grain component for the platform fixture overlay.
//!
//! The overlay implements `numbered_label.create` and `widget.get`.
//! `widget.get` reads the field that the overlay adds.
//! The component includes the generated data functions for both operations.
//! `notice.record` calls the operation of the base with the same name.
#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]
mod notice;

/// The generated operations, whole, with their data functions.
mod generated {
    #[expect(
        dead_code,
        reason = "the generated refusal is the whole closed vocabulary, and a get constructs part of it"
    )]
    mod data {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../target/wamn/platform_fixture_overlay/data/mod.rs"
        ));
    }
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/platform_fixture_overlay/component/mod.rs"
    ));
}

wit_bindgen::generate!({
    world: "platform-fixture-overlay:component/fixture-overlay@0.1.0",
    path: [
        "../../../../wit/wamn-event",
        "../../../../wit/wamn-node",
        "../../../../wit/wamn-postgres",
        "../../../target/wamn/platform_fixture/wit/deps/platform-fixture-notice",
        "../../../target/wamn/platform_fixture_overlay/wit",
        "wit/authored.wit",
    ],
    generate_all,
    async: true,
});

struct Component;

impl generated::numbered_label::create::Action for Component {}
impl generated::widget::get::Action for Component {}

#[cfg(target_arch = "wasm32")]
export!(Component);
