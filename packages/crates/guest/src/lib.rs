pub mod data_access;
pub mod postgres_statements;
pub mod topic;

mod logging {
    wit_bindgen::generate!({
        inline: "package wamn:guest; world diagnostics { import wamn:log/logging@0.1.0; }",
        path: "../../../wit/wamn-log",
        generate_all,
    });
}

pub use host::Level;
use logging::wamn::log::logging as host;

/// Emit developer fields as encoded JSON. The host preserves invalid JSON as text.
pub fn log(level: Level, message: &str, fields: &[(&str, &str)]) {
    let fields = fields
        .iter()
        .map(|&(name, value)| host::Field {
            name: name.to_owned(),
            value: host::JsonValue {
                encoded_json: value.to_owned(),
            },
        })
        .collect::<Vec<_>>();
    host::log(level, message, &fields);
}
