//! Recover the system database on a dedicated kind cluster.

mod common;

use anyhow::ensure;
use common::{
    Env, Org, PLATFORM, active_project_cluster,
    backup::{
        Database, archive_parameters, lose_database, platform_values, project_store,
        refused_output, wait_archived, wait_backup,
    },
    cluster::COMMAND_DEADLINE,
    cluster_support::SYSTEM_CLUSTER,
    host::FIXTURE,
    load_cluster, postgres_clusters,
    request::{until, wamn},
};
use hyper::StatusCode;
use k8s_openapi::api::{apps::v1::Deployment, core::v1::Pod};
use kube::Api;
use kube::api::{DeleteParams, ListParams};
use serde_json::json;
use wamn_registry::name;

common::journey! {
    async fn system_restore() -> anyhow::Result<()> {
        {
            let cluster = &load_cluster().await?;
            wait_backup(Database::System(cluster)).await?;
            let system = postgres_clusters(&cluster.client, PLATFORM).get(SYSTEM_CLUSTER).await?;
            ensure!(archive_parameters(&system)?["serverName"] == SYSTEM_CLUSTER, "expected a fresh system database");
        }

        let (org, email, password) = Org::create_with_password().await?;
        let env = &org.apply(FIXTURE).await?;
        let org = &env.org;
        let cluster = &org.cluster;
        let namespace = env.namespace();
        let project = active_project_cluster(cluster, &env.triple).await?;
        let databases = postgres_clusters(&cluster.client, &namespace);
        let database = databases.get(&project).await?;
        let (stores, store) = project_store(cluster, &namespace, archive_parameters(&database)?).await?;
        org.sign_in(&email, &password).await?;
        require_access(env).await?;
        let mut values = platform_values(cluster)?;
        values["systemDatabase"]["archive"] = json!(format!("{SYSTEM_CLUSTER}-r20261229t195000000000"));
        values["systemDatabase"]["recovery"] = json!({"archive": SYSTEM_CLUSTER});
        let file = tempfile::NamedTempFile::new()?;
        serde_json::to_writer(file.as_file(), &values)?;
        let deploy = || {
            let mut command = cluster.operator_command();
            command.args(["platform", "deploy"]).arg(file.path()).arg("--chart").arg(&cluster.outputs.bundle);
            command
        };
        // The recovery procedure stops control first and starts it again after the deploy.
        let control = name::control_resource(&org.name);
        let deployments = Api::<Deployment>::namespaced(cluster.client.clone(), org.name.as_str());
        let pods = Api::<Pod>::namespaced(cluster.client.clone(), org.name.as_str());
        let selector = ListParams::default().labels(&format!("app.kubernetes.io/name={control}"));
        deployments.delete(&control, &DeleteParams::foreground()).await?;
        until(COMMAND_DEADLINE, "control Deployment and pod deletion", async || {
            Ok((deployments.get_metadata_opt(&control).await?.is_none()
                && pods.list_metadata(&selector).await?.items.is_empty()).then_some(()))
        }).await?;
        wait_archived(cluster.observe_system().await?).await?;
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
        let (command, _) = cluster.org_create_command(&org.name);
        common::run(command).await?;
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
