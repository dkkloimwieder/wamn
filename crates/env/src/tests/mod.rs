//! Tests of internal environment operations against PostgreSQL.

mod apply_package_live;
#[path = "../../tests/common/fixture_digest.rs"]
mod fixture_digest;
mod history_retention_live;
mod migrations_live;
mod numbering;
mod operation_grants;
mod project_authority;
mod project_schema;
mod registry_deployment_live;

pub(crate) async fn create_projects<'a>(
    system: &wamn_test_infrastructure::database::System,
    org: &wamn_registry::OrgId,
    projects: impl IntoIterator<Item = &'a wamn_registry::ProjectId>,
) -> anyhow::Result<()> {
    let login = &system.control_login;
    let url = system.login_url(login.login.as_str(), &login.password)?;
    let mut control = wamn_postgres::connect(url.as_str()).await?;
    let mut transaction =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut control).await?;
    for project in projects {
        crate::env_org::create_project(&mut transaction, org, project).await?;
    }
    transaction.commit().await?;
    Ok(())
}
