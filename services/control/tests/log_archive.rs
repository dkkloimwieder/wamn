//! Read stored collector objects through the org's RustFS account.

#[path = "common/duckdb.rs"]
#[expect(
    dead_code,
    reason = "the full connection fixture belongs to the direct reader tests"
)]
mod duckdb;
#[path = "common/log_proxy.rs"]
mod log_proxy;

use std::{
    collections::BTreeSet,
    fs,
    io::{PipeReader, Write as _},
    net::Ipv4Addr,
    os::{fd::AsRawFd as _, unix::fs::symlink},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use chrono::TimeDelta;
use futures_util::TryStreamExt as _;
use log_proxy::{Call, Proxy, Stage};
use serde_json::json;
use tempfile::TempDir;
use testcontainers::{ContainerAsync, GenericImage};
use tokio::time;
use uuid::Uuid;
use wamn_control::{
    Configuration,
    log_read::{Outcome, Query, Reader, Refusal, Settings},
};
use wamn_log_event::Severity;
use wamn_storage::{
    client::s3,
    store::{ObjectErrorType, ObjectPath, Objects},
};
use wamn_test_infrastructure::containers::{create_object_store_account, start_object_store};
use zeroize::Zeroizing;

const BUCKET: &str = "wamn-logs";
type Container = ContainerAsync<GenericImage>;

async fn account(store: &Container, org: &str) -> Result<Zeroizing<String>> {
    let days: BTreeSet<_> = duckdb::query().retention.into_values().collect();
    let prefixes: Vec<_> = days
        .iter()
        .map(|d| format!("logs/retention={d}d/apps/org={org}/*"))
        .collect();
    let arn = format!("arn:aws:s3:::{BUCKET}");
    let resources: Vec<_> = prefixes.iter().map(|p| format!("{arn}/{p}")).collect();
    let (id, secret) = create_object_store_account(
        store,
        org,
        json!([
            {"Effect":"Allow","Action":["s3:GetObject"],"Resource":resources},
            {"Effect":"Allow","Action":["s3:ListBucket"],"Resource":[arn],
             "Condition":{"StringLike":{"s3:prefix":prefixes}}}
        ]),
    )
    .await?;
    Ok(Zeroizing::new(
        json!({"ACCESS_KEY_ID":id,"ACCESS_SECRET_KEY":secret}).to_string(),
    ))
}

// Give each read a fresh file descriptor at the same path, keeping keys off disk.
fn supply(dir: &Path, key: &str) -> Result<PipeReader> {
    let (input, mut output) = std::io::pipe()?;
    output.write_all(key.as_bytes())?;
    let next = dir.join("next");
    symlink(format!("/proc/self/fd/{}", input.as_raw_fd()), &next)?;
    fs::rename(next, dir.join("credential"))?;
    Ok(input)
}

fn configuration() -> Result<Configuration> {
    Ok(serde_json::from_value(json!({
        "org":"alpha", "public_origin":"", "identity_issuer":"", "nats_url":"",
        "nats_members":1, "registry":"", "platform_registry":"", "worker_image":"",
        "chart":"", "workload_network":{"hostHttpPort":8080,"excludedIpv4Ranges":[]}
    }))?)
}

#[tokio::test]
async fn missing_store_refuses_read() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reader = Reader::new(Settings::default());
    let mut query = duckdb::query();
    query.start = query.end - TimeDelta::hours(1);
    assert_eq!(
        reader
            .read_archive(dir.path(), &configuration()?, &query)
            .await,
        Outcome::Refused(Refusal::NoStore)
    );
    Ok(())
}

struct Archive {
    store: Container,
    admin: Objects,
    restricted: Objects,
    key: Zeroizing<String>,
    dir: TempDir,
    work: PathBuf,
    proxy: Proxy,
    config: Configuration,
    reader: Reader,
    query: Query<'static>,
}

impl Archive {
    async fn new(hold: Option<Stage>) -> Result<Self> {
        let (dir, settings) = duckdb::fixture()?;
        let work = dir.path().join("work");
        let (store, endpoint, admin) = start_object_store(BUCKET).await?;
        let proxy = Proxy::start(&endpoint, hold).await?;
        let definition = endpoint.into();
        let client = |key: &str| {
            s3(&definition, BUCKET, key, Duration::from_secs(10), |ip| {
                ip == Ipv4Addr::LOCALHOST
            })
            .map(|c| c.store)
        };
        let key = account(&store, "alpha").await?;
        let mut config = configuration()?;
        config.log_store = Some(serde_json::from_value(json!({
            "provider":"s3","bucket":BUCKET,"endpoint":proxy.endpoint,
            "region":definition.region, "addressing_style":"path",
            "credential_file":dir.path().join("credential")
        }))?);
        let mut query = duckdb::query();
        query.start = "2026-12-17T02:00:00Z".parse()?;
        query.end = query.start + TimeDelta::hours(1);
        Ok(Self {
            store,
            admin: client(&admin)?,
            restricted: client(&key)?,
            key,
            dir,
            work,
            proxy,
            config,
            reader: Reader::new(settings),
            query,
        })
    }

