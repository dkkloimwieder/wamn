//! Recover a project database on a dedicated kind cluster.

mod common;

use std::process::Command;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::{
    App, Env, Org, active_project_cluster,
    backup::{
        Database, archive_parameters, lose_database, platform_values, project_store,
        refused_output, wait_archived, wait_backup,
    },
    host::{FIXTURE, fixture},
    postgres_clusters,
    request::{read, until, wamn},
};
use futures_util::TryStreamExt as _;
use serde::Deserialize as _;
use serde_json::{Value, json};
use wamn_env::env::document::Backup;
use wamn_kubernetes::deployment_components::{BackupStorage, PlatformBackup};
use wamn_registry::name;
use wamn_storage::{client::s3, store::ObjectPath};

common::journey! {
    async fn backup_restore() -> anyhow::Result<()> {
        let org = Org::create().await?;
        let app = App::deploy(org.apply(FIXTURE).await?, &fixture(), FIXTURE, 7_200).await?;
        let env = &app.env;
        let org = &env.org;
        let cluster = &org.cluster;
        let namespace = env.namespace();
        let project = active_project_cluster(cluster, &env.triple).await?;
        let databases = postgres_clusters(&cluster.client, &namespace);
        let database = databases.get(&project).await?;
        let parameters = archive_parameters(&database)?;
        ensure!(parameters["serverName"] == project, "unexpected initial project archive");
        project_store(cluster, &namespace, parameters).await?;
        require_defaults(env).await?;
        write_counter(&app, "first").await?;
        wait_backup(Database::Project(env, &project)).await?;
        write_counter(&app, "second").await?;
        wait_archived(env.observe().await?).await?;
        lose_database(cluster, &namespace, &project).await?;

        let mut apply = org.command().await?;
        apply.args(["env", "apply", "--env"]).arg(&env.file);
        refuse(apply).await?;
        ensure!(databases.get_metadata_opt(&project).await?.is_none(), "apply replaced the lost database");
        let coordinate = format!("{}/{}", org.name, env.triple.env);
        let restore = ["env", "restore", &coordinate, "--project", env.triple.project.as_str()];
        let require_restored = async |source: &str| {
            let restored = databases.get(&project).await?;
            let archive = archive_parameters(&restored)?["serverName"]
                .as_str()
                .context("restored archive")?;
            ensure!(archive != source && archive != project, "restore reused an archive");
            ensure!(
                restored.data["spec"]["externalClusters"][0]["plugin"]["parameters"]["serverName"]
                    == source,
                "unexpected recovery source"
            );
            require_rows(env, &["first", "second"]).await?;
            until(common::activity::OBSERVE_DEADLINE, "restored application reads", async || {
                let (status, answer) = read(&app.routes, "/widget/list", &json!({"selector": {}})).await?;
                Ok((status == 200 && answer[0]["value"]["rows"].is_array()).then_some(()))
            }).await?;
            require_gap(env).await?;
            env.role_command(&["close-capture-gap"]).await?;
            anyhow::Ok(archive.to_owned())
        };

        wamn(org, &restore).await?;
        let second_archive = require_restored(&project).await?;
        wait_backup(Database::Project(env, &project)).await?;
        let mut observer = env.observe().await?;
        let target: String = sqlx::query_scalar(
            r#"SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#,
        ).fetch_one(&mut observer.connection).await?;
        write_counter(&app, "third").await?;
        wait_archived(observer).await?;
        let mut unconfirmed = org.command().await?;
        unconfirmed.args(restore).args(["--to", &target]);
        refuse(unconfirmed).await?;
        require_rows(env, &["first", "second", "third"]).await?;

        let mut confirmed = org.command().await?;
        confirmed.args(restore).args(["--to", &target, "--confirm", env.triple.project.as_str()]);
        common::run(confirmed).await?;
        require_restored(&second_archive).await?;
        let values = platform_values(cluster)?;
        require_old_archives(env, &values, &project, &second_archive).await
    }
}

