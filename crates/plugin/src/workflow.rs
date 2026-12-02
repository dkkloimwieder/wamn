//! PostgreSQL storage for workflow definitions and version changes.

pub mod admission;

use serde_json::Value;
use sqlx::{PgConnection, Row as _, postgres::PgRow};
use wamn_app::app_config::AppConfig;
use wamn_digest::Digest;
use wamn_identity_protocol::PrincipalId;
use wamn_package::canonical_name::CanonicalName;
use wamn_workflow_graph::{GraphTrigger, WorkflowGraph};

/// The entry trigger stored with a workflow version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowTrigger {
    Request,
    Schedule,
    DataChange,
}

impl WorkflowTrigger {
    pub(crate) const fn as_sql(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Schedule => "schedule",
            Self::DataChange => "data_change",
        }
    }
}

fn decode_trigger(row: &PgRow) -> Result<WorkflowTrigger, sqlx::Error> {
    let value = row.try_get::<&str, _>("trigger")?;
    [
        WorkflowTrigger::Request,
        WorkflowTrigger::Schedule,
        WorkflowTrigger::DataChange,
    ]
    .into_iter()
    .find(|trigger| trigger.as_sql() == value)
    .ok_or_else(|| sqlx::Error::ColumnDecode {
        index: "trigger".into(),
        source: format!("unknown workflow trigger {value:?}").into(),
    })
}

/// Take the transaction lock used when authoring a new version.
pub async fn try_author_lock(
    connection: &mut PgConnection,
    app: &AppConfig,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(wamn_postgres::ENV_TRANSACTION_LOCK_SQL)
        .bind(app.org.as_str())
        .bind(app.env.as_str())
        .fetch_one(connection)
        .await
}

/// Store a validated graph and derive the index columns from its entry.
/// Returns the graph hash if a new version was stored.
pub async fn insert_version(
    connection: &mut PgConnection,
    app: &AppConfig,
    graph: &WorkflowGraph,
    version: i32,
    entry: &GraphTrigger,
    role: Option<&str>,
    principal: &PrincipalId,
) -> Result<Option<Digest>, sqlx::Error> {
    let mut path = None;
    let mut schedule = None;
    let mut source_package = None;
    let mut source_entity = None;
    let mut source_ops = None;
    let mut source_condition = None;
    let trigger = match entry {
        GraphTrigger::Request { path: request_path } => {
            path = Some(request_path);
            WorkflowTrigger::Request
        }
        GraphTrigger::Schedule { cron } => {
            schedule = Some(cron);
            WorkflowTrigger::Schedule
        }
        GraphTrigger::DataChange {
            package,
            entity,
            ops,
            condition,
        } => {
            source_package = Some(package.as_str());
            source_entity = Some(entity.as_str());
            source_ops = Some(ops.iter().map(|op| op.as_str()).collect::<Vec<_>>());
            source_condition = condition.as_deref();
            WorkflowTrigger::DataChange
        }
    };
    let hash = graph.graph_hash();
    let inserted = sqlx::query(
        "INSERT INTO catalog.workflow
          (env, app, workflow_id, version, graph_json, graph_hash,
           trigger, path, schedule, source_package, entity, ops, condition,
           execution_type, execution_role, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)
         ON CONFLICT (env, app, workflow_id, version) DO NOTHING",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(graph.graph_id.as_str())
    .bind(version)
    .bind(sqlx::types::Json(graph))
    .bind(hash.to_string())
    .bind(trigger.as_sql())
    .bind(path)
    .bind(schedule)
    .bind(source_package)
    .bind(source_entity)
    .bind(source_ops)
    .bind(source_condition)
    .bind(if role.is_some() { "role" } else { "invoker" })
    .bind(role)
    .bind(uuid::Uuid::from(*principal))
    .execute(connection)
    .await?
    .rows_affected();
    Ok((inserted != 0).then_some(hash))
}

/// Check whether another enabled workflow uses the same request path.
pub async fn path_taken(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
    path: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM catalog.workflow
           WHERE env = $1 AND app = $2 AND enabled
             AND path = $3 AND workflow_id <> $4)",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(path)
    .bind(id.as_str())
    .fetch_one(connection)
    .await
}

/// A stored version, decoded in the order used when enabling it.
#[derive(Debug)]
pub struct WorkflowVersion(PgRow);

impl WorkflowVersion {
    /// Read the stored graph.
    pub fn graph(&self) -> Result<Value, sqlx::Error> {
        self.0.try_get("graph_json")
    }

    /// Read the stored graph identity.
    pub fn hash(&self) -> Result<Digest, sqlx::Error> {
        graph_hash(&self.0)
    }

    /// Read the configured execution role.
    pub fn role(&self) -> Result<Option<&str>, sqlx::Error> {
        self.0.try_get("execution_role")
    }

    /// Whether this version is enabled.
    pub fn enabled(&self) -> Result<bool, sqlx::Error> {
        self.0.try_get("enabled")
    }
}

