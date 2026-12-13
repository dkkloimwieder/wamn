//! PostgreSQL verification of package migrations and statements.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, bail};
use postgres_protocol::escape::{escape_identifier, escape_literal};
use sqlx::{
    AssertSqlSafe, Column as _, Connection as _, Either, Executor as _, Row as _, SqlSafeStr as _,
    TypeInfo as _, migrate::Migrator,
};
use wamn_package::manifest::CONTROL_OWNED_RELATION_TABLES;
use wamn_schema::ir::CatalogIr;

use crate::catalog::{PLATFORM_REFERENCE_TABLES, read_catalog_excluding_relations};
use crate::describe::{DescribedColumn, DescribedStatement};
use crate::generate::AuthoredSql;
use wamn_postgres::package_migrations::migrator;
use wamn_postgres::record_history_sql;
use wamn_postgres::{connect, database_configuration, identity, pool};

const RECORD_HISTORY_APP_GRANTS_SQL: &str =
    include_str!("../../../deploy/sql/record-history-app-grants.sql");

/// One resolved migration source.
#[derive(Debug)]
pub(crate) struct Migration {
    pub version: i64,
    pub up: bool,
    pub sql: String,
}

/// An isolated database on the verification server.
pub(crate) struct VerificationDatabase {
    pub name: String,
    pub url: String,
}

impl fmt::Debug for VerificationDatabase {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VerificationDatabase")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A history table and the SQL that creates it.
#[derive(Debug)]
pub(crate) struct HistoryTable<'a> {
    pub schema: &'a str,
    pub table: &'a str,
    pub sql: String,
}

pub(crate) async fn migration_directory(path: &Path) -> Result<Vec<Migration>> {
    Ok(migration_records(Migrator::new(path).await?))
}

pub(crate) async fn package_migrations(root: &Path) -> Result<Vec<Migration>> {
    Ok(migration_records(migrator(root).await?))
}

pub(crate) async fn server_version(url: &str) -> Result<u32> {
    let mut connection = connect(url).await?;
    let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::integer")
        .fetch_one(&mut connection)
        .await?;
    Ok(u32::try_from(version)?)
}

pub(crate) async fn create_verification_database(server_url: &str) -> Result<VerificationDatabase> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("read the clock")?
        .as_nanos();
    let name = format!(
        "wamn_build_{}_{nanos}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let url = database_configuration(server_url, &name).await?;
    execute_on_server(
        server_url,
        &format!("CREATE DATABASE {}", escape_identifier(&name)),
    )
    .await
    .context("create the verification database")?;
    Ok(VerificationDatabase { name, url })
}

pub(crate) async fn drop_verification_database(server_url: &str, name: &str) -> Result<()> {
    execute_on_server(
        server_url,
        &format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            escape_identifier(name)
        ),
    )
    .await
    .with_context(|| format!("drop the verification database {name}"))
}
fn verification_migration_table(index: usize) -> String {
    format!("_sqlx_verification_{index}")
}

