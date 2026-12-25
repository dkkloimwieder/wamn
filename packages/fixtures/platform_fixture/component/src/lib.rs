#![expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]

//! One package-grain component exporting every platform fixture operation.
#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]
mod data;
mod events;

mod notice;
mod number;
mod widget;
mod widget_maker;

/// The generated operations, whole.
mod generated {
    use crate::data::generated as data;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/platform_fixture/component/mod.rs"
    ));
}

wit_bindgen::generate!({
    world: "platform-fixture:component/fixture@0.1.0",
    path: [
        "../../../../wit/wamn-event",
        "../../../../wit/wamn-node",
        "../../../../wit/wamn-postgres",
        "../../../target/wamn/platform_fixture/wit",
        "wit/authored.wit",
    ],
    generate_all,
    async: true,
});

struct Component;

impl generated::counter::get::Action for Component {}
impl generated::counter::query::Action for Component {}
impl generated::counter::create::Action for Component {}
impl generated::counter::update::Action for Component {}
impl generated::counter::delete::Action for Component {}
impl generated::numbered_label::create::Action for Component {}
impl generated::small_counter::get::Action for Component {}
impl generated::small_counter::create::Action for Component {}
impl generated::small_counter::update::Action for Component {}
impl generated::small_counter::delete::Action for Component {}
impl generated::widget::get::Action for Component {}
impl generated::widget::query::Action for Component {}
impl generated::widget::create::Action for Component {}
impl generated::widget::update::Action for Component {}
impl generated::widget::delete::Action for Component {}
impl generated::widget_maker::get::Action for Component {}
impl generated::widget_maker::query::Action for Component {}
impl generated::widget_tag::update::Action for Component {}

#[cfg(target_arch = "wasm32")]
export!(Component);