fn graph_hash(row: &PgRow) -> Result<Digest, sqlx::Error> {
    row.try_get::<&str, _>("graph_hash")?
        .parse()
        .map_err(|source| sqlx::Error::ColumnDecode {
            index: "graph_hash".into(),
            source: Box::new(source),
        })
}

/// Load the exact version selected for a lifecycle change.
pub async fn load_version(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
    version: i32,
) -> Result<Option<WorkflowVersion>, sqlx::Error> {
    sqlx::query(
        "SELECT graph_json, graph_hash, execution_role, enabled FROM catalog.workflow
          WHERE env = $1 AND app = $2 AND workflow_id = $3 AND version = $4",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(id.as_str())
    .bind(version)
    .fetch_optional(connection)
    .await
    .map(|row| row.map(WorkflowVersion))
}

/// Whether a prior data-change version could still have a broker consumer.
pub async fn previously_had_consumer(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM catalog.workflow
                  WHERE env = $1 AND app = $2 AND workflow_id = $3
                    AND trigger = $4 AND enable_lsn IS NOT NULL)",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(id.as_str())
    .bind(WorkflowTrigger::DataChange.as_sql())
    .fetch_one(connection)
    .await
}

/// Enable a version and return the number of any previously enabled version.
pub async fn enable_version(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
    version: i32,
) -> Result<Option<i32>, sqlx::Error> {
    let lsn: String = sqlx::query_scalar("SELECT pg_current_wal_lsn()::text")
        .fetch_one(&mut *connection)
        .await?;
    let previous = sqlx::query_scalar(
        "UPDATE catalog.workflow SET enabled = false
          WHERE env = $1 AND app = $2 AND workflow_id = $3 AND enabled
          RETURNING version",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(id.as_str())
    .fetch_optional(&mut *connection)
    .await?;
    sqlx::query(
        "UPDATE catalog.workflow SET enabled = true, enable_lsn = $5::pg_lsn
          WHERE env = $1 AND app = $2 AND workflow_id = $3 AND version = $4",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(id.as_str())
    .bind(version)
    .bind(lsn)
    .execute(connection)
    .await?;
    Ok(previous)
}

/// Disable the failed version and restore a distinct predecessor at its original log position.
pub async fn undo_enable(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
    version: i32,
    previous: Option<i32>,
) -> Result<(), sqlx::Error> {
    disable_version(connection, app, id, version).await?;
    let Some(previous) = previous.filter(|previous| *previous != version) else {
        return Ok(());
    };
    sqlx::query(
        "UPDATE catalog.workflow SET enabled = true
          WHERE env = $1 AND app = $2 AND workflow_id = $3 AND version = $4",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(id.as_str())
    .bind(previous)
    .execute(connection)
    .await?;
    Ok(())
}

/// Read the trigger of the selected version, if it exists.
pub async fn version_trigger(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
    version: i32,
) -> Result<Option<WorkflowTrigger>, sqlx::Error> {
    sqlx::query(
        "SELECT trigger FROM catalog.workflow
          WHERE env = $1 AND app = $2 AND workflow_id = $3 AND version = $4",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(id.as_str())
    .bind(version)
    .try_map(|row| decode_trigger(&row))
    .fetch_optional(connection)
    .await
}

/// Disable the selected version.
pub async fn disable_version(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
    version: i32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE catalog.workflow SET enabled = false
          WHERE env = $1 AND app = $2 AND workflow_id = $3 AND version = $4",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(id.as_str())
    .bind(version)
    .execute(connection)
    .await?;
    Ok(())
}

/// Whether another enabled data-change version owns the consumer.
pub async fn has_other_enabled_data_change(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
    version: i32,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM catalog.workflow
          WHERE env = $1 AND app = $2 AND workflow_id = $3
            AND enabled AND trigger = $4 AND version <> $5)",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(id.as_str())
    .bind(WorkflowTrigger::DataChange.as_sql())
    .bind(version)
    .fetch_one(connection)
    .await
}

/// Read the workflow rows displayed by the host's administration route.
pub async fn list(connection: &mut PgConnection, app: &AppConfig) -> Result<Value, sqlx::Error> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT (to_jsonb(w) - ARRAY['env', 'app'])
            || jsonb_build_object('environment', w.env, 'application', w.app)
          FROM catalog.workflow w WHERE env = $1 AND app = $2
          ORDER BY workflow_id, version",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .fetch_all(connection)
    .await?;
    Ok(Value::Array(rows))
}

/// Read ids for the enabled workflows that can receive a Request.
pub async fn request_workflow_ids(
    connection: &mut PgConnection,
    app: &AppConfig,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT workflow_id FROM catalog.workflow
          WHERE env = $1 AND app = $2 AND enabled AND trigger = $3",
    )
    .bind(app.env.as_str())
    .bind(app.app.as_str())
    .bind(WorkflowTrigger::Request.as_sql())
    .fetch_all(connection)
    .await
}
