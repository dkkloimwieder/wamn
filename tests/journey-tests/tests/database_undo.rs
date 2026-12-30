//! A failed PostgreSQL restart restores the database before env apply returns.
mod common;

use anyhow::{Context as _, Result, ensure};
use common::{
    App, Env,
    host::{FIXTURE, fixture},
    request,
};
use k8s_openapi::api::core::v1::Pod;
use kube::{
    Api, ResourceExt as _,
    api::{AttachParams, ListParams},
};
use serde_json::{Value, json};
use std::{fs, time::Duration};
use tokio::time::{Instant, interval, timeout};

common::journey! {
    "requires: cluster, bin:helm",
    async fn database_undo() -> anyhow::Result<()> {
        let start = Instant::now();
        let mut app = App::prepare(&fixture(), FIXTURE).await?;
        let id = uuid::Uuid::now_v7().to_string();
        let created = app.routes.create(&id, &id, &id, "standard").await?;
        ensure!(created["value"]["id"] == id, "widget creation failed");
        let env = &app.env;
        let clusters = common::postgres_clusters(&env.org.cluster.client, &env.namespace());
        let list = clusters.list_metadata(&ListParams::default()).await?;
        let [cluster] = list.items.as_slice() else {
            anyhow::bail!("expected one project Cluster")
        };
        let name = cluster.name_any();
        check_setting(env, &name, "try").await?;
        eprintln!("prepare: widget created, huge_pages=try in {:?}", start.elapsed());

        apply(env, "on").await?;
        let cluster = clusters.get(&name).await?;
        ensure!(cluster.data["spec"]["postgresql"]["parameters"]["huge_pages"] != "on",
            "Cluster still requests huge_pages=on");
        check_setting(env, &name, "try").await?;
        let start = Instant::now();
        app.routes.bearer = request::caller(
            &env.org, &env.triple, &env.file, "reader", "Reader", common::DEFAULT_CALLER_SECONDS,
        ).await?.1;
        timeout(Duration::from_secs(120), async {
            let mut poll = interval(Duration::from_secs(1));
            loop {
                poll.tick().await;
                let result = request::read(&app.routes, "/widget/list", &json!({"selector": {}})).await;
                if let Ok((200, answer)) = result
                    && answer[0]["value"]["rows"].as_array()
                        .is_some_and(|rows| rows.iter().any(|row| row["id"] == id))
                {
                    break;
                }
            }
        }).await.context("widget unavailable after undo")?;
        eprintln!("widget read in {:?}", start.elapsed());

        for value in ["off", "try"] {
            apply(env, value).await?;
            check_setting(env, &name, value).await?;
        }
        Ok(())
    }
}

async fn apply(env: &Env, value: &str) -> Result<()> {
    let mut file: Value = serde_json::from_slice(&fs::read(&env.file)?)?;
    file["projects"][0]["database"]["parameters"]["huge_pages"] = json!(value);
    fs::write(&env.file, serde_json::to_vec(&file)?)?;
    let mut command = tokio::process::Command::from(env.org.command().await?);
    command
        .args(["env", "apply", "--env"])
        .arg(&env.file)
        .kill_on_drop(true);
    let start = Instant::now();
    let output = timeout(common::cluster::COMMAND_DEADLINE, command.output()).await??;
    eprintln!(
        "apply huge_pages={value}: {} in {:?}",
        output.status,
        start.elapsed()
    );
    if value == "on" {
        ensure!(
            output.status.code().is_some_and(|code| code != 0),
            "expected apply failure"
        );
        let message = "The database did not start with the new parameters. The earlier values are back. The PostgreSQL log went with the replaced pod";
        ensure!(
            [output.stdout, output.stderr]
                .iter()
                .any(|bytes| String::from_utf8_lossy(bytes).contains(message)),
            "apply did not report recovery"
        );
    } else {
        ensure!(output.status.success(), "apply huge_pages={value} failed");
    }
    Ok(())
}

async fn check_setting(env: &Env, cluster: &str, expected: &str) -> Result<()> {
    let pods = Api::<Pod>::namespaced(env.org.cluster.client.clone(), &env.namespace());
    let selector = ListParams::default().labels(&format!(
        "cnpg.io/cluster={cluster},cnpg.io/podRole=instance"
    ));
    let list = pods.list(&selector).await?;
    let pod = list.items.first().context("missing database instance")?;
    let output = common::exec(
        &pods,
        &pod.name_any(),
        &AttachParams::default().container("postgres"),
        [
            "psql",
            "-XAt",
            "--set=ON_ERROR_STOP=1",
            "--username=postgres",
            "--dbname=postgres",
            "--command",
            "SELECT json_build_array(setting, pending_restart)
             FROM pg_catalog.pg_settings WHERE name = 'huge_pages'",
        ],
    )
    .await?;
    let (value, pending): (String, bool) = serde_json::from_str(&output)?;
    ensure!(
        value == expected && !pending,
        "expected huge_pages={expected}, got {value}, pending_restart={pending}"
    );
    Ok(())
}
