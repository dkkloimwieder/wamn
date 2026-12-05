//! The system Poolers admit org logins, queue at the shared connection limit.
//! Cargo runs this target separately from the certificate renewal target.

mod common;

use std::cell::Cell;
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use common::cluster::SYSTEM_DATABASE;
use common::cluster::pooler::{APPLY_TRANSACTION, CONTROL, Pooler, pooler_hosts, ready_pooler};
use common::request::until;
use common::{Env, Org, PLATFORM, PortForward, exec};
use k8s_openapi::api::core::v1::{Pod, Secret};
use kube::Api;
use kube::api::{AttachParams, Patch, PatchParams};
use serde_json::json;
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, PgConnection};
use tokio::task::JoinSet;
use tokio::time::timeout;
use wamn_http_client::HttpClient;
use wamn_platform_install::provision_org::{APPLY_SECRET, CONTROL_SECRET};

const METRICS_PORT: u16 = 9127;
/// Time for a Pooler pod to report Ready or for all held sessions to open.
const READY_DEADLINE: Duration = Duration::from_secs(60);
/// Time for credential reads, a port-forward setup, or an individual request.
const REQUEST_DEADLINE: Duration = Duration::from_secs(15);
/// Time for the extra client to appear in the Pooler metrics.
const QUEUE_DEADLINE: Duration = Duration::from_secs(30);
/// Time to release a backend and receive the queued answer.
const RESUME_DEADLINE: Duration = Duration::from_secs(10);

common::journey! {
    /// A second org waits at the shared cap. It proceeds after a transaction ends.
    async fn orgs_share_the_transaction_pooler_budget() -> anyhow::Result<()> {
        let holder = provision().await?;
        let waiter = provision().await?;
        let pods = platform_pods(&holder.org);
        let hosts = pooler_hosts(&holder.org.cluster.client).await?;
        let host = hosts.get(APPLY_TRANSACTION).context("transaction Pooler host")?;
        let pod = ready_pooler(&pods, host).await?;
        let limit = backend_limit(&pods, &pod).await?;
        assert_queue(&holder, &waiter, &pods, &pod, host, limit).await
    }
}

common::journey! {
    async fn env_create_keeps_a_complete_worker_login_and_repairs_missing_keys() -> anyhow::Result<()> {
        let env = Org::create().await?.prepare_env(common::host::FIXTURE).await?;
        env.org.create_env(&env.file).await?;
        let client = &env.org.cluster.client;
        let namespace = env.namespace();
        let secrets = Api::<Secret>::namespaced(client.clone(), &namespace);
        let password = common::secret_key(client, &namespace, APPLY_SECRET, "password").await?;

        env.org.create_env(&env.file).await?;
        let unchanged = common::secret_key(client, &namespace, APPLY_SECRET, "password").await?;
        ensure!(unchanged == password, "env create changed the complete worker login");
        env.apply().await.context("configure with the unchanged worker login")?;

        secrets.patch_metadata(
            APPLY_SECRET,
            &PatchParams::default(),
            &Patch::Merge(&json!({"data": {"username": null}})),
        ).await?;
        env.org.create_env(&env.file).await?;
        common::secret_key(client, &namespace, APPLY_SECRET, "username").await?;
        let unchanged = common::secret_key(client, &namespace, APPLY_SECRET, "password").await?;
        ensure!(unchanged == password, "env create changed the password when it restored the username");

        secrets.patch_metadata(
            APPLY_SECRET,
            &PatchParams::default(),
            &Patch::Merge(&json!({"data": {"password": null}})),
        ).await?;
        env.org.create_env(&env.file).await?;
        let repaired = common::secret_key(client, &namespace, APPLY_SECRET, "password").await?;
        ensure!(repaired != password, "env create did not replace the missing password");
        env.apply().await.context("configure with the repaired worker login")?;
        Ok(())
    }
}

