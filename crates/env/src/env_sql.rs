//! Registry statements for environment lifecycle operations.

/// Record the first CDC reader registration for the active deployment.
pub fn upsert_event_reader_sql() -> &'static str {
    "INSERT INTO registry.event_reader (org, project, env) \
     SELECT p.org, p.project, p.env \
     FROM registry.project_env p WHERE p.org = $1 AND p.project = $2 AND p.env = $3 AND p.active \
     ON CONFLICT (org, env, project) DO NOTHING"
}

/// Read the registration time during normal operation or restore.
pub(crate) fn select_event_reader_origin_sql() -> &'static str {
    "SELECT r.created_at \
     FROM registry.event_reader r JOIN registry.project_env p USING (org, env, project) \
     WHERE r.org = $1 AND r.project = $2 AND r.env = $3 \
       AND (p.active OR p.applied->>'restoring' IS NOT NULL)"
}

/// Record one capture gap before repair. Returns `created_at`.
pub fn insert_capture_gap_sql() -> &'static str {
    "INSERT INTO registry.capture_gap \
       (org, project, env, slot, start_lsn, start_at, reason) \
     VALUES ($1, $2, $3, $4, $5::text::pg_lsn, $6, $7) \
     RETURNING created_at"
}

/// Lock the newest gap for closing and report whether repair is complete.
pub fn lock_newest_capture_gap_sql() -> &'static str {
    "SELECT g.created_at, g.slot, g.resync_at, g.end_lsn IS NOT NULL \
     FROM registry.capture_gap g JOIN registry.project_env p USING (org, env, project) \
     WHERE g.org = $1 AND g.project = $2 AND g.env = $3 AND p.active \
     ORDER BY g.created_at DESC LIMIT 1 FOR UPDATE OF g"
}

/// Close one capture gap and return `resync_at`.
/// The parameters are `$1` org, `$2` project, `$3` env, and `$4` `created_at`.
pub fn close_capture_gap_sql() -> &'static str {
    "UPDATE registry.capture_gap SET resync_at = now() \
     WHERE org = $1 AND project = $2 AND env = $3 AND created_at = $4 \
     RETURNING resync_at"
}

/// Read the instance suffix and drain bound before project deactivation.
pub const PROJECT_ENV_DEACTIVATE_INPUTS: &str = "SELECT instance_suffix, drain_bound_seconds, p.active FROM registry.project_env p JOIN registry.env USING (org,env) \
              WHERE org = $1 AND project = $2 AND env = $3 AND (p.active OR ($4 AND p.applied IS NOT NULL))";
