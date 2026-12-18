//! The project authority of log.read excludes other project admins and members.

use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_routes::{HostOperation, HostRouteAuthority, HostRouteSet};
use wamn_test_infrastructure::database;

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn log_read_refuses_other_project_admins_and_members() -> anyhow::Result<()> {
    let (_, route) = HostRouteSet::Control
        .attachments()
        .find(|(_, item)| item.route.operation == HostOperation::LogRead)
        .expect("log.read is a control route");
    assert_eq!(route.route.authority, HostRouteAuthority::ProjectAdmin);
    let system = database::system().await?;
    let mut admin = system.admin().await?;
    let mut tx = provisioning_transaction(&mut admin).await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org,id) VALUES ('acme','alpha'),('acme','beta');
         INSERT INTO identity.principal (type,subject,email,display_name) VALUES
           ('user','admin@example.invalid','admin@example.invalid','Admin'),
           ('user','member@example.invalid','member@example.invalid','Member');
         INSERT INTO identity.org_membership (principal_id,org,active)
           SELECT id,'acme',true FROM identity.principal
           WHERE email IN ('admin@example.invalid','member@example.invalid');
         INSERT INTO identity.project_role (principal_id,org,project,role)
           SELECT id,'acme','alpha','project-admin' FROM identity.principal
           WHERE email='admin@example.invalid';",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let login = &system.control_login;
    let url = system.login_url(login.login.as_str(), &login.password)?;
    let mut control = wamn_postgres::connect(url.as_str()).await?;
    for (email, administers_alpha) in [
        ("admin@example.invalid", true),
        ("member@example.invalid", false),
    ] {
        let (alpha, beta): (bool, bool) = sqlx::query_as(
            "SELECT identity.is_project_admin(id,'acme','alpha'),
                    identity.is_project_admin(id,'acme','beta')
             FROM identity.principal WHERE email=$1",
        )
        .bind(email)
        .fetch_one(&mut control)
        .await?;
        assert_eq!(alpha, administers_alpha);
        assert!(!beta);
    }
    Ok(())
}
