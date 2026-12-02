//! Extensions for project databases.

/// PostgreSQL extensions that the platform installs in every project database.
///
/// The migration policy rejects `CREATE EXTENSION` in package migrations.
///
/// `btree_gist` lets a GiST exclusion constraint use equality on scalar columns.
///
/// `pg_stat_statements` reports call counts and statement times when the server preloads it.
pub const PLATFORM_EXTENSIONS: [&str; 2] = ["btree_gist", "pg_stat_statements"];