/// Apply package and history migrations in an isolated verification database.
pub(crate) async fn migrate(
    database_url: &str,
    schemas: &[String],
    directories: &[&Path],
    history: &[HistoryTable<'_>],
) -> Result<()> {
    let client = pool(database_url, 4)
        .await
        .context("connect to the verification database")?;
    let result = async {
        if !schemas.is_empty() {
            let quoted = schemas
                .iter()
                .map(|schema| escape_identifier(schema))
                .collect::<Vec<_>>();
            let mut sql = String::new();
            for schema in &quoted {
                writeln!(sql, "CREATE SCHEMA {schema};").expect("writing to a String cannot fail");
            }
            write!(
                sql,
                "ALTER DATABASE {} SET search_path TO {}, public",
                escape_identifier(&identity(database_url).await?.1),
                quoted.join(", ")
            )
            .expect("writing to a String cannot fail");
            sqlx::raw_sql(AssertSqlSafe(sql).into_sql_str())
                .execute(&client)
                .await
                .context("create the package schemas")?;
        }
        // Public platform identity keys support application foreign keys.
        // These verification relations contain no system database or registry data.
        let mut sql = String::from("CREATE SCHEMA IF NOT EXISTS platform;");
        for table in PLATFORM_REFERENCE_TABLES {
            let table = escape_identifier(table);
            writeln!(
                sql,
                "CREATE TABLE IF NOT EXISTS platform.{table} (id uuid PRIMARY KEY);"
            )
            .expect("writing to a String cannot fail");
        }
        sqlx::raw_sql(AssertSqlSafe(sql).into_sql_str())
            .execute(&client)
            .await
            .context("create platform references for package verification")?;
        // Platform helpers precede generated SQL in every verification database.
        install_history_helpers(&client).await?;
        register_verification_principal(&client).await?;
        sqlx::raw_sql(include_str!(
            "../../../deploy/sql/project-number-rendering.sql"
        ))
        .execute(&client)
        .await
        .context("install project numbering functions")?;
        for (index, directory) in directories.iter().enumerate() {
            let mut migrator = migrator(directory).await?;
            migrator.dangerous_set_table_name(verification_migration_table(index));
            let mut connection = connect(database_url).await?;
            migrator
                .run_direct(None, &mut connection, false)
                .await
                .context("migrate the verification database")?;
        }
        create_history_tables(&client, history).await
    }
    .await;
    client.close().await;
    result
}

pub(crate) async fn describe_statements(
    database_url: &str,
    corpus: &[AuthoredSql<'_>],
) -> Result<BTreeMap<String, DescribedStatement>> {
    let mut connection = connect(database_url)
        .await
        .context("connect to the verification database to describe statements")?;
    // Package apply creates these maps outside application migrations.
    // Keep their descriptions local to this connection and out of the catalog.
    sqlx::raw_sql(
        "CREATE TEMP TABLE wamn_entity (
            relation_oid oid PRIMARY KEY, package_id text NOT NULL,
            entity_id text NOT NULL, table_name text NOT NULL);
         CREATE TEMP TABLE wamn_cdc_exclusion (
            relation_oid oid PRIMARY KEY, package_id text NOT NULL,
            relation_id text NOT NULL, table_name text NOT NULL);",
    )
    .execute(&mut connection)
    .await
    .context("prepare control tables for statement descriptions")?;
    let views: Vec<sqlx::postgres::types::Oid> = sqlx::query_scalar(
        AssertSqlSafe(
            "SELECT c.oid FROM pg_catalog.pg_class c \
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
            JOIN pg_catalog.pg_views v ON v.schemaname = n.nspname AND v.viewname = c.relname"
                .to_owned(),
        )
        .into_sql_str(),
    )
    .fetch_all(&mut connection)
    .await
    .context("read view identities for statement descriptions")?;
    let mut described = BTreeMap::new();
    for source in corpus {
        let (path, bytes) = (source.path(), source.bytes());
        let sql =
            std::str::from_utf8(bytes).with_context(|| format!("statement {path} is not UTF-8"))?;
        let describe = (&mut connection)
            .describe(AssertSqlSafe(sql.to_owned()).into_sql_str())
            .await
            .with_context(|| format!("describe statement {path}"))?;
        let parameters = match describe.parameters {
            Some(Either::Left(types)) => types.iter().map(|ty| ty.name().to_owned()).collect(),
            Some(Either::Right(_)) | None => {
                bail!("describe of statement {path} gave no parameter types")
            }
        };
        let columns = describe
            .columns
            .iter()
            .zip(describe.nullable.iter())
            .map(|(column, nullable)| DescribedColumn {
                name: column.name().to_owned(),
                type_name: column.type_info().name().to_owned(),
                nullable: *nullable,
                view_column: column.relation_id().is_some_and(|id| views.contains(&id)),
            })
            .collect();
        described.insert(
            path.to_owned(),
            DescribedStatement {
                parameters,
                columns,
            },
        );
    }
    connection
        .close()
        .await
        .context("close the describe connection")?;
    Ok(described)
}

pub(crate) async fn read_catalog(
    database_url: &str,
    schemas: &[&str],
    selected: &[String],
) -> Result<CatalogIr> {
    let client = pool(database_url, 4)
        .await
        .context("connect to the migrated database")?;
    let unselected = sqlx::query(
        "SELECT n.nspname::text, c.relname::text FROM pg_catalog.pg_class c
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = ANY($1::text[]) AND c.relname <> ALL($2::text[])
         AND c.relkind IN ('r', 'v')",
    )
    .bind(schemas)
    .bind(selected)
    .fetch_all(&client)
    .await
    .context("select the package's catalog relations")?;
    let unselected = unselected
        .iter()
        .map(|row| Ok((row.try_get::<String, _>(0)?, row.try_get::<String, _>(1)?)))
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    let excluded_relations = schemas
        .iter()
        .flat_map(|schema| {
            CONTROL_OWNED_RELATION_TABLES
                .iter()
                .map(move |table| (*schema, *table))
        })
        .chain(
            unselected
                .iter()
                .map(|(schema, table)| (schema.as_str(), table.as_str())),
        )
        .collect::<Vec<_>>();
    let result = read_catalog_excluding_relations(&client, schemas, &excluded_relations)
        .await
        .context("introspect package schemas");
    client.close().await;
    result
}

fn migration_records(migrator: Migrator) -> Vec<Migration> {
    migrator
        .migrations
        .into_owned()
        .into_iter()
        .map(|migration| Migration {
            version: migration.version,
            up: migration.migration_type.is_up_migration(),
            sql: migration.sql.as_str().to_owned(),
        })
        .collect()
}

async fn install_history_helpers(client: &sqlx::PgPool) -> Result<()> {
    sqlx::raw_sql(
        AssertSqlSafe(format!(
            "DO $application_role$ BEGIN \
               IF NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = {literal}) THEN \
                 CREATE ROLE {role} NOLOGIN; \
               END IF; \
             EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; \
             END $application_role$",
            literal = escape_literal(wamn_role::APP_ROLE),
            role = escape_identifier(wamn_role::APP_ROLE),
        ))
        .into_sql_str(),
    )
    .execute(client)
    .await
    .context("create the application role")?;
    sqlx::raw_sql(AssertSqlSafe(record_history_sql()))
        .execute(client)
        .await
        .context("apply record-history.sql")?;
    sqlx::raw_sql(RECORD_HISTORY_APP_GRANTS_SQL)
        .execute(client)
        .await
        .context("apply record-history-app-grants.sql")?;
    Ok(())
}

async fn create_history_tables(client: &sqlx::PgPool, history: &[HistoryTable<'_>]) -> Result<()> {
    for model in history {
        let exists: bool = sqlx::query_scalar(
            "SELECT to_regclass(format('%I.%I', $1::text, $2::text)) IS NOT NULL",
        )
        .bind(model.schema)
        .bind(model.table)
        .fetch_one(client)
        .await?;
        if !exists {
            continue;
        }
        sqlx::raw_sql(AssertSqlSafe(model.sql.as_str()).into_sql_str())
            .execute(client)
            .await
            .with_context(|| format!("create history table of {}.{}", model.schema, model.table))?;
    }
    Ok(())
}

async fn register_verification_principal(client: &sqlx::PgPool) -> Result<()> {
    let component = wamn_identity_protocol::PlatformComponent::ApplyPackage;
    sqlx::query(
        "WITH resolved AS (SELECT wamn_authority.platform_principal($1) AS id),
         principal AS (INSERT INTO platform.\"user\" (id) SELECT id FROM resolved ON CONFLICT (id) DO NOTHING)
         INSERT INTO platform.login_principal (login, principal_id) SELECT current_user, id FROM resolved
         ON CONFLICT (login) DO UPDATE SET principal_id = EXCLUDED.principal_id",
    )
    .bind(component.principal_name())
    .execute(client)
    .await?;
    Ok(())
}

async fn execute_on_server(server_url: &str, sql: &str) -> Result<()> {
    let client = pool(server_url, 4)
        .await
        .context("connect to the PostgreSQL server")?;
    let result = sqlx::raw_sql(AssertSqlSafe((sql).to_owned()).into_sql_str())
        .execute(&client)
        .await;
    client.close().await;
    result.map(|_| ()).with_context(|| format!("execute {sql}"))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[tokio::test]
    #[ignore = "requires: docker"]
    async fn verification_migration_can_write_under_its_principal() {
        let server = wamn_test_infrastructure::containers::start_postgres()
            .await
            .unwrap();
        let database = server.create_database("tests").await.unwrap();
        let root = std::env::temp_dir().join(format!("wamn-file-reference-{}", std::process::id()));
        fs::create_dir_all(root.join("migrations")).unwrap();
        fs::write(
            root.join("migrations/0001_initial.sql"),
            "CREATE TABLE files_fixture.attachment (
                 id uuid CONSTRAINT attachment_id_pkey PRIMARY KEY DEFAULT uuidv7(),
                 file_id uuid CONSTRAINT attachment_file_id_fkey REFERENCES platform.file(id),
                 created_by uuid NOT NULL CONSTRAINT attachment_created_by_fkey
                     REFERENCES platform.\"user\" (id) ON DELETE RESTRICT,
                 created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP
             );
             INSERT INTO files_fixture.attachment (created_by)
             VALUES (wamn_authority.current_principal_id());",
        )
        .unwrap();
        let result = migrate(database.as_str(), &["files_fixture".into()], &[&root], &[]).await;
        fs::remove_dir_all(root).unwrap();
        result.expect("the verification database supplies the actor row for the package write");
        let client = pool(database.as_str(), 4).await.unwrap();
        let error = sqlx::raw_sql("UPDATE files_fixture.attachment SET file_id = uuidv7()")
            .execute(&client)
            .await
            .unwrap_err();
        assert_eq!(
            error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref(),
            Some("23503")
        );
        client.close().await;
    }
}

#[cfg(test)]
#[path = "../tests/internal/changes_live.rs"]
mod changes_live;

#[cfg(test)]
#[path = "../tests/internal/inventory_live.rs"]
mod inventory_live;

#[cfg(test)]
#[path = "../tests/internal/tracker_live.rs"]
mod tracker_live;
