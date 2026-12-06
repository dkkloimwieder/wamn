use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use sqlx::types::Uuid;
use sqlx::types::chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, Connection as _, PgConnection, Row as _};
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
const ADD_DEPENDENCY: &str = include_str!(
    "../../../../apps/wamn_issue_tracker/command/issue/add_dependency/insert_dependency.sql"
);
const LINK_DOCUMENT: &str =
    include_str!("../../../../apps/wamn_issue_tracker/command/issue/link_document/insert_link.sql");
const UNLINK_DOCUMENT: &str = include_str!(
    "../../../../apps/wamn_issue_tracker/command/issue/unlink_document/delete_link.sql"
);
const ISSUE_DOCUMENTS: &str =
    include_str!("../../../../apps/wamn_issue_tracker/query/issue/documents/documents.sql");
const DOCUMENT_ISSUES: &str =
    include_str!("../../../../apps/wamn_issue_tracker/query/document/issues/issues.sql");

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

async fn wait_for_graph_lock(
    reader: &mut PgConnection,
    holder_pid: i32,
    waiter_pid: i32,
) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: bool =
                sqlx::query_scalar("SELECT $1::integer = ANY(pg_blocking_pids($2))")
                    .bind(holder_pid)
                    .bind(waiter_pid)
                    .fetch_one(&mut *reader)
                    .await?;
            if waiting {
                return Ok::<(), sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("the second graph write waits for the first transaction")??;
    Ok(())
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
        wait_for_graph_lock(&mut reader, first_pid, second_pid).await?;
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

#[tokio::test]
#[ignore = "requires: docker"]
async fn tracker_lists_document_links_both_ways() -> anyhow::Result<()> {
    let package = tracker_output();
    let create = read_output(&package, "sql/document/create.sql")?;
    let server = start_postgres().await?;
    let (_, mut writer, mut reader) = install(&server, "tracker_documents", &package).await?;
    let task = sqlx::query_scalar("SELECT id FROM tracker.issue_type WHERE code = 'task'")
        .fetch_one(&mut reader)
        .await?;
    let (_, first) = open(&mut writer, 1, task, None, None, None).await?;
    let (_, second) = open(&mut writer, 2, task, None, None, None).await?;
    let first = first.context("opened the first independent issue")?;
    let second = second.context("opened the second independent issue")?;

    let mut documents = Vec::new();
    for title in ["Shared specification", "Related decision", "Unlinked draft"] {
        let id: Uuid = sqlx::query_scalar("SELECT uuidv7()")
            .fetch_one(&mut reader)
            .await?;
        sqlx::query(AssertSqlSafe(create.as_str()))
            .bind(id)
            .bind(title)
            .bind("")
            .execute(&mut writer)
            .await?;
        documents.push(id);
    }
    let [shared, related, draft] = <[Uuid; 3]>::try_from(documents)
        .ok()
        .context("created the shared, related, and unlinked documents")?;
    let mut links = BTreeMap::new();
    for (issue, document) in [(first, shared), (first, related), (second, shared)] {
        let (_, link): (Uuid, Option<Uuid>) = sqlx::query_as(LINK_DOCUMENT)
            .bind(issue)
            .bind(document)
            .fetch_one(&mut writer)
            .await?;
        links.insert((issue, document), link.context("created document link")?);
    }

    let page: Vec<(Uuid, Uuid)> = sqlx::query(ISSUE_DOCUMENTS)
        .bind(first)
        .bind(None::<Uuid>)
        .try_map(|row| Ok((row.try_get("id!")?, row.try_get("cursor!")?)))
        .fetch_all(&mut reader)
        .await?;
    assert_eq!(
        page.iter().map(|(id, _)| *id).collect::<BTreeSet<_>>(),
        BTreeSet::from([shared, related])
    );
    let issues: Vec<Uuid> = sqlx::query_scalar(DOCUMENT_ISSUES)
        .bind(shared)
        .bind(None::<Uuid>)
        .fetch_all(&mut reader)
        .await?;
    assert_eq!(
        issues.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([first, second])
    );
    let draft_issues: Vec<Uuid> = sqlx::query_scalar(DOCUMENT_ISSUES)
        .bind(draft)
        .bind(None::<Uuid>)
        .fetch_all(&mut reader)
        .await?;
    assert!(draft_issues.is_empty());

    let (document, cursor) = page[0];
    let remaining: Vec<Uuid> = sqlx::query_scalar(ISSUE_DOCUMENTS)
        .bind(first)
        .bind(Some(cursor))
        .fetch_all(&mut reader)
        .await?;
    assert_eq!(remaining, [page[1].0]);

    let link = links[&(first, document)];
    let (_, deleted): (Uuid, Option<Uuid>) = sqlx::query_as(UNLINK_DOCUMENT)
        .bind(first)
        .bind(document)
        .fetch_one(&mut writer)
        .await?;
    assert_eq!(deleted, Some(link));
    let recorded: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM tracker.issue_document_history
             WHERE row_key = jsonb_build_object('id', $1::uuid) AND type = 'delete'
         )",
    )
    .bind(link)
    .fetch_one(&mut reader)
    .await?;
    assert!(recorded);
    Ok(())
}