    async fn put(&self, org: &str) -> Result<(String, u64)> {
        let mut row = duckdb::event();
        row["org"] = json!(org);
        let days = self.query.retention[&Severity::Info];
        let key = format!(
            "logs/retention={days}d/apps/org={org}/hour=2026-12-17T02/{}.jsonl.gz",
            Uuid::new_v4()
        );
        let bytes = fs::read(duckdb::archive(&self.dir, &[row])?)?;
        let size = bytes.len() as u64;
        self.admin.put(&ObjectPath::new(&key)?, bytes).await?;
        Ok((key, size))
    }

    async fn read(&self) -> Result<Outcome> {
        let _input = supply(self.dir.path(), &self.key)?;
        Ok(self
            .reader
            .read_archive(&self.work, &self.config, &self.query)
            .await)
    }

    fn child(&self) -> Result<Option<PathBuf>> {
        Ok(fs::read_dir("/proc")?
            .flatten()
            .map(|p| p.path())
            .find(|p| {
                fs::read_link(p.join("exe")).ok().as_ref() == Some(&self.reader.settings.binary)
            }))
    }

    async fn check_cleanup(&self) -> Result<()> {
        ensure!(self.child()?.is_none() && fs::read_dir(&self.work)?.next().is_none());
        ensure!(matches!(self.read().await?, Outcome::Rows(rows) if !rows.is_empty()));
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn lists_only_selected_hours_and_retention_and_downloads_only_own_org() -> Result<()> {
    let mut a = Archive::new(None).await?;
    let (key, _) = a.put("alpha").await?;
    let (other, _) = a.put("beta").await?;
    a.query.start -= TimeDelta::minutes(1);
    let Outcome::Rows(rows) = a.read().await? else {
        anyhow::bail!("archive refused")
    };
    ensure!(matches!(rows.as_slice(), [row] if row["org"] == "alpha"));
    let mut expected = BTreeSet::new();
    for days in a.query.retention.range(Severity::Info..).map(|(_, d)| d) {
        for hour in ["01", "02"] {
            expected.insert(format!(
                "logs/retention={days}d/apps/org=alpha/hour=2026-12-17T{hour}/"
            ));
        }
    }
    while !expected.is_empty() {
        let call = a.proxy.calls.try_recv()?;
        ensure!(matches!(call, Call::List(prefix) if expected.remove(&prefix)));
    }
    assert_eq!(
        a.proxy.calls.try_recv()?,
        Call::Get(format!("{BUCKET}/{key}"))
    );
    ensure!(a.proxy.calls.try_recv().is_err());
    let prefix = ObjectPath::new(&format!(
        "logs/retention={}d/apps/org=beta/",
        a.query.retention[&Severity::Info]
    ))?;
    let failure = a
        .restricted
        .list(Some(&prefix))
        .try_next()
        .await
        .err()
        .context("listed another org")?;
    assert_eq!(failure.type_(), ObjectErrorType::Other);
    let failure = a
        .restricted
        .get(&ObjectPath::new(&other)?)
        .await
        .err()
        .context("read another org")?;
    assert_eq!(failure.type_(), ObjectErrorType::AccessDenied);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn rejects_selection_before_any_download() -> Result<()> {
    let mut a = Archive::new(None).await?;
    let (_, first) = a.put("alpha").await?;
    let (_, second) = a.put("alpha").await?;
    let start = a.query.start;
    a.query.start = a.query.end - TimeDelta::days(7) - TimeDelta::seconds(1);
    assert_eq!(a.read().await?, Outcome::Refused(Refusal::RangeLimit));
    ensure!(a.proxy.calls.try_recv().is_err());
    a.query.start = start;
    a.reader.settings.max_files = 1;
    assert_eq!(a.read().await?, Outcome::Refused(Refusal::FileLimit));
    a.reader.settings.max_files = 2;
    a.reader.settings.stored_bytes = first + second - 1;
    assert_eq!(a.read().await?, Outcome::Refused(Refusal::ByteLimit));
    while let Ok(call) = a.proxy.calls.try_recv() {
        ensure!(matches!(call, Call::List(_)));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn expired_retention_is_not_listed_and_empty_selection_skips_child() -> Result<()> {
    let mut a = Archive::new(None).await?;
    a.reader.settings.binary = a.dir.path().join("absent");
    a.put("alpha").await?;
    let days = a.query.retention[&Severity::Info];
    a.query.now = a.query.end + TimeDelta::days(days.into());
    assert_eq!(a.read().await?, Outcome::Rows(Vec::new()));
    let mut expected: BTreeSet<_> = a
        .query
        .retention
        .values()
        .filter(|&&d| d > days)
        .map(|d| format!("logs/retention={d}d/apps/org=alpha/hour=2026-12-17T02/"))
        .collect();
    while let Ok(call) = a.proxy.calls.try_recv() {
        ensure!(matches!(call, Call::List(prefix) if expected.remove(&prefix)));
    }
    ensure!(expected.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn reads_replaced_key_at_same_path() -> Result<()> {
    let mut a = Archive::new(None).await?;
    a.put("alpha").await?;
    ensure!(matches!(a.read().await?, Outcome::Rows(rows) if !rows.is_empty()));
    a.key = account(&a.store, "beta").await?;
    assert_eq!(a.read().await?, Outcome::Refused(Refusal::StoreOther));
    Ok(())
}

async fn cancel_store(stage: Stage) -> Result<()> {
    let mut a = Archive::new(Some(stage)).await?;
    a.put("alpha").await?;
    {
        let _input = supply(a.dir.path(), &a.key)?;
        let first = a.reader.read_archive(&a.work, &a.config, &a.query);
        tokio::pin!(first);
        let _release = tokio::select! {
            result = &mut first => anyhow::bail!("{result:?}"),
            release = a.proxy.paused.recv() => release.context("proxy stopped")?,
        };
        assert_eq!(
            a.reader.read_archive(&a.work, &a.config, &a.query).await,
            Outcome::Refused(Refusal::Busy)
        );
    }
    a.check_cleanup().await
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn cancel_during_list() -> Result<()> {
    cancel_store(Stage::List).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn cancel_during_download() -> Result<()> {
    cancel_store(Stage::Download).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip, bin:mkfifo"]
async fn cancel_during_query_reaps_child() -> Result<()> {
    let mut a = Archive::new(None).await?;
    a.put("alpha").await?;
    let script = std::mem::replace(
        &mut a.reader.settings.script,
        a.dir.path().join("blocked.sql"),
    );
    ensure!(
        Command::new("mkfifo")
            .arg(&a.reader.settings.script)
            .status()?
            .success()
    );
    let child = {
        let first = a.read();
        tokio::pin!(first);
        loop {
            tokio::select! {
                result = &mut first => anyhow::bail!("{result:?}"),
                () = tokio::task::yield_now() => if let Some(child) = a.child()? { break child; },
            }
        }
    };
    time::timeout(a.reader.settings.deadline, async {
        while child.exists() || fs::read_dir(&a.work)?.next().is_some() {
            tokio::task::yield_now().await;
        }
        Ok::<_, std::io::Error>(())
    })
    .await??;
    a.reader.settings.script = script;
    a.check_cleanup().await
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn deadline_during_download() -> Result<()> {
    let mut a = Archive::new(Some(Stage::Download)).await?;
    a.put("alpha").await?;
    let _input = supply(a.dir.path(), &a.key)?;
    let read = a.reader.read_archive(&a.work, &a.config, &a.query);
    tokio::pin!(read);
    let _release = tokio::select! {
        result = &mut read => anyhow::bail!("{result:?}"),
        release = a.proxy.paused.recv() => release.context("proxy stopped")?,
    };
    time::pause();
    time::advance(a.reader.settings.deadline).await;
    assert_eq!(read.await, Outcome::Refused(Refusal::Deadline));
    time::resume();
    a.check_cleanup().await
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn refuses_object_deleted_after_listing() -> Result<()> {
    let mut a = Archive::new(Some(Stage::Download)).await?;
    let (key, _) = a.put("alpha").await?;
    let _input = supply(a.dir.path(), &a.key)?;
    let read = a.reader.read_archive(&a.work, &a.config, &a.query);
    tokio::pin!(read);
    let release = tokio::select! {
        result = &mut read => anyhow::bail!("{result:?}"),
        release = a.proxy.paused.recv() => release.context("proxy stopped")?,
    };
    a.admin.delete(&ObjectPath::new(&key)?).await?;
    drop(release);
    assert_eq!(read.await, Outcome::Refused(Refusal::NotFound));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn refuses_object_larger_than_listed() -> Result<()> {
    let mut a = Archive::new(Some(Stage::Download)).await?;
    let (key, _) = a.put("alpha").await?;
    let _input = supply(a.dir.path(), &a.key)?;
    let read = a.reader.read_archive(&a.work, &a.config, &a.query);
    tokio::pin!(read);
    let release = tokio::select! {
        result = &mut read => anyhow::bail!("{result:?}"),
        release = a.proxy.paused.recv() => release.context("proxy stopped")?,
    };
    let mut row = duckdb::event();
    row["message"] = json!("x".repeat(1 << 20));
    let bytes = fs::read(duckdb::archive(&a.dir, &[row])?)?;
    a.admin.put(&ObjectPath::new(&key)?, bytes).await?;
    drop(release);
    assert_eq!(read.await, Outcome::Refused(Refusal::ByteLimit));
    Ok(())
}
