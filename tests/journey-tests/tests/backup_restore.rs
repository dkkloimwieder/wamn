//! Recover the project and system databases on a dedicated kind cluster.

mod common;

use std::process::Command;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::{
    App, Cluster, Env, Observed, Org, PLATFORM, active_project_cluster,
    cluster::COMMAND_DEADLINE,
    cluster_support::SYSTEM_CLUSTER,
    host::{FIXTURE, fixture},
    postgres_clusters,
    request::{read, until, wamn},
};
use futures_util::TryStreamExt as _;
use hyper::StatusCode;
use k8s_openapi::api::core::v1::{PersistentVolume, PersistentVolumeClaim, Pod};
use kube::{
    Api,
    api::{ApiResource, DeleteParams, DynamicObject, GroupVersionKind, ListParams},
};
use serde::Deserialize as _;
use serde_json::{Value, json};
use tokio::time::timeout;
use wamn_env::env::document::Backup;
use wamn_kubernetes::deployment_components::{BackupStorage, PlatformBackup};
use wamn_registry::name;
use wamn_routes::host_wire::EnvStatusResultBackup;
use wamn_storage::{client::s3, store::ObjectPath};

common::journey! {
    async fn backup_restore() -> anyhow::Result<()> {
        let (org, email, password) = Org::create_with_password().await?;
        let app = App::deploy(org.apply(FIXTURE).await?, &fixture(), FIXTURE, 7_200).await?;
        let env = &app.env;
        let org = &env.org;
        let cluster = &org.cluster;
        let namespace = env.namespace();
        let project = active_project_cluster(cluster, &env.triple).await?;
        let stores = Api::<DynamicObject>::namespaced_with(
            cluster.client.clone(), &namespace,
            &ApiResource::from_gvk_with_plural(
                &GroupVersionKind::gvk("barmancloud.cnpg.io", "v1", "ObjectStore"), "objectstores",
            ),
        );
        let databases = postgres_clusters(&cluster.client, &namespace);
        let database = databases.get(&project).await?;
        let parameters = archive_parameters(&database)?;
        ensure!(parameters["serverName"] == project, "unexpected initial project archive");
        let store = parameters["barmanObjectName"].as_str().context("project ObjectStore")?;
        stores.get_metadata(store).await?;
        require_defaults(env).await?;
        write_counter(&app, "first").await?;
        wait_backup(env, false).await?;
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
        wait_backup(env, false).await?;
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
        let mut values: Value = serde_json::from_reader(std::fs::File::open(&cluster.outputs.platform_values_file)?)?;
        require_old_archives(env, &values, &project, &second_archive).await?;
        wait_backup(env, true).await?;
        let system = postgres_clusters(&cluster.client, PLATFORM).get(SYSTEM_CLUSTER).await?;
        ensure!(archive_parameters(&system)?["serverName"] == SYSTEM_CLUSTER, "expected a fresh system database");
        org.sign_in(&email, &password).await?;
        require_access(env).await?;
        wait_archived(cluster.observe_system().await?).await?;
        values["systemDatabase"]["archive"] = json!(format!("{SYSTEM_CLUSTER}-r20261229t195000000000"));
        values["systemDatabase"]["recovery"] = json!({"archive": SYSTEM_CLUSTER});
        let file = tempfile::NamedTempFile::new()?;
        serde_json::to_writer(file.as_file(), &values)?;
        let deploy = || {
            let mut command = cluster.command();
            command.args(["platform", "deploy"]).arg(file.path()).arg("--chart").arg(&cluster.outputs.bundle);
            command
        };
        lose_database(cluster, PLATFORM, SYSTEM_CLUSTER).await?;
        refused_output(deploy()).await?;
        ensure!(postgres_clusters(&cluster.client, PLATFORM).get_metadata_opt(SYSTEM_CLUSTER).await?.is_none(),
            "deploy without a database choice created the system Cluster");
        let recover = async || {
            let mut command = deploy();
            command.args(["--system-database", "restore"]);
            common::run(command).await.map(drop)
        };
        recover().await?;
        ensure!(org.renewal_status().await? == StatusCode::UNAUTHORIZED, "restored session still renews");
        org.sign_in(&email, &password).await?;
        require_access(env).await?;
        recover().await?;
        ensure!(org.renewal_status().await? == StatusCode::OK, "second deploy ended the new session");
        require_access(env).await?;

        let triple = env.triple.to_string();
        wamn(org, &["env", "deactivate-project", &triple, "--data", "--confirm", &triple]).await?;
        until(COMMAND_DEADLINE, "project Cluster and ObjectStore deletion", async || {
            Ok((databases.get_metadata_opt(&project).await?.is_none()
                && stores.get_metadata_opt(store).await?.is_none()).then_some(()))
        }).await
    }
}

