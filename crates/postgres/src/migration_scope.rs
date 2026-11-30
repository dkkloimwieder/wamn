//! Restricted project migration credentials.

use anyhow::Context as _;

/// Select the project migration credential for a managed connection.
pub fn project_configuration(input: &str) -> anyhow::Result<String> {
    let input = crate::connection_options::configuration(input)?;
    if !input.trim_start().starts_with('{') {
        return Ok(input.into_owned());
    }
    let mut config: crate::database::ConnectionConfig = serde_json::from_str(&input)?;
    config.username = crate::database::project_migration_login();
    config.credentials.name =
        wamn_registry::name::project_login_certificate(&config.database, config.username.as_str());
    config.server_ca.name.clone_from(&config.credentials.name);
    config.to_json()
}

/// Check the authenticated session before any package-controlled SQL runs.
pub async fn require_project_login(
    connection: &mut sqlx::PgConnection,
) -> anyhow::Result<wamn_role::LoginName> {
    let (session, current, restricted): (String, String, bool) = sqlx::query_as(
        "SELECT session_user::text, current_user::text, \
         NOT (rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls) \
         FROM pg_roles WHERE rolname = session_user",
    )
    .fetch_one(&mut *connection)
    .await?;
    let session = wamn_role::LoginName::try_from(session).context("decode the session login")?;
    let current = wamn_role::LoginName::try_from(current).context("decode the current login")?;
    let expected = crate::database::project_migration_login();
    anyhow::ensure!(
        session == expected && current == session && restricted,
        "package SQL requires the direct restricted migration login"
    );
    let owns_database: bool = sqlx::query_scalar(
        "SELECT datdba = (SELECT oid FROM pg_roles WHERE rolname = session_user) FROM pg_database WHERE datname = current_database()",
    ).fetch_one(&mut *connection).await?;
    anyhow::ensure!(owns_database, "migration login must own its database");
    Ok(session)
}
