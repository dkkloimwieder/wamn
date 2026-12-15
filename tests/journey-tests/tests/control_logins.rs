//! Project database writes through the deployed control service.

mod common;

use anyhow::Context as _;
use common::{
    AdditionalProject, Observed, Org, admit_observer,
    host::{FIXTURE, control, control_response, reapply},
    project_input,
};
use hyper::StatusCode;
use serde_json::{Value, json};
use wamn_authentication::administration::{AppTarget, read_project_authority};
use wamn_registry::Triple;

common::journey! {
    async fn project_deactivation_refuses_access_and_preserves_its_sibling() -> anyhow::Result<()> {
        let env = Org::create().await?.apply(FIXTURE).await?;
        let org = &env.org;
        let target = &env.triple;
        let candidate = || json!({
            "project": target.project,
            "env": target.env,
            "name": "upstream",
            "parameters": {
                "primary-authority": "https://example.com/",
                "tls-verification": "verify-authority"
            }
        });
        let mut write = candidate();
        write["integration_type"] = json!("http");
        write["auth_type"] = json!("none");
        control(org, "connection.write", write).await?;
        let result = control(org, "connection.test", candidate()).await?;
        assert_eq!(result["ok"], true, "{result}");

        let sibling_cleanup = AdditionalProject::track(
            org,
            Triple::new(org.name.clone(), target.env.clone(), "beta".parse()?),
        );
        let sibling = &sibling_cleanup.triple;
        control(org, "project.create", json!({"project": sibling.project})).await?;
        reapply(&env, |file| {
            file["projects"]
                .as_array_mut()
                .expect("projects")
                .push(project_input(sibling.project.as_str(), json!({})));
        }).await?;
        let mut mirrors = [env.observe().await?, admit_observer(&org.cluster, sibling).await?];

        let target_input = || json!({"project": target.project});
        let sibling_input = || json!({"project": sibling.project});
        let env_input = || json!({"project": sibling.project, "env": sibling.env});

        command_status(org, "env.activate", env_input(), "active").await?;
        command_status(org, "project.deactivate", target_input(), "inactive").await?;
        assert_mirrors(&mut mirrors, [false, true]).await?;

        let refused = control_response(org, "env.list", target_input()).await?;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let result = control(org, "env.list", sibling_input()).await?;
        let envs = result["envs"].as_array().context("sibling envs")?;
        let dev = envs
            .iter()
            .find(|env| env["name"] == sibling.env.as_str())
            .context("sibling env")?;
        assert_eq!(dev["state"], "active");

        let mut system = org.cluster.observe_system().await?;
        let authority = read_project_authority(
            &mut system.connection,
            AppTarget { org: &target.org, project: &target.project, env: &target.env },
            &org.owner,
        )
        .await?
        .authority
        .context("the owner lost project authority while the project was inactive")?;
        assert!(authority.admin, "the owner keeps admin authority for the inactive project");

        command_status(org, "env.deactivate", env_input(), "inactive").await?;
        command_status(org, "env.activate", env_input(), "active").await?;
        assert_mirrors(&mut mirrors, [false, true]).await?;

        command_status(org, "env.deactivate", env_input(), "inactive").await?;
        command_status(org, "project.activate", target_input(), "active").await?;
        assert_mirrors(&mut mirrors, [false, false]).await?;
        let result = control(org, "env.list", target_input()).await?;
        let envs = result["envs"].as_array().context("reactivated project envs")?;
        assert!(envs.iter().any(|env| env["name"] == target.env.as_str()));
        command_status(org, "env.activate", env_input(), "active").await?;
        assert_mirrors(&mut mirrors, [true, true]).await?;
        Ok(())
    }
}

async fn command_status(
    org: &Org,
    operation: &str,
    input: Value,
    expected: &str,
) -> anyhow::Result<()> {
    let result = control(org, operation, input).await?;
    assert_eq!(result["status"], expected, "{operation}: {result}");
    Ok(())
}

async fn assert_mirrors(databases: &mut [Observed; 2], expected: [bool; 2]) -> anyhow::Result<()> {
    for (database, expected) in databases.iter_mut().zip(expected) {
        let active: bool = sqlx::query_scalar("SELECT active FROM platform.env")
            .fetch_one(&mut database.connection)
            .await?;
        assert_eq!(active, expected);
    }
    Ok(())
}
