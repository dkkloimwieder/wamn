//! CDC role, publication, capture position, and relation-map statements.

use anyhow::Context as _;
use postgres_protocol::escape::{escape_identifier, escape_literal};
use sqlx::Row as _;
use std::fmt::Write as _;
use wamn_package::manifest::{CDC_EXCLUSION_TABLE, ENTITY_TABLE};

/// Create a permanent `pgoutput` slot if it is absent.
/// Run the SQL function on a connection to the project environment database.
/// The function enables failover and disables two-phase decoding on the new
/// slot. Capture retains WAL from slot creation, up to the cluster's
/// `max_slot_wal_keep_size`.
pub fn create_failover_capture_sql(name: &str) -> String {
    format!(
        "DO $$ BEGIN \
           IF NOT EXISTS (SELECT FROM pg_replication_slots WHERE slot_name = {name_lit}) THEN \
             PERFORM pg_create_logical_replication_slot({name_lit}, 'pgoutput', false, false, true); \
           END IF; \
         END $$;",
        name_lit = escape_literal(name),
    )
}

/// Grant the replication role its read surface: `CONNECT` on the project-env
/// database, `USAGE` on the app data schema, and `SELECT` on exactly the two
/// decode-time relation classification maps: [`ensure_entity_map_sql`] and
/// [`ensure_cdc_exclusion_map_sql`].
///
/// The reader gets change records from WAL and uses the maps to classify them.
/// Apply these grants in the project database after creating the schema and both maps.
pub fn grant_replication_access_sql(database: &str, role: &str, schema: &str) -> String {
    let role = escape_identifier(role);
    format!(
        "GRANT CONNECT ON DATABASE {db} TO {role}; \
         GRANT USAGE ON SCHEMA {schema} TO {role}; \
         GRANT SELECT ON {schema}.{ENTITY_TABLE} TO {role}; \
         GRANT SELECT ON {schema}.{CDC_EXCLUSION_TABLE} TO {role};",
        db = escape_identifier(database),
        schema = escape_identifier(schema),
    )
}

/// The reader uses this map for excluded models, history and internal tables.
/// OID keys preserve the disposition for WAL written before a rename or
/// replacement, so rows are never deleted.
/// The schema owner owns the map, including when an administrator creates it.
pub fn ensure_cdc_exclusion_map_sql(schema: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {schema}.{CDC_EXCLUSION_TABLE} ( \
           relation_oid oid PRIMARY KEY, \
           package_id text NOT NULL, \
           relation_id text NOT NULL, \
           table_name text NOT NULL); \
         DO $map_owner$ BEGIN \
           EXECUTE format('ALTER TABLE %I.{CDC_EXCLUSION_TABLE} OWNER TO %I', {schema_lit}, \
             (SELECT pg_get_userbyid(nspowner) FROM pg_namespace WHERE nspname = {schema_lit})); \
         END $map_owner$;",
        schema = escape_identifier(schema),
        schema_lit = escape_literal(schema),
    )
}

/// Upsert one explicit CDC exclusion without permitting an OID to be rebound
/// to another package-local relation identity.
pub fn upsert_cdc_exclusion_map_sql(schema: &str) -> String {
    format!(
        "INSERT INTO {schema}.{CDC_EXCLUSION_TABLE} AS current \
               (relation_oid, package_id, relation_id, table_name) \
         SELECT c.oid, $1, $2, $3::text FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = {schema_lit} AND c.relname = $3::text AND c.relkind = 'r' \
         ON CONFLICT (relation_oid) DO UPDATE \
           SET table_name = EXCLUDED.table_name \
         WHERE current.package_id = EXCLUDED.package_id \
           AND current.relation_id = EXCLUDED.relation_id",
        schema = escape_identifier(schema),
        schema_lit = escape_literal(schema),
    )
}

