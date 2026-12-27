//! Generates deterministic package artifacts from migration-derived schema IR.
//!
//! Core generation is a deterministic transformation: callers provide the
//! normalized [`CatalogIr`](wamn_schema::ir::CatalogIr), a typed manifest, and authored SQL bytes.
//!
//! Generated identifiers follow
//! `docs/architecture/naming.md`. Migration introspection owns
//! schema-to-IR normalization; that IR is generation's only structural input.
//!
//! Migrations author PostgreSQL schema selection. Generated and authored query
//! corpus files therefore use unqualified relations and inherit the host-owned
//! search path frozen by
//! `wit/wamn-postgres/package.wit`.

mod authored_wit;
mod authoring;
/// `wamn build`: the two-pass package build (docs/operations/building.md#wamn-build).
pub mod build;
mod build_database;
mod catalog;
/// Catalog facts for changes on authored queries.
pub mod changes;
mod command;
mod describe;
mod describe_cache;
mod generate;
mod inheritance;
mod kcl;
mod key;
mod materialize;
mod openapi;
mod read_tables;
mod sql;
mod sql_analysis;
mod sql_quote;

mod history;

pub mod migrations;

#[cfg(test)]
#[path = "../tests/internal/connection_declarations.rs"]
mod connection_declarations_tests;
#[cfg(test)]
#[path = "../tests/internal/manifest_authoring.rs"]
mod manifest_authoring_tests;
