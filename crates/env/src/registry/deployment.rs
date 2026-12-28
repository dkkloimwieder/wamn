use wamn_identity::identity::org::lock_org_memberships;
use wamn_registry::{Triple, instance_suffix::InstanceSuffix};

/// Values recorded when provisioning a project deployment.
#[derive(Debug)]
pub(crate) struct Registration<'a> {
    pub triple: &'a Triple,
    pub instance_suffix: &'a InstanceSuffix,
    pub prod: bool,
    pub disposable: bool,
    pub target_id: &'a str,
}

/// Read the stored instance suffix, if the project deployment is active.
pub async fn instance_suffix(
    connection: &mut sqlx::PgConnection,
    triple: &Triple,
) -> Result<Option<InstanceSuffix>, sqlx::Error> {
    let suffix = sqlx::query_scalar::<_, String>(
        "SELECT instance_suffix FROM registry.project_env WHERE org=$1 AND project=$2 AND env=$3 AND active",
    )
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .bind(triple.env.as_str())
    .fetch_optional(&mut *connection)
    .await?;
    suffix
        .map(|value| wamn_postgres::decode_text(value, 0))
        .transpose()
}

/// Read the environment flag independently of its project deployments.
pub async fn env_active(
    connection: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    env: &wamn_registry::EnvName,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar("SELECT active FROM registry.env WHERE org=$1 AND env=$2")
        .bind(org.as_str())
        .bind(env.as_str())
        .fetch_optional(connection)
        .await
}

/// Read the environment's provisioned Kubernetes namespace.
pub async fn namespace(
    connection: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    env: &wamn_registry::EnvName,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT namespace FROM registry.env WHERE org=$1 AND env=$2")
        .bind(org.as_str())
        .bind(env.as_str())
        .fetch_optional(connection)
        .await
}

/// Read the environment's host drain bound in seconds.
pub async fn drain_bound_seconds(
    connection: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    env: &wamn_registry::EnvName,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar("SELECT drain_bound_seconds FROM registry.env WHERE org=$1 AND env=$2")
        .bind(org.as_str())
        .bind(env.as_str())
        .fetch_one(&mut *connection)
        .await
}

/// Read the environment's applied host pods and guest pool size.
pub(crate) async fn host_capacity(
    connection: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    env: &wamn_registry::EnvName,
) -> Result<crate::platform_env::HostCapacity, sqlx::Error> {
    let (host_pods, guest_pool_size): (Option<i32>, Option<i32>) = sqlx::query_as(
        "SELECT host_pods, guest_pool_size FROM registry.env WHERE org=$1 AND env=$2",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .fetch_one(connection)
    .await?;
    let default = crate::platform_env::HostCapacity::default();
    Ok(crate::platform_env::HostCapacity {
        host_pods: host_pods.unwrap_or(default.host_pods),
        guest_pool_size: guest_pool_size.unwrap_or(default.guest_pool_size),
    })
}

/// Read whether the project deployment's environment permits a database reset.
pub async fn disposable(
    connection: &mut sqlx::PgConnection,
    triple: &Triple,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT disposable FROM registry.project_env p JOIN registry.env USING (org,env) WHERE org=$1 AND project=$2 AND env=$3 AND p.active")
        .bind(triple.org.as_str()).bind(triple.project.as_str()).bind(triple.env.as_str()).fetch_one(&mut *connection).await
}

/// Find a deployment target by name.
pub async fn target_id(
    connection: &mut sqlx::PgConnection,
    name: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT id::text FROM registry.target WHERE name = $1")
        .bind(name)
        .fetch_optional(&mut *connection)
        .await
}

/// Reserve a deployment in a provisioned env, retaining the database until data deletion.
pub(crate) async fn record(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    registration: &Registration<'_>,
) -> Result<InstanceSuffix, sqlx::Error> {
    let r = registration;
    // A deactivated deployment retains its admins for operation status and stored logs.
    sqlx::query(
        "WITH previous AS (
        SELECT active FROM registry.project_env WHERE org=$1 AND project=$2 AND env=$3 FOR UPDATE
    ) DELETE FROM identity.project_role WHERE org=$1 AND project=$2 AND env=$3
        AND EXISTS (SELECT FROM previous WHERE NOT active)",
    )
    .bind(r.triple.org.as_str())
    .bind(r.triple.project.as_str())
    .bind(r.triple.env.as_str())
    .execute(&mut **transaction)
    .await?;
    let suffix: String = sqlx::query_scalar(upsert_project_env_sql())
        .bind(r.triple.org.as_str())
        .bind(r.triple.project.as_str())
        .bind(r.triple.env.as_str())
        .bind(r.instance_suffix.as_str())
        .bind(r.disposable)
        .bind(r.target_id)
        .bind(r.prod)
        .fetch_one(&mut **transaction)
        .await?;
    wamn_postgres::decode_text(suffix, 0)
}

/// Forget the position before data deletion can remove it.
pub(crate) async fn clear_capture_registration(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    triple: &Triple,
) -> Result<(), sqlx::Error> {
    // The foreign key removes the associated capture gaps.
    sqlx::query("DELETE FROM registry.event_reader WHERE org=$1 AND project=$2 AND env=$3")
        .bind(triple.org.as_str())
        .bind(triple.project.as_str())
        .bind(triple.env.as_str())
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

/// Mark a torn-down deployment inactive and remove its memberships and app bindings.
pub async fn deactivate(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    triple: &Triple,
) -> anyhow::Result<()> {
    lock_org_memberships(transaction, &triple.org).await?;
    let updated = sqlx::query(
        "UPDATE registry.project_env SET active=false WHERE org=$1 AND project=$2 AND env=$3 AND active",
    )
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .bind(triple.env.as_str())
    .execute(&mut **transaction)
    .await?;
    if updated.rows_affected() != 0 {
        // Take a fresh snapshot after the update has excluded concurrent grants.
        sqlx::query(
            "DELETE FROM identity.project_env_membership WHERE org=$1 AND project=$2 AND env=$3",
        )
        .bind(triple.org.as_str())
        .bind(triple.project.as_str())
        .bind(triple.env.as_str())
        .execute(&mut **transaction)
        .await?;
        // A retired app binding must not prevent env apply from removing its integration pin.
        sqlx::query(
            "DELETE FROM registry.env_app_connection WHERE org=$1 AND project=$2 AND env=$3",
        )
        .bind(triple.org.as_str())
        .bind(triple.project.as_str())
        .bind(triple.env.as_str())
        .execute(&mut **transaction)
        .await?;
    }
    Ok(())
}

/// Update the environment and record its project database if the prod value agrees.
fn upsert_project_env_sql() -> &'static str {
    "WITH parent AS (UPDATE registry.env SET disposable=$5, target_id=$6::text::uuid \
       WHERE org=$1 AND env=$3 AND prod=$7 RETURNING org,env) \
     INSERT INTO registry.project_env AS deployment \
       (org,env,project,instance_suffix) \
       SELECT org,env,$2,$4 FROM parent \
       ON CONFLICT (org,env,project) DO UPDATE SET active=true, \
         instance_suffix=CASE WHEN deployment.active OR deployment.applied IS NOT NULL THEN deployment.instance_suffix ELSE EXCLUDED.instance_suffix END, \
         schema_mode=CASE WHEN deployment.active OR deployment.applied IS NOT NULL THEN deployment.schema_mode END \
       RETURNING instance_suffix"
}