/// Map each captured relation OID to its stable package-local entity identity.
/// The OID survives a table rename, so the reader can resolve events from
/// before the rename. `apply-package` updates the map in the same transaction
/// as the schema change and retains entries for dropped entities so the reader
/// can decode pending WAL. The map holds metadata and has no row policies.
/// The schema owner owns the map, including when an administrator creates it.
/// The host reads the map to admit Data change runs.
pub fn ensure_entity_map_sql(schema: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {schema}.{ENTITY_TABLE} ( \
           relation_oid oid PRIMARY KEY, \
           package_id text NOT NULL, \
           entity_id text NOT NULL, \
           table_name text NOT NULL); \
         DO $map_owner$ BEGIN \
           EXECUTE format('ALTER TABLE %I.{ENTITY_TABLE} OWNER TO %I', {schema_lit}, \
             (SELECT pg_get_userbyid(nspowner) FROM pg_namespace WHERE nspname = {schema_lit})); \
         END $map_owner$; \
         GRANT SELECT ON {schema}.{ENTITY_TABLE} TO {role};",
        schema = escape_identifier(schema),
        schema_lit = escape_literal(schema),
        role = escape_identifier(wamn_role::PLATFORM_ROLE),
    )
}

/// Upsert one entity's map row, resolving the table's CURRENT `pg_class` OID
/// server-side — run in the SAME transaction as the DDL that created/renamed
/// the table, so the row is atomic with the physical state. `$1` = package id,
/// `$2` = entity id, `$3` = physical table name. A table that does not exist
/// (a manifest model whose migration was never applied) upserts nothing — the
/// SELECT is empty. An existing OID may update its informational table name
/// only when its package/entity identity is unchanged; it is never rebound.
pub fn upsert_entity_map_sql(schema: &str) -> String {
    format!(
        "INSERT INTO {schema}.{ENTITY_TABLE} AS mapped \
               (relation_oid, package_id, entity_id, table_name) \
         SELECT c.oid, $1, $2, $3::text FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = {schema_lit} AND c.relname = $3::text AND c.relkind = 'r' \
         ON CONFLICT (relation_oid) DO UPDATE \
           SET table_name = EXCLUDED.table_name \
         WHERE mapped.package_id = EXCLUDED.package_id \
           AND mapped.entity_id = EXCLUDED.entity_id",
        schema = escape_identifier(schema),
        schema_lit = escape_literal(schema),
    )
}

/// Drop the capture position if it exists (teardown / condition only — dropping a
/// live capture position severs the reader and releases the pinned WAL). Run connected to
/// the project's database.
pub fn drop_capture_sql(name: &str) -> String {
    format!(
        "DO $$ BEGIN \
           IF EXISTS (SELECT FROM pg_replication_slots WHERE slot_name = {name_lit}) THEN \
             PERFORM pg_drop_replication_slot({name_lit}); \
           END IF; \
         END $$;",
        name_lit = escape_literal(name),
    )
}

pub(crate) async fn publication_exists(
    project: &mut sqlx::PgConnection,
    name: &str,
) -> anyhow::Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_publication WHERE pubname = $1)")
            .bind(name)
            .fetch_one(project)
            .await?,
    )
}

/// The capture login owns the publication so package migrations cannot alter it.
pub(crate) async fn ensure_publication(
    owner: &mut sqlx::PgConnection,
    capture: &mut sqlx::PgConnection,
    database: &str,
    name: &str,
) -> anyhow::Result<()> {
    let database = escape_identifier(database);
    let role = escape_identifier(wamn_role::CDC_LOGIN);
    let create = if publication_exists(capture, name).await? {
        Ok(())
    } else {
        sqlx::QueryBuilder::new("GRANT CREATE ON DATABASE ")
            .push(&database)
            .push(" TO ")
            .push(&role)
            .build()
            .execute(&mut *owner)
            .await?;
        sqlx::QueryBuilder::new("CREATE PUBLICATION ")
            .push(escape_identifier(name))
            .push(" WITH (publish = ")
            .push(escape_literal(wamn_event::reader::CDC_PUBLISH))
            .push(")")
            .build()
            .execute(capture)
            .await
            .map(drop)
    };
    // Also revoke on retry after an interruption between creation and revocation.
    sqlx::QueryBuilder::new("REVOKE CREATE ON DATABASE ")
        .push(database)
        .push(" FROM ")
        .push(role)
        .build()
        .execute(owner)
        .await?;
    create.context("create the project publication")
}

