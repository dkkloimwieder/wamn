//! Project database writes through the deployed control service.

mod common;

use anyhow::{Context as _, ensure};
use common::{
    AdditionalProject, App, Observed, Routes,
    activity::{
        OBSERVE_DEADLINE, Version, captured_widget, command_status, create_widget_with_code,
        fixture_release, require_version, widget_version,
    },
    admit_observer, capture,
    host::{FIXTURE, app_objects, control, control_response, fixture, reapply},
    prepare_caller, project_input,
    request::until,
    run,
};
use hyper::StatusCode;
use serde_json::json;
use tokio::time::Instant;
use wamn_authentication::administration::{AppTarget, read_project_authority};
use wamn_registry::Triple;

common::journey! {
    async fn project_deactivation_refuses_access_and_preserves_its_sibling() -> anyhow::Result<()> {
        let source = fixture();
        let app = App::prepare(&source, FIXTURE).await?;
        let env = &app.env;
        let org = &env.org;
        let target = &env.triple;
        let candidate = || json!({
            "project": target.project,
            "env": target.env,
            "name": "server",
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
        let sibling_app = "beta-fixture";
        reapply(env, |file| {
            file["projects"]
                .as_array_mut()
                .expect("projects")
                .push(project_input(sibling.project.as_str(), json!({sibling_app: {}})));
        }).await?;
        let original = fixture_release(env).await?;
        let mut deploy = org.command().await?;
        deploy.args(["deploy", "--release", &original.digest, "--app", sibling_app, "--env"])
            .arg(&env.file);
        run(deploy).await?;
        let (_, bearer) = prepare_caller(org, sibling, &env.file, &source).await?;
        let sibling_routes = Routes::for_project(env, &sibling.project, sibling_app, bearer)?;

        let target_input = || json!({"project": target.project});
        let sibling_input = || json!({"project": sibling.project});
        let env_input = || json!({"project": sibling.project, "env": sibling.env});

        command_status(org, "env.activate", env_input(), "active").await?;
        let sibling_widget = create_widget_with_code(&sibling_routes, "standard").await?;
        let position = capture::mark(env).await?;
        let widget = captured_widget(&app, "standard").await?;
        require_version(&app.routes, &widget, Version::One).await?;
        ensure!(
            !app_objects(env, "Workload", "workloads", FIXTURE).await?.is_empty(),
            "fixture has no Workload before deactivation"
        );
        let mut mirrors = [env.observe().await?, admit_observer(&org.cluster, sibling).await?];
        command_status(org, "project.deactivate", target_input(), "inactive").await?;
        assert_mirrors(&mut mirrors, [false, true]).await?;

        let require_stopped = async |database: &mut Observed| -> anyhow::Result<()> {
            until(OBSERVE_DEADLINE, "no fixture Workload remains", || async {
                let workloads = app_objects(env, "Workload", "workloads", FIXTURE).await?;
                Ok(workloads.is_empty().then_some(()))
            }).await?;
            let call = widget_version(&app.routes, &widget, Instant::now()).await;
            let status = call.status.context("no HTTP response for the inactive project")?;
            ensure!(
                matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
                    | StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE),
                "inactive project answered {status}"
            );
            ensure!(
                capture::paused(env, &mut database.connection, &position.name).await? == position,
                "project shutdown replaced capture"
            );
            Ok(())
        };
        require_stopped(&mut mirrors[0]).await?;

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
        require_version(&sibling_routes, &sibling_widget, Version::One).await?;
        require_stopped(&mut mirrors[0]).await?;

        command_status(org, "project.activate", target_input(), "active").await?;
        require_version(&app.routes, &widget, Version::One).await?;
        let restored = fixture_release(env).await?;
        assert_eq!(restored.revision, original.revision);
        assert_eq!(restored.digest, original.digest);
        ensure!(capture::observe(env).await? == position, "project activation replaced capture");
        captured_widget(&app, "priority").await?;

        // Activation while the environment is inactive must keep both mirrors inactive.
        command_status(org, "project.deactivate", target_input(), "inactive").await?;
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

async fn assert_mirrors(databases: &mut [Observed; 2], expected: [bool; 2]) -> anyhow::Result<()> {
    for (database, expected) in databases.iter_mut().zip(expected) {
        let active: bool = sqlx::query_scalar("SELECT active FROM platform.env")
            .fetch_one(&mut database.connection)
            .await?;
        assert_eq!(active, expected);
    }
    Ok(())
}