async fn insert_dependency(
    transaction: &mut PgConnection,
    blocker: Uuid,
    target: Uuid,
) -> Result<(Option<Uuid>, Option<String>, Option<Uuid>), sqlx::Error> {
    sqlx::query(LOCK).fetch_one(&mut *transaction).await?;
    sqlx::query_as(ADD_DEPENDENCY)
        .bind(blocker)
        .bind(target)
        .fetch_one(transaction)
        .await
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn tracker_dependencies_refuse_self_duplicate_and_concurrent_cycle() -> anyhow::Result<()> {
    let package = tracker_output();
    read_output(&package, wamn_build_output::COMPILED_MANIFEST_NAME)?;
    let server = start_postgres().await?;
    let (database, mut first, mut reader) =
        install(&server, "tracker_dependencies", &package).await?;
    let mut second = wamn_postgres::connect(database.as_str()).await?;
    let task = sqlx::query_scalar("SELECT id FROM tracker.issue_type WHERE code = 'task'")
        .fetch_one(&mut reader)
        .await?;
    let (_, start) = open(&mut first, 1, task, None, None, None).await?;
    let (_, middle) = open(&mut first, 2, task, None, None, None).await?;
    let (_, end) = open(&mut first, 3, task, None, None, None).await?;
    let start = start.context("opened the first issue")?;
    let middle = middle.context("opened the second issue")?;
    let end = end.context("opened the third issue")?;

    let mut initial = first.begin().await?;
    let missing = Uuid::new_v4();
    for (blocker, target, field) in [
        (missing, middle, "blocker_id"),
        (start, missing, "blocked_id"),
    ] {
        let (id, missing_field, missing_id) =
            insert_dependency(&mut initial, blocker, target).await?;
        assert_eq!(id, None);
        assert_eq!(missing_field.as_deref(), Some(field));
        assert_eq!(missing_id, Some(missing));
    }
    assert_eq!(
        insert_dependency(&mut initial, start, start).await?,
        (None, None, None)
    );
    let (added, _, _) = insert_dependency(&mut initial, start, middle).await?;
    assert!(added.is_some());
    initial.commit().await?;

    let mut duplicate = first.begin().await?;
    let error = insert_dependency(&mut duplicate, start, middle)
        .await
        .expect_err("an existing dependency must be refused");
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::constraint),
        Some("issue_dependency_blocker_id_blocked_id_key")
    );
    duplicate.rollback().await?;

    let first_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut first)
        .await?;
    let second_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut second)
        .await?;
    let mut pending = first.begin().await?;
    let (added, _, _) = insert_dependency(&mut pending, middle, end).await?;
    assert!(added.is_some());
    let release_first = async {
        wait_for_graph_lock(&mut reader, first_pid, second_pid).await?;
        pending.commit().await?;
        Ok::<(), anyhow::Error>(())
    };
    let attempt_second = async {
        let mut transaction = second.begin().await?;
        let added = insert_dependency(&mut transaction, end, start).await?;
        transaction.commit().await?;
        Ok::<_, anyhow::Error>(added)
    };
    let (added, ()) = tokio::try_join!(attempt_second, release_first)?;
    assert_eq!(
        added,
        (None, None, None),
        "the second add would form a cycle"
    );
    let dependencies: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT blocker_id, blocked_id FROM tracker.issue_dependency")
            .fetch_all(&mut reader)
            .await?;
    assert_eq!(
        dependencies.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([(start, middle), (middle, end)])
    );
    Ok(())
}
