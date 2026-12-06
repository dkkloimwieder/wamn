use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use sqlx::types::Uuid;
use sqlx::types::chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, Connection as _, PgConnection};
use wamn_test_infrastructure::containers::{Postgres, start_postgres};
use wamn_test_infrastructure::database::observer;

use crate::manifest_authoring_tests::tracker_output;

const LOCK: &str =
    include_str!("../../../../apps/wamn_issue_tracker/command/issue/open/lock_graph.sql");
const OPEN: &str =
    include_str!("../../../../apps/wamn_issue_tracker/command/issue/open/insert_issue.sql");
const ANCESTORS: &str =
    include_str!("../../../../apps/wamn_issue_tracker/query/issue/ancestors/ancestors.sql");
const EDIT: &str =
    include_str!("../../../../apps/wamn_issue_tracker/command/issue/edit/edit_issue.sql");
const CHANGE_STATUS: &str = include_str!(
    "../../../../apps/wamn_issue_tracker/command/issue/status_change/change_status.sql"
);

fn read_output(path: &Path, file: &str) -> anyhow::Result<String> {
    let path = path.join(file);
    fs::read_to_string(&path)
        .with_context(|| format!("read the built tracker file {}", path.display()))
}

async fn install(
    server: &Postgres,
    database_name: &str,
    package: &Path,
) -> anyhow::Result<(url::Url, PgConnection, PgConnection)> {
    let database = server.create_database(database_name).await?;
    super::migrate(database.as_str(), &["tracker".into()], &[package], &[]).await?;
    let writer = wamn_postgres::connect(database.as_str()).await?;
    let reader = observer(server, database_name).await?;
    Ok((database, writer, reader))
}

async fn open(
    writer: &mut PgConnection,
    number: usize,
    type_id: i32,
    parent: Option<Uuid>,
    description: Option<&str>,
    criteria: Option<&str>,
) -> Result<(Option<String>, Option<Uuid>), sqlx::Error> {
    let mut transaction = writer.begin().await?;
    sqlx::query(LOCK).fetch_one(&mut *transaction).await?;
    let row = sqlx::query_as(OPEN)
        .bind(format!("TEST-{number}"))
        .bind("Test issue")
        .bind(type_id)
        .bind(description)
        .bind(criteria)
        .bind(None::<i32>)
        .bind(None::<Uuid>)
        .bind(parent)
        .bind(None::<String>)
        .bind(None::<DateTime<Utc>>)
        .bind(None::<DateTime<Utc>>)
        .bind(None::<DateTime<Utc>>)
        .bind(None::<DateTime<Utc>>)
        .fetch_one(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(row)
}

#[expect(
    clippy::option_option,
    reason = "issue.edit distinguishes keep, clear, and set"
)]
async fn edit(
    transaction: &mut PgConnection,
    id: Uuid,
    revision: i32,
    criteria: Option<&str>,
    parent: Option<Option<Uuid>>,
) -> Result<Option<String>, sqlx::Error> {
    if parent.is_some() {
        sqlx::query(LOCK).fetch_one(&mut *transaction).await?;
    }
    sqlx::query_scalar(EDIT)
        .bind(id)
        .bind(revision)
        .bind(None::<String>)
        .bind(None::<i32>)
        .bind(None::<i32>)
        .bind(None::<String>)
        .bind(criteria)
        .bind(false)
        .bind(None::<Uuid>)
        .bind(parent.is_some())
        .bind(parent.flatten())
        .bind(false)
        .bind(None::<String>)
        .bind(false)
        .bind(None::<DateTime<Utc>>)
        .bind(false)
        .bind(None::<DateTime<Utc>>)
        .bind(false)
        .bind(None::<DateTime<Utc>>)
        .bind(false)
        .bind(None::<DateTime<Utc>>)
        .fetch_one(transaction)
        .await
}

