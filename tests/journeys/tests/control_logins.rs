//! Project database writes through the deployed control service.

mod common;

use std::time::Duration;

use anyhow::Context as _;
use common::{
    AdditionalProject, Observed, Org, admit_observer,
    host::{FIXTURE, control, control_reply, control_response, fixture, reapply},
};
use hyper::StatusCode;
use serde_json::{Value, json};
use wamn_authentication::administration::{AppTarget, read_project_authority};
use wamn_registry::Triple;

common::journey! {
    async fn connection_write_refuses_while_worker_holds_env_lock() -> anyhow::Result<()> {
        let env = Org::create().await?.apply(FIXTURE).await?;
        let org = &env.org;
        let mut project = env.observe().await?;
        let source = fixture();
        let candidate = || json!({
            "project": env.triple.project,
            "env": env.triple.env,
            "name": "upstream",
            "parameters": {
                "primary-authority": "https://example.com/",
                "tls-verification": "verify-authority"
            }
        });
        let input = || {
            let mut input = candidate();
            input["integration_type"] = json!("http");
            input["auth_type"] = json!("none");
            input
        };
        let (deployment, refused) = tokio::join!(env.deploy(&source, FIXTURE), async {
            wait_for_worker_lock(&mut project, &env.triple, true).await?;
            control_reply(org, "connection.write", input()).await
        });
        let released = wait_for_worker_lock(&mut project, &env.triple, false).await;
        deployment?;
        let refused = refused?;
        released?;
        assert_eq!(refused["error"]["code"], "deployment_in_progress", "{refused}");

        let retried = control_reply(org, "connection.write", input()).await?;
        assert_ne!(retried["error"]["code"], "deployment_in_progress", "{retried}");
        let result = control(org, "connection.test", candidate()).await?;
        assert_eq!(result["ok"], true, "{result}");
        Ok(())
    }
}

async fn wait_for_worker_lock(
    project: &mut Observed,
    target: &Triple,
    held: bool,
) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(300), async {
        loop {
            // Postgres marks the bigint key from ENV_LOCK_SQL with objsubid 1.
            let locked: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT FROM pg_locks AS locks JOIN pg_stat_activity AS worker USING (pid)
                    WHERE locks.locktype = 'advisory' AND locks.mode = 'ExclusiveLock'
                      AND locks.granted AND locks.database = worker.datid
                      AND worker.datname = current_database()
                      AND worker.usename = pg_get_userbyid((
                          SELECT datdba FROM pg_database WHERE oid = worker.datid
                      ))
                      AND locks.objsubid = 1
                      AND ((locks.classid::bigint << 32) | locks.objid::bigint)
                          = hashtextextended('wamn-env/' || $1 || '/' || $2, 0)
                )",
            )
            .bind(target.org.as_str())
            .bind(target.env.as_str())
            .fetch_one(&mut project.connection)
            .await?;
            if locked == held {
                return anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .with_context(|| {
        format!("wait for the environment worker lock on {target} to be held={held}")
    })?
}

common::journey! {
    async fn project_deactivation_refuses_access_and_preserves_its_sibling() -> anyhow::Result<()> {
        let env = Org::create().await?.apply(FIXTURE).await?;
        let org = &env.org;
        let target = &env.triple;
        let sibling_cleanup = AdditionalProject::track(
            org,
            Triple::new(org.name.clone(), target.env.clone(), "beta".parse()?),
        );
        let sibling = &sibling_cleanup.triple;
        reapply(&env, |file| {
            file["projects"].as_array_mut().expect("projects").push(json!({
                "name": sibling.project,
                "apps": {}
            }));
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
        assert_eq!(control_response(org, "env.list", target_input()).await?.status(), StatusCode::OK);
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
