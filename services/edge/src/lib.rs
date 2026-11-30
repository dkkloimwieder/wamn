//! The local application host, device loop, and edge commands.
//!
//! This crate refuses to depend on:
//!
//! - Upper layers: the cloud service crates.
//! - Postgres: `tokio-postgres`, `deadpool-postgres`, `postgres-types`, and
//!   `wamn-identity`, which links `tokio-postgres`.
//! - Network services: `async-nats`, `redis`.
//! - OCI: `oci-client`, `oci-wasm`.
//! - OTLP gRPC: `opentelemetry-otlp`, `tonic`.
//!
//! wash-runtime links `async-nats`, `redis`, `tonic`, `opentelemetry-otlp`,
//! `hyper-util`, and `hyper-rustls` with every feature off. The owner accepted
//! that list for the edge as for the engine (finding `wamn-qt1t`, spec section
//! 4.1), so the dependency test ignores what is reached only through
//! wash-runtime and pins that list. If its size costs the Pi too much, the
//! answer is a wash-runtime fork with those features off.

mod app;
mod artifact_source;
mod authenticator;
mod config;
mod device;
mod forward;
mod grants;
mod native_operation;
mod operation;
mod policy;
mod refusals;
mod release;
mod release_manifest;
mod routing;
mod samples;
mod serial;
mod serve;
mod serving_context;
mod status;
mod store;

pub use config::{CONFIG_VARIABLE, EdgeConfig};
pub use refusals::{USAGE as REFUSALS_USAGE, run as run_refusals};
pub use serve::serve;
pub use status::{read as read_status, text_of as format_status};
