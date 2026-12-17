//! Connection-authorized file storage and confined guest object operations.
//!
//! The WAMN plugin registers `wasmcloud:blobstore@0.1.0` and uses this crate.
//!
//! This crate resolves active connection generations and enforces what a guest
//! is allowed to do:
//!
//! * [`confinement`] turns the descriptor's environment-owned bucket and
//!   prefix into refusals — an author may name an object, never a container.
//! * [`intake`] bounds a body and requires its complete contents before a commit,
//!   so a truncated stream cannot overwrite a good object under a
//!   deterministic key.
//!
//! Key resolution refuses a path segment equal to `..`.
//! It trims trailing slashes from the prefix before it joins the prefix and key.

pub mod binding;
pub mod client;
pub mod confinement;
pub mod files;
pub mod intake;
pub mod observation;
pub mod store;
