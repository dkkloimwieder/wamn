//! Inventory application component.
#![expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]
#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]

mod current;
mod history;
mod open;
mod posting;
mod quantity;
mod trace;
mod transaction;

mod generated {
    pub(super) mod data {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../target/wamn/wamn_inventory/data/mod.rs"
        ));
    }
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_inventory/component/mod.rs"
    ));
}

wit_bindgen::generate!({
    world: "wamn-inventory:component/wamn-inventory@0.1.0",
    path: [
        "../../../../wit/wamn-node",
        "../../../../wit/wamn-log",
        "../../../../wit/wamn-postgres",
        "../../../target/wamn/wamn_inventory/wit",
        "wit/authored.wit",
    ],
    generate_all,
    generate_unused_types: true,
    async: true,
});

struct Component;

impl generated::item_type::get::Action for Component {}
impl generated::item_type::query::Action for Component {}
impl generated::item_status::get::Action for Component {}
impl generated::item_status::query::Action for Component {}
impl generated::item_revision_status::get::Action for Component {}
impl generated::item_revision_status::query::Action for Component {}
impl generated::facility_status::get::Action for Component {}
impl generated::facility_status::query::Action for Component {}
impl generated::location_type::get::Action for Component {}
impl generated::location_type::query::Action for Component {}
impl generated::location_status::get::Action for Component {}
impl generated::location_status::query::Action for Component {}
impl generated::inventory_type::get::Action for Component {}
impl generated::inventory_type::query::Action for Component {}
impl generated::inventory_status::get::Action for Component {}
impl generated::inventory_status::query::Action for Component {}
impl generated::inv_trx_line_type::get::Action for Component {}
impl generated::inv_trx_line_type::query::Action for Component {}
impl generated::inv_trx_reason::get::Action for Component {}
impl generated::inv_trx_reason::query::Action for Component {}
impl generated::unit_of_measure_type::get::Action for Component {}
impl generated::unit_of_measure_type::query::Action for Component {}
impl generated::unit_of_measure::get::Action for Component {}
impl generated::unit_of_measure::query::Action for Component {}
impl generated::facility::get::Action for Component {}
impl generated::facility::query::Action for Component {}
impl generated::facility::create::Action for Component {}
impl generated::facility::update::Action for Component {}
impl generated::location::get::Action for Component {}
impl generated::location::query::Action for Component {}
impl generated::location::create::Action for Component {}
impl generated::location::update::Action for Component {}
impl generated::item::get::Action for Component {}
impl generated::item::query::Action for Component {}
impl generated::item::create::Action for Component {}
impl generated::item::update::Action for Component {}
impl generated::item_revision::get::Action for Component {}
impl generated::item_revision::query::Action for Component {}
impl generated::item_revision::create::Action for Component {}
impl generated::item_revision::update::Action for Component {}
impl generated::inventory::get::Action for Component {}
impl generated::inventory::query::Action for Component {}

#[cfg(target_arch = "wasm32")]
export!(Component);