/// CloudNativePG retains the publication when the chart omits its last table.
pub(crate) async fn apply_empty_publication(
    owner: &mut sqlx::PgConnection,
    capture: &mut sqlx::PgConnection,
    database: &str,
    name: &str,
) -> anyhow::Result<()> {
    ensure_publication(owner, capture, database, name).await?;
    let members: Option<String> = sqlx::query_scalar(
        "SELECT string_agg(format('ONLY %I.%I', n.nspname, c.relname), ', ' ORDER BY c.oid)
         FROM pg_publication_rel r
         JOIN pg_publication p ON p.oid = r.prpubid
         JOIN pg_class c ON c.oid = r.prrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE p.pubname = $1",
    )
    .bind(name)
    .fetch_one(&mut *capture)
    .await?;
    if let Some(members) = members {
        sqlx::QueryBuilder::new("ALTER PUBLICATION ")
            .push(escape_identifier(name))
            .push(" DROP TABLE ")
            .push(members)
            .build()
            .execute(capture)
            .await
            .context("remove retained publication members")?;
    }
    Ok(())
}

/// Prepare the publication, maps and grants before creating the capture position.
pub async fn apply_cdc_sql(
    admin_database_url: &str,
    capture_database_url: &str,
    schemas: &[wamn_package::canonical_name::CanonicalName],
    cdc_name: &str,
    database: &str,
    tables: &[wamn_package::package_schema::PublicationTable],
) -> anyhow::Result<()> {
    let mut client = wamn_postgres::connect(admin_database_url).await?;
    let connected: String = sqlx::query("SELECT current_database()")
        .fetch_one(&mut client)
        .await?
        .get(0);
    anyhow::ensure!(
        connected == database,
        "CDC SQL targets a different database"
    );
    let login = wamn_role::CDC_LOGIN.parse()?;
    wamn_postgres::connection_readiness::wait_role(&mut client, &login).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(cdc_schema_sql_bundle(
        schemas, database,
    )))
    .execute(&mut client)
    .await
    .map(drop)
    .context("restore CDC maps and grants")?;
    let mut capture = wamn_postgres::connect(capture_database_url).await?;
    if tables.is_empty() {
        apply_empty_publication(&mut client, &mut capture, database, cdc_name).await?;
    }
    drop(client);
    crate::env_sql_effects::wait_publication(admin_database_url, cdc_name, tables).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        crate::capture_sql::create_failover_capture_sql(cdc_name),
    ))
    .execute(&mut capture)
    .await
    .map(drop)
    .context("restore the capture slot")
}

/// The capture maps and grants of each model schema, or the database grant alone.
pub(crate) fn cdc_schema_sql_bundle(
    schemas: &[wamn_package::canonical_name::CanonicalName],
    db_name: &str,
) -> String {
    let mut bundle = String::new();
    if schemas.is_empty() {
        writeln!(
            bundle,
            "\nGRANT CONNECT ON DATABASE {} TO {};",
            postgres_protocol::escape::escape_identifier(db_name),
            postgres_protocol::escape::escape_identifier(wamn_role::CDC_LOGIN)
        )
        .expect("write the empty capture grant");
    }
    for schema in schemas {
        writeln!(
            bundle,
            "\n{entity_map};\n{exclusion_map};\n{grants}",
            entity_map = ensure_entity_map_sql(schema.as_str()),
            exclusion_map = ensure_cdc_exclusion_map_sql(schema.as_str()),
            grants = grant_replication_access_sql(db_name, wamn_role::CDC_LOGIN, schema.as_str()),
        )
        .expect("write CDC SQL into a string");
    }
    bundle
}