common::journey! {
    /// Each Pooler admits the matching provisioned control or env login through its auth query.
    async fn each_pooler_admits_its_provisioned_login() -> anyhow::Result<()> {
        let env = provision().await?;
        let org = &env.org;
        let pods = platform_pods(org);
        for (host_field, host) in pooler_hosts(&org.cluster.client).await? {
            let pod = ready_pooler(&pods, &host).await?;
            let login = pooler_login(&env, &pods, &pod, &host, &host_field).await?;
            let probe = async {
                let connection = login
                    .options
                    .connect()
                    .await
                    .context("connect to the Pooler")?;
                select_one(connection).await
            };
            timeout(REQUEST_DEADLINE, probe)
                .await
                .with_context(|| {
                    format!("{host} login probe through {pod} exceeded {REQUEST_DEADLINE:?}")
                })?
                .with_context(|| format!("{host} login answers SELECT 1 through {pod}"))?;
        }
        Ok(())
    }
}

async fn backend_limit(pods: &Api<Pod>, pod: &str) -> anyhow::Result<usize> {
    // CloudNativePG configures peer authentication on the local admin console.
    let config = timeout(
        REQUEST_DEADLINE,
        exec(
            pods,
            pod,
            &AttachParams::default().container("pgbouncer"),
            [
                "psql",
                "-XAtw",
                "-F",
                "\t",
                "-h",
                "/controller/run",
                "-p",
                "5432",
                "-U",
                "pgbouncer",
                "-d",
                "pgbouncer",
                "-c",
                "SHOW CONFIG",
            ],
        ),
    )
    .await
    .with_context(|| format!("SHOW CONFIG on {pod} within {REQUEST_DEADLINE:?}"))??;
    let limit = config
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find_map(|(key, columns)| (key == "max_db_connections").then_some(columns))
        .and_then(|columns| columns.split('\t').next())
        .context("the Pooler reports its database connection limit")?
        .parse()?;
    Ok(limit)
}

async fn provision() -> anyhow::Result<Env> {
    Org::create().await?.apply(common::host::FIXTURE).await
}

fn platform_pods(org: &Org) -> Api<Pod> {
    Api::namespaced(org.cluster.client.clone(), PLATFORM)
}

struct PoolerLogin {
    options: PgConnectOptions,
    _pooler: Pooler,
    _scratch: tempfile::TempDir,
}

async fn pooler_login(
    env: &Env,
    pods: &Api<Pod>,
    pod: &str,
    host: &str,
    host_field: &str,
) -> anyhow::Result<PoolerLogin> {
    let (namespace, secret) = if host_field == CONTROL {
        (env.org.name.to_string(), CONTROL_SECRET)
    } else {
        (env.namespace(), APPLY_SECRET)
    };
    let scratch = tempfile::tempdir()?;
    timeout(REQUEST_DEADLINE, async {
        let pooler = Pooler::start(pods.clone(), pod, scratch.path()).await?;
        let options = pooler
            .login(&env.org.cluster.client, &namespace, secret, host)
            .await?;
        Ok(PoolerLogin {
            options,
            _pooler: pooler,
            _scratch: scratch,
        })
    })
    .await
    .with_context(|| format!("read the {host} login in {namespace} and forward to {pod}"))?
}

