//! The local application host, device loop, and edge commands.

mod app;
mod artifact_source;
mod authenticator;
mod byte_stream;
mod config;
mod connection;
mod device;
mod grants;
mod native_operation;
mod operation;
mod pending;
mod platform;
mod policy;
mod release;
mod release_manifest;
mod requests;
mod routing;
mod serial;
mod serve;
mod serving_context;
mod status;
mod store;

pub use config::{CONFIG_VARIABLE, EdgeConfig};
pub use requests::{USAGE as REQUESTS_USAGE, run as run_requests};
pub use serve::serve;
pub use status::{read as read_status, text_of as format_status};