fn archive_parameters(database: &DynamicObject) -> anyhow::Result<&Value> {
    database.data["spec"]["plugins"]
        .as_array()
        .and_then(|plugins| {
            plugins
                .iter()
                .find(|plugin| plugin["isWALArchiver"] == true)
        })
        .map(|plugin| &plugin["parameters"])
        .context("WAL archive parameters")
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

async fn require_access(env: &Env) -> anyhow::Result<()> {
    let answer = common::host::control(
        &env.org,
        "env.status",
        json!({"project":env.triple.project, "env":env.triple.env}),
    )
    .await?;
    ensure!(
        answer["backup"]["enabled"] == true,
        "owner lost project status access"
    );
    Ok(())
}

async fn refused_output(command: Command) -> anyhow::Result<Vec<u8>> {
    let output = timeout(
        COMMAND_DEADLINE,
        tokio::process::Command::from(command)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    ensure!(
        matches!(output.status.code(), Some(code) if code != 0),
        "expected command refusal"
    );
    Ok(output.stdout)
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

async fn wait_backup(env: &Env, system: bool) -> anyhow::Result<()> {
    until(
        COMMAND_DEADLINE,
        "successful base backup and continuous archiving",
        async || {
            let command = if system {
                let mut command = env.org.cluster.command();
                command.args(["platform", "status"]);
                command
            } else {
                let mut command = env.org.command().await?;
                command.args(["status", "--env"]).arg(&env.file);
                command
            };
            let output = timeout(
                Duration::from_secs(60),
                tokio::process::Command::from(command)
                    .kill_on_drop(true)
                    .output(),
            )
            .await??;
            let mut result: Value = serde_json::from_slice(&output.stdout)?;
            let status = if system {
                &mut result
            } else {
                &mut result[0]["status"]
            };
            let backup: EnvStatusResultBackup = serde_json::from_value(status["backup"].take())?;
            Ok((output.status.success()
                && backup.enabled
                && backup.archiving == Some(true)
                && backup.last_success.is_some_and(|time| !time.is_empty())
                && backup.problem.is_none())
            .then_some(()))
        },
    )
    .await
}

async fn wait_archived(mut database: Observed) -> anyhow::Result<()> {
    // A later segment also covers this write. Exclude history and backup files.
    let segment: String = sqlx::query_scalar("SELECT pg_walfile_name(pg_current_wal_insert_lsn())")
        .fetch_one(&mut database.connection)
        .await?;
    until(COMMAND_DEADLINE, "archive the committed writes", async || {
        let archived: bool = sqlx::query_scalar(
            r#"SELECT COALESCE(length(last_archived_wal) = 24 AND last_archived_wal COLLATE "C" >= $1, false)
               FROM pg_stat_archiver"#,
        ).bind(&segment).fetch_one(&mut database.connection).await?;
        Ok(archived.then_some(()))
    }).await
}

async fn lose_database(cluster: &Cluster, namespace: &str, name: &str) -> anyhow::Result<()> {
    let databases = postgres_clusters(&cluster.client, namespace);
    let pods = Api::<Pod>::namespaced(cluster.client.clone(), namespace);
    let claims = Api::<PersistentVolumeClaim>::namespaced(cluster.client.clone(), namespace);
    let volumes = Api::<PersistentVolume>::all(cluster.client.clone());
    let selector = ListParams::default().labels(&format!("cnpg.io/cluster={name}"));
    let bound = claims
        .list(&selector)
        .await?
        .items
        .into_iter()
        .map(|claim| {
            claim
                .spec
                .and_then(|spec| spec.volume_name)
                .context("unbound database claim")
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    ensure!(
        !bound.is_empty(),
        "no database volumes for {namespace}/{name}"
    );
    databases.delete(name, &DeleteParams::foreground()).await?;
    until(
        COMMAND_DEADLINE,
        "database, pod, claim and volume deletion",
        async || {
            if databases.get_metadata_opt(name).await?.is_some()
                || !pods.list_metadata(&selector).await?.items.is_empty()
                || !claims.list_metadata(&selector).await?.items.is_empty()
            {
                return Ok(None);
            }
            for volume in &bound {
                if volumes.get_metadata_opt(volume).await?.is_some() {
                    return Ok(None);
                }
            }
            Ok(Some(()))
        },
    )
    .await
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