pub(crate) async fn event_function_exists(db: &mut sqlx::PgConnection) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT to_regprocedure('wamn_authority.event_transaction()') IS NOT NULL",
    )
    .fetch_one(db)
    .await?)
}

pub(crate) async fn install_event_triggers(
    db: &mut sqlx::PgConnection,
    tables: &[wamn_package::package_schema::PublicationTable],
) -> anyhow::Result<()> {
    anyhow::ensure!(
        event_function_exists(db).await?,
        "missing event transaction migration, refresh the environment first"
    );
    // An unchanged deploy only reads the catalog, regardless of the number of tables.
    let missing: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I', t.schema, t.name)
         FROM jsonb_to_recordset($1) AS t(schema text, name text)
         WHERE NOT EXISTS (
             SELECT FROM pg_trigger
             WHERE tgrelid=format('%I.%I', t.schema, t.name)::regclass
               AND tgname='wamn_event_transaction'
               AND tgfoid='wamn_authority.event_transaction()'::regprocedure
         )",
    )
    .bind(sqlx::types::Json(tables))
    .fetch_all(&mut *db)
    .await?;
    for relation in missing {
        change_event_trigger(db, &relation, true).await?;
    }
    Ok(())
}

pub(crate) async fn remove_unpublished_triggers(
    db: &mut sqlx::PgConnection,
    publication: &str,
) -> anyhow::Result<()> {
    let relations: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I', n.nspname, c.relname)
         FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid
         JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE t.tgname='wamn_event_transaction'
           AND t.tgfoid=to_regprocedure('wamn_authority.event_transaction()')
           AND NOT EXISTS (SELECT FROM pg_publication_rel r JOIN pg_publication p ON p.oid=r.prpubid
                           WHERE p.pubname=$1 AND r.prrelid=c.oid)",
    )
    .bind(publication)
    .fetch_all(&mut *db)
    .await?;
    for relation in relations {
        change_event_trigger(db, &relation, false).await?;
    }
    Ok(())
}

async fn has_event_trigger(db: &mut sqlx::PgConnection, relation: &str) -> anyhow::Result<bool> {
    let matches: Option<bool> = sqlx::query_scalar(
        "SELECT tgfoid='wamn_authority.event_transaction()'::regprocedure
         FROM pg_trigger WHERE tgrelid=$1::regclass AND tgname='wamn_event_transaction'",
    )
    .bind(relation)
    .fetch_optional(db)
    .await?;
    anyhow::ensure!(
        matches != Some(false),
        "wamn_event_transaction on {relation} calls another function"
    );
    Ok(matches.is_some())
}

// Release each table before waiting for the next. Recheck ownership under the DDL lock.
async fn change_event_trigger(
    db: &mut sqlx::PgConnection,
    relation: &str,
    install: bool,
) -> anyhow::Result<()> {
    use sqlx::Connection as _;
    let mut tx = db.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    let change = async {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "LOCK TABLE ONLY {relation} IN SHARE ROW EXCLUSIVE MODE"
        )))
        .execute(&mut *tx)
        .await?;
        if has_event_trigger(&mut tx, relation).await? != install {
            let sql = if install {
                format!("CREATE TRIGGER wamn_event_transaction BEFORE INSERT OR UPDATE OR DELETE ON {relation}
                         FOR EACH STATEMENT WHEN (pg_catalog.current_setting('wamn.transaction_sent', true) IS DISTINCT FROM '1')
                         EXECUTE FUNCTION wamn_authority.event_transaction()")
            } else {
                format!("DROP TRIGGER wamn_event_transaction ON {relation}")
            };
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if change
        .as_ref()
        .err()
        .and_then(|e| e.downcast_ref::<sqlx::Error>())
        .and_then(sqlx::Error::as_database_error)
        .is_some_and(|e| e.code().as_deref() == Some("55P03"))
    {
        anyhow::bail!(
            "lock timeout changing the event trigger on {relation}, run the deploy again"
        );
    }
    change
}