async fn require_defaults(env: &Env) -> anyhow::Result<()> {
    let mut system = env.org.cluster.observe_system().await?;
    let defaults: bool = sqlx::query_scalar(
        "SELECT applied->'database'->'backup' = $4::text::jsonb FROM registry.project_env
         WHERE org=$1 AND env=$2 AND project=$3",
    )
    .bind(env.triple.org.as_str())
    .bind(env.triple.env.as_str())
    .bind(env.triple.project.as_str())
    .bind(serde_json::to_string(&Backup::default())?)
    .fetch_one(&mut system.connection)
    .await?;
    ensure!(defaults, "production did not receive the default backup");
    Ok(())
}

async fn require_gap(env: &Env) -> anyhow::Result<()> {
    let mut system = env.org.cluster.observe_system().await?;
    let recorded: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM registry.capture_gap WHERE org=$1 AND env=$2
          AND project=$3 AND end_lsn IS NOT NULL AND resync_at IS NULL)",
    )
    .bind(env.triple.org.as_str())
    .bind(env.triple.env.as_str())
    .bind(env.triple.project.as_str())
    .fetch_one(&mut system.connection)
    .await?;
    ensure!(recorded, "no capture gap after recovery");
    Ok(())
}

async fn write_counter(app: &App, label: &str) -> anyhow::Result<()> {
    let id = uuid::Uuid::now_v7().to_string();
    let answer = app
        .routes
        .post(
            "/counter/create",
            json!({
                "request_id": id, "idempotency_key": id, "label": label
            }),
        )
        .await?;
    ensure!(answer["value"]["label"] == label, "counter write failed");
    Ok(())
}

async fn require_rows(env: &Env, expected: &[&str]) -> anyhow::Result<()> {
    let mut project = env.observe().await?;
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT label FROM inventory.counter ORDER BY label")
            .fetch_all(&mut project.connection)
            .await?;
    ensure!(rows == expected, "unexpected restored counters");
    Ok(())
}

async fn refuse(command: Command) -> anyhow::Result<()> {
    let stdout = refused_output(command).await?;
    let progress = serde_json::Deserializer::from_slice(&stdout).into_iter::<Value>();
    ensure!(
        progress
            .map_while(Result::ok)
            .any(|event| event["state"] == "failed"),
        "no failed worker Job"
    );
    Ok(())
}

async fn require_old_archives(
    env: &Env,
    values: &Value,
    project: &str,
    second_archive: &str,
) -> anyhow::Result<()> {
    let destination: PlatformBackup = PlatformBackup::deserialize(&values["postgres"]["backup"])
        .map_err(|_| anyhow::anyhow!("invalid platform backup destination"))?;
    let BackupStorage::S3 { secret, .. } = destination.storage else {
        anyhow::bail!("kind requires an S3 destination");
    };
    let cluster = &env.org.cluster;
    let namespace = env.namespace();
    let bucket = name::backup_bucket(&destination.bucket_prefix, &namespace);
    let read =
        async |field: &str| common::secret_key(&cluster.client, &namespace, &secret, field).await;
    let credentials = json!({
        "ACCESS_KEY_ID": str::from_utf8(&read("ACCESS_KEY_ID").await?)?,
        "ACCESS_SECRET_KEY": str::from_utf8(&read("ACCESS_SECRET_KEY").await?)?,
    });
    let url = url::Url::parse(&format!("http://{}", cluster.outputs.object_store_address))?;
    let reader = s3(
        &url.into(),
        &bucket,
        &credentials.to_string(),
        Duration::from_secs(10),
        |ip| ip.is_loopback(),
    )
    .ok()
    .context("open the backup bucket")?;
    for archive in [project, second_archive] {
        let prefix = ObjectPath::new(&format!("{project}/{archive}/base"))?;
        let objects = reader.store.list(Some(&prefix), None);
        tokio::pin!(objects);
        let object = objects
            .try_next()
            .await
            .map_err(|_| anyhow::anyhow!("list archive {archive}"))?;
        ensure!(object.is_some(), "no base backup in {archive}");
    }
    Ok(())
}