async fn assert_queue(
    holder: &Env,
    waiter: &Env,
    pods: &Api<Pod>,
    pod: &str,
    host: &str,
    limit: usize,
) -> anyhow::Result<()> {
    let holder = pooler_login(holder, pods, pod, host, APPLY_TRANSACTION).await?;
    let waiter = pooler_login(waiter, pods, pod, host, APPLY_TRANSACTION).await?;
    let metrics = timeout(
        REQUEST_DEADLINE,
        PortForward::start(pods.clone(), pod, METRICS_PORT),
    )
    .await
    .context("start the Pooler metrics port-forward")??;
    let url = format!("http://{}/metrics", metrics.address);
    let http = HttpClient::builder(REQUEST_DEADLINE).build()?;
    let mut connection = timeout(REQUEST_DEADLINE, waiter.options.connect()).await??;
    timeout(
        REQUEST_DEADLINE,
        sqlx::query("SELECT 1").execute(&mut connection),
    )
    .await
    .context("prepare the waiting client's statement before saturating the pool")??;
    let mut held = Vec::with_capacity(limit);
    timeout(READY_DEADLINE, async {
        for index in 0..limit {
            let session = hold_session(&holder.options)
                .await
                .with_context(|| format!("open held session {}", index + 1))?;
            held.push(session);
        }
        anyhow::Ok(())
    })
    .await
    .with_context(|| format!("open all {limit} held sessions within {READY_DEADLINE:?}"))??;

    let username = waiter.options.get_username();
    let mut extra = JoinSet::new();
    extra.spawn(select_one(connection));
    let waiting = format!("{username} queues while the other org holds the backend budget");
    let last_counts = Cell::new((0, 0));
    let queued = until(QUEUE_DEADLINE, &waiting, || async {
        let counts = queue_counts(&http, &url, username).await?;
        last_counts.set(counts);
        Ok((counts == (1, 0)).then_some(()))
    });
    tokio::select! {
        biased;
        result = extra.join_next() => {
            result.context("extra session task")??.context("extra session finished before queueing")?;
            bail!("extra session answered while the other org held the backend budget");
        }
        result = timeout(QUEUE_DEADLINE, queued) => {
            result.context("Pooler metrics polling timed out").flatten().with_context(|| {
                let counts = last_counts.get();
                format!("observe {waiting} within {QUEUE_DEADLINE:?}; last waiting and active counts: {counts:?}")
            })?;
        }
    }

    timeout(RESUME_DEADLINE, async {
        // Keep the client open. Transaction pooling releases its backend at rollback.
        sqlx::raw_sql("ROLLBACK")
            .execute(held.last_mut().context("a held transaction")?)
            .await
            .context("release one backend")?;
        extra.join_next().await.context("extra session task")??
    })
    .await
    .with_context(|| {
        format!("extra query answers within {RESUME_DEADLINE:?} after ending one transaction")
    })??;
    timeout(REQUEST_DEADLINE, async {
        for connection in held {
            connection
                .close()
                .await
                .context("close the remaining held session")?;
        }
        anyhow::Ok(())
    })
    .await
    .context("close the remaining held sessions")??;
    Ok(())
}

async fn hold_session(options: &PgConnectOptions) -> anyhow::Result<PgConnection> {
    let mut connection = options.connect().await.context("connect to the Pooler")?;
    sqlx::raw_sql("BEGIN READ ONLY; SELECT 1")
        .execute(&mut connection)
        .await
        .context("hold a server connection in a read-only transaction")?;
    Ok(connection)
}

async fn select_one(mut connection: PgConnection) -> anyhow::Result<()> {
    let one: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&mut connection)
        .await
        .context("execute SELECT 1")?;
    ensure!(one == 1, "SELECT 1 returned {one}");
    connection
        .close()
        .await
        .context("close the SELECT 1 session")
}

async fn queue_counts(
    http: &HttpClient,
    url: &str,
    username: &str,
) -> anyhow::Result<(usize, usize)> {
    let response = http
        .request(hyper::Method::GET, url)
        .send()
        .await
        .context("scrape Pooler metrics")?;
    ensure!(
        response.status() == hyper::StatusCode::OK,
        "Pooler metrics at {url} returned {}",
        response.status()
    );
    let body = common::response_body(response)
        .await
        .context("read Pooler metrics")?;
    let text = String::from_utf8_lossy(&body);
    let count = |name| -> anyhow::Result<usize> {
        let sample = format!(
            r#"cnpg_pgbouncer_pools_{name}{{database="{SYSTEM_DATABASE}",user="{username}"}} "#
        );
        text.lines()
            .find_map(|line| line.strip_prefix(&sample))
            .with_context(|| {
                format!(
                    "Pooler metrics at {url} have no {} sample",
                    sample.trim_end()
                )
            })?
            .trim()
            .parse()
            .with_context(|| format!("parse the {name} count for {username}"))
    };
    Ok((count("cl_waiting")?, count("sv_active")?))
}