async fn reparent(
    writer: &mut PgConnection,
    id: Uuid,
    revision: i32,
    parent: Option<Uuid>,
) -> Result<Option<String>, sqlx::Error> {
    let mut transaction = writer.begin().await?;
    let refusal = edit(&mut transaction, id, revision, None, Some(parent)).await?;
    transaction.commit().await?;
    Ok(refusal)
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn tracker_hierarchy_stops_at_sixteen_levels() -> anyhow::Result<()> {
    let package = tracker_output();
    read_output(&package, wamn_build_output::COMPILED_MANIFEST_NAME)?;
    let server = start_postgres().await?;
    let (_, mut writer, mut reader) = install(&server, "tracker_hierarchy", &package).await?;
    let type_ids: Vec<i32> = sqlx::query_scalar(
        "SELECT id FROM tracker.issue_type
         WHERE code IN ('epic', 'feature', 'task')
         ORDER BY sort_order",
    )
    .fetch_all(&mut reader)
    .await?;
    let [epic, feature, task] = <[i32; 3]>::try_from(type_ids)
        .ok()
        .context("epic, feature, and task are needed to build the test hierarchy")?;
    let mut path = Vec::new();
    for (level, type_id) in [epic, feature]
        .into_iter()
        .chain(std::iter::repeat_n(task, 14))
        .enumerate()
    {
        let (refusal, id) = open(
            &mut writer,
            level,
            type_id,
            path.last().copied(),
            None,
            None,
        )
        .await?;
        assert_eq!(refusal, None, "opening hierarchy level {}", level + 1);
        let id = id.context("opened issue has an id")?;
        if level == 2 || level == 15 {
            let ancestors: Vec<Uuid> = sqlx::query_scalar(ANCESTORS)
                .bind(id)
                .fetch_all(&mut reader)
                .await?;
            assert_eq!(ancestors, path, "ancestor order at level {}", level + 1);
        }
        path.push(id);
    }
    let (refusal, id) = open(&mut writer, 16, task, path.last().copied(), None, None).await?;
    assert_eq!(refusal.as_deref(), Some("hierarchy_too_deep"));
    assert_eq!(id, None);

    let (refusal, parent) = open(&mut writer, 17, task, None, None, None).await?;
    assert_eq!(refusal, None);
    let parent = parent.context("opened a second root")?;

    let root = path[0];
    for (new_parent, expected) in [
        (root, "hierarchy_cycle"),
        (path[1], "hierarchy_cycle"),
        (parent, "hierarchy_too_deep"),
    ] {
        let refusal = reparent(&mut writer, root, 1, Some(new_parent)).await?;
        assert_eq!(refusal.as_deref(), Some(expected));
    }

    let leaf = path[15];
    assert_eq!(reparent(&mut writer, leaf, 1, Some(parent)).await?, None);
    let ancestors: Vec<Uuid> = sqlx::query_scalar(ANCESTORS)
        .bind(leaf)
        .fetch_all(&mut reader)
        .await?;
    assert_eq!(ancestors, [parent]);

    assert_eq!(reparent(&mut writer, leaf, 2, None).await?, None);
    let ancestors: Vec<Uuid> = sqlx::query_scalar(ANCESTORS)
        .bind(leaf)
        .fetch_all(&mut reader)
        .await?;
    assert!(
        ancestors.is_empty(),
        "clearing the parent makes the issue a root"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn tracker_concurrent_reparents_refuse_a_cycle() -> anyhow::Result<()> {
    let package = tracker_output();
    read_output(&package, wamn_build_output::COMPILED_MANIFEST_NAME)?;
    let server = start_postgres().await?;
    let (database, mut first, mut reader) =
        install(&server, "tracker_reparent_race", &package).await?;
    let mut second = wamn_postgres::connect(database.as_str()).await?;
    let task = sqlx::query_scalar("SELECT id FROM tracker.issue_type WHERE code = 'task'")
        .fetch_one(&mut reader)
        .await?;
    let (_, left) = open(&mut first, 1, task, None, None, None).await?;
    let (_, right) = open(&mut first, 2, task, None, None, None).await?;
    let left = left.context("opened the left issue")?;
    let right = right.context("opened the right issue")?;
    let first_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut first)
        .await?;
    let second_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut second)
        .await?;

    let mut pending = first.begin().await?;
    assert_eq!(
        edit(&mut pending, left, 1, None, Some(Some(right))).await?,
        None
    );
    let release_first = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let waiting: bool =
                    sqlx::query_scalar("SELECT $1::integer = ANY(pg_blocking_pids($2))")
                        .bind(first_pid)
                        .bind(second_pid)
                        .fetch_one(&mut reader)
                        .await?;
                if waiting {
                    return Ok::<(), sqlx::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("opposing reparent waits for the first transaction")??;
        pending.commit().await?;
        Ok::<(), anyhow::Error>(())
    };
    let attempt_second =
        async { Ok::<_, anyhow::Error>(reparent(&mut second, right, 1, Some(left)).await?) };
    let (refusal, ()) = tokio::try_join!(attempt_second, release_first)?;
    assert_eq!(refusal.as_deref(), Some("hierarchy_cycle"));

    let left_ancestors: Vec<Uuid> = sqlx::query_scalar(ANCESTORS)
        .bind(left)
        .fetch_all(&mut reader)
        .await?;
    assert_eq!(left_ancestors, [right]);
    let right_ancestors: Vec<Uuid> = sqlx::query_scalar(ANCESTORS)
        .bind(right)
        .fetch_all(&mut reader)
        .await?;
    assert!(
        right_ancestors.is_empty(),
        "the refused reparent leaves the right issue at the root"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn tracker_database_content_byte_bounds() -> anyhow::Result<()> {
    let package = tracker_output();
    let create = read_output(&package, "sql/document/create.sql")?;
    let server = start_postgres().await?;
    let (_, mut writer, mut reader) = install(&server, "tracker_bounds", &package).await?;
    let task = sqlx::query_scalar("SELECT id FROM tracker.issue_type WHERE code = 'task'")
        .fetch_one(&mut reader)
        .await?;
    let description = "é".repeat(32_768);
    let (_, id) = open(&mut writer, 1, task, None, Some(&description), None).await?;
    let id = id.context("opening at the description byte limit succeeds")?;
    let error = open(
        &mut writer,
        2,
        task,
        None,
        Some(&format!("{description}a")),
        None,
    )
    .await
    .expect_err("one byte over the issue description limit must fail");
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::constraint),
        Some("issue_description_check")
    );

    let ready: i32 = sqlx::query_scalar("SELECT id FROM tracker.issue_status WHERE code = 'ready'")
        .fetch_one(&mut reader)
        .await?;
    let (_, blank_description_id) =
        open(&mut writer, 3, task, None, Some(" "), Some("Done")).await?;
    let blank_description_id = blank_description_id.context("opened with a blank description")?;
    let stored_revision = |id| {
        sqlx::query_scalar::<_, i32>("SELECT row_version FROM tracker.issue WHERE id = $1").bind(id)
    };
    let change_to_ready = |id, revision| {
        sqlx::query_scalar::<_, Option<String>>(CHANGE_STATUS)
            .bind(id)
            .bind(revision)
            .bind(ready)
    };
    let backlog_revision = stored_revision(id).fetch_one(&mut reader).await?;
    let blank_description_revision = stored_revision(blank_description_id)
        .fetch_one(&mut reader)
        .await?;
    for (issue_id, revision) in [
        (id, backlog_revision),
        (blank_description_id, blank_description_revision),
    ] {
        let refusal = change_to_ready(issue_id, revision)
            .fetch_one(&mut writer)
            .await?;
        assert_eq!(refusal.as_deref(), Some("content_required"));
        assert_eq!(
            stored_revision(issue_id).fetch_one(&mut reader).await?,
            revision
        );
    }

    let criteria = "ñ".repeat(32_768);
    let error = edit(
        &mut writer,
        id,
        backlog_revision,
        Some(&format!("{criteria}a")),
        None,
    )
    .await
    .expect_err("one byte over the acceptance criteria limit must fail");
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::constraint),
        Some("issue_acceptance_criteria_check")
    );

    let refusal = edit(&mut writer, id, backlog_revision, Some(&criteria), None).await?;
    assert_eq!(refusal, None);
    let (stored_description, stored_criteria): (String, String) =
        sqlx::query_as("SELECT description, acceptance_criteria FROM tracker.issue WHERE id = $1")
            .bind(id)
            .fetch_one(&mut reader)
            .await?;
    assert!(
        stored_description == description,
        "the stored description preserves every byte at the limit"
    );
    assert!(
        stored_criteria == criteria,
        "the stored acceptance criteria preserve every byte at the limit"
    );

    let filled_revision = stored_revision(id).fetch_one(&mut reader).await?;
    let refusal = change_to_ready(id, filled_revision)
        .fetch_one(&mut writer)
        .await?;
    assert_eq!(refusal, None);
    let ready_revision = stored_revision(id).fetch_one(&mut reader).await?;
    let refusal = edit(&mut writer, id, ready_revision, Some(" "), None).await?;
    assert_eq!(refusal.as_deref(), Some("content_required"));
    assert_eq!(
        stored_revision(id).fetch_one(&mut reader).await?,
        ready_revision
    );

    let body = "é".repeat(65_536);
    let document_id: Uuid = sqlx::query_scalar("SELECT uuidv7()")
        .fetch_one(&mut reader)
        .await?;
    sqlx::query(AssertSqlSafe(create.as_str()))
        .bind(document_id)
        .bind("At the body limit")
        .bind(&body)
        .execute(&mut writer)
        .await?;
    let stored: String = sqlx::query_scalar("SELECT body FROM tracker.document WHERE id = $1")
        .bind(document_id)
        .fetch_one(&mut reader)
        .await?;
    assert!(
        stored == body,
        "the stored document preserves every byte at the limit"
    );
    let another_id: Uuid = sqlx::query_scalar("SELECT uuidv7()")
        .fetch_one(&mut reader)
        .await?;
    let error = sqlx::query(AssertSqlSafe(create))
        .bind(another_id)
        .bind("Over the body limit")
        .bind(format!("{body}a"))
        .execute(&mut writer)
        .await
        .expect_err("one byte over the document body limit must fail");
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::constraint),
        Some("document_body_check")
    );
    Ok(())
}
