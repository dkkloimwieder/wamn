//! Durable outgoing writes and topic messages.
//!
//! Each configured connection sends one request at a time. The topic messages of the device
//! have one more sender.
use crate::config::{ConnectionConfig, StoreAndForward, StoreConfig, WhenFull};
use crate::connection::bounded;
use crate::store::EdgeStore;
use chrono::{DateTime, SecondsFormat, Utc};

use serde_json::{Value, json};
use sqlx::Row as _;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify};
use tokio::time::{Instant, sleep};

#[derive(Debug, Default)]
struct State {
    up: Option<bool>,
    last_success: Option<String>,
    last_error: Option<String>,
    deleted: u64,
    refused: u64,
}

#[derive(Debug, Default)]
struct Sender {
    state: Mutex<State>,
    ready: Notify,
    retry: Notify,
}

#[derive(Debug)]
pub(crate) struct Pending {
    store: EdgeStore,
    max_bytes: u64,
    when_full: WhenFull,
    /// The senders of the connections by name.
    senders: HashMap<String, Sender>,
    /// The sender of the topic messages. Their rows have no connection.
    topics: Option<Sender>,
}

/// One stored row. The path of a topic message is its complete NATS subject.
pub(crate) struct Saved {
    id: i64,
    created: String,
    pub method: String,
    pub path: String,
    pub body: String,
    pub headers: String,
    attempts: u32,
}

/// Where a sender sends its rows.
pub(crate) trait Destination: Sync {
    /// Make one attempt and give its result before `limit`. The attempt can take the body.
    fn deliver(&self, row: &mut Saved, limit: Instant) -> impl Future<Output = Delivery> + Send;

    /// Wait until a lost connection comes up after this call. Without it, only the time counts.
    fn restored(&self) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }
}

/// The result of one attempt.
pub(crate) enum Delivery {
    /// The destination answered. A refusal counts as one attempt.
    Answer(Result<(), Refusal>),
    /// The edge cannot send the row. This counts as one attempt.
    Refused(String),
    /// No answer. This counts no attempt.
    Down(String),
}

/// Why a destination or the edge refused a row.
pub(crate) struct Refusal {
    /// The HTTP status.
    pub status: Option<u16>,
    pub message: String,
    pub code: Option<String>,
}

pub(crate) fn valid_write(body: &str) -> bool {
    serde_json::from_str::<Vec<Value>>(body).is_ok_and(|request_elements| {
        let mut ids = HashSet::new();
        !request_elements.is_empty()
            && request_elements.iter().all(|element| {
                element["request_id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty() && ids.insert(id))
            })
    })
}

pub(crate) fn timestamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn delay(seconds: u32) -> Duration {
    Duration::from_secs(seconds.into())
}

/// The path without its query. Logs contain no query.
fn log_path(path: &str) -> &str {
    path.split('?').next().unwrap_or_default()
}

fn log_save_error(connection: Option<&str>, path: &str, error: &anyhow::Error) {
    tracing::error!(
        connection,
        path = log_path(path),
        error=%format_args!("{error:#}"),
        "could not save request"
    );
}

const USED_BYTES: &str = "SELECT (page_count-freelist_count)*page_size
    FROM pragma_page_count,pragma_freelist_count,pragma_page_size";

impl Pending {
    pub async fn new(
        store: EdgeStore,
        config: &StoreConfig,
        settings: &HashMap<String, ConnectionConfig>,
        save_topics: bool,
    ) -> anyhow::Result<Arc<Self>> {
        let mut senders: HashMap<_, _> = settings
            .iter()
            .filter(|(_, s)| s.store_and_forward().is_some())
            .map(|(name, _)| (name.to_owned(), Sender::default()))
            .collect();
        let mut topics = save_topics.then(Sender::default);
        let counts: Vec<(Option<String>, i64)> =
            sqlx::query_as("SELECT connection,count(*) FROM pending_request GROUP BY connection")
                .fetch_all(store.pool())
                .await?;
        for (connection, count) in counts {
            if let Some(connection) = connection {
                senders.entry(connection).or_insert_with_key(|connection| {
                    tracing::warn!(%connection, count, "stored requests have no sender");
                    Sender::default()
                });
            } else {
                topics.get_or_insert_with(|| {
                    tracing::warn!(count, "stored topic messages have no sender");
                    Sender::default()
                });
            }
        }
        Ok(Arc::new(Self {
            store,
            max_bytes: config.max_bytes.get(),
            when_full: config.when_full,
            senders,
            topics,
        }))
    }

    /// The sender of one connection, or without a name the sender of the topic messages.
    fn sender(&self, connection: Option<&str>) -> &Sender {
        match connection {
            Some(name) => &self.senders[name],
            None => self.topics.as_ref().expect("topic messages have a sender"),
        }
    }

    pub(crate) async fn requests(
        &self,
        command: crate::requests::Command,
    ) -> anyhow::Result<crate::requests::Answer> {
        crate::requests::execute(command, &self.store, |connection| {
            let sender = self.sender(connection);
            sender.ready.notify_one();
            sender.retry.notify_waiters();
        })
        .await
    }

    /// The state of each connection by name.
    pub async fn status(&self) -> anyhow::Result<Value> {
        let mut result = json!({});
        for (name, sender) in &self.senders {
            result[name] = self.sender_status(Some(name), sender).await?;
        }
        Ok(result)
    }

    /// The state of the topic messages. None means that the edge saves none and holds none.
    pub async fn topics_status(&self) -> anyhow::Result<Option<Value>> {
        match &self.topics {
            Some(sender) => self.sender_status(None, sender).await.map(Some),
            None => Ok(None),
        }
    }

    /// The state of one sender. Without a connection, it is the sender of the topic messages.
    async fn sender_status(
        &self,
        connection: Option<&str>,
        sender: &Sender,
    ) -> anyhow::Result<Value> {
        let (waiting, oldest, failed): (i64, Option<String>, i64) = sqlx::query_as(
            "SELECT count(*) FILTER(WHERE failed=0),
                  min(created_at) FILTER(WHERE failed=0),
                  count(*) FILTER(WHERE failed=1)
            FROM pending_request WHERE failed IN (0,1) AND connection IS ?",
        )
        .bind(connection)
        .fetch_one(self.store.pool())
        .await?;
        let state = sender.state.lock().await;
        Ok(json!({
            "up": state.up.unwrap_or(false),
            "waiting": waiting,
            "oldest": oldest,
            "failed": failed,
            "lost": state.deleted + state.refused,
            "last_success": state.last_success,
            "last_error": state.last_error,
        }))
    }

    /// Commit one row. A topic message has no connection. False means that the store is full.
    pub async fn save(
        self: &Arc<Self>,
        writes: crate::writes::Writes,
        connection: Option<String>,
        method: String,
        path: String,
        headers: String,
        body: String,
    ) -> anyhow::Result<bool> {
        let transaction = async {
            let mut deleted = HashMap::<Option<String>, u64>::new();
            let mut tx = self.store.pool().begin().await?;

            let now = timestamp(Utc::now());
            let id = sqlx::query(
                "INSERT INTO pending_request
                 (connection,method,path,headers,body,created_at,next_attempt_at)
                 VALUES(?,?,?,?,?,?,?)",
            )
            .bind(&connection)
            .bind(method)
            .bind(&path)
            .bind(headers)
            .bind(body)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await?
            .last_insert_rowid();
            loop {
                let used: i64 = sqlx::query_scalar(USED_BYTES).fetch_one(&mut *tx).await?;
                if u64::try_from(used)? <= self.max_bytes {
                    break;
                }
                if self.when_full == WhenFull::RefuseNew {
                    return anyhow::Ok(None);
                }
                let removed = sqlx::query_scalar::<_, Option<String>>(
                    "DELETE FROM pending_request WHERE id=coalesce(
                        (SELECT min(id) FROM pending_request WHERE failed=1 AND id<>?1),
                        (SELECT min(id) FROM pending_request WHERE id<>?1))
                     RETURNING connection",
                )
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(connection) = removed else {
                    return anyhow::Ok(None);
                };
                *deleted.entry(connection).or_default() += 1;
            }
            Ok(Some((tx, deleted)))
        }
        .await
        .inspect_err(|error| log_save_error(connection.as_deref(), &path, error))?;
        let Some((tx, deleted)) = transaction else {
            let mut state = self.sender(connection.as_deref()).state.lock().await;
            if state.refused == 0 {
                tracing::error!(
                    connection,
                    path = log_path(&path),
                    "store full, request refused"
                );
            }
            state.refused += 1;
            return Ok(false);
        };
        let pending = Arc::clone(self);
        tokio::spawn(async move {
            writes.begin()?;
            tx.commit()
                .await
                .inspect_err(|_| writes.unsent())
                .map_err(anyhow::Error::from)
                .inspect_err(|error| log_save_error(connection.as_deref(), &path, error))?;
            for (connection, count) in deleted {
                let sender = pending.sender(connection.as_deref());
                let mut state = sender.state.lock().await;
                if state.deleted == 0 {
                    if connection.is_some() {
                        tracing::error!(connection, count, "full store deleted requests");
                    } else {
                        tracing::error!(count, "full store deleted topic messages");
                    }
                }
                state.deleted += count;
            }
            pending.sender(connection.as_deref()).ready.notify_one();
            Ok(true)
        })
        .await?
    }

    /// Send the rows of one connection, or without a name the topic messages.
    pub async fn run(
        &self,
        connection: Option<&str>,
        destination: &impl Destination,
        retry: &StoreAndForward,
    ) {
        let mut reconnect = retry.retry_wait_seconds;
        loop {
            if let Err(error) = self
                .step(connection, destination, retry, &mut reconnect)
                .await
            {
                tracing::warn!(connection,%error,"cannot process stored request");
                sleep(delay(retry.retry_wait_seconds)).await;
            }
        }
    }

    async fn step(
        &self,
        connection: Option<&str>,
        destination: &impl Destination,
        retry: &StoreAndForward,
        reconnect: &mut u32,
    ) -> anyhow::Result<()> {
        let sender = self.sender(connection);
        let retried = sender.retry.notified();
        let pool = self.store.pool();
        let row = sqlx::query(
            "SELECT id,created_at,method,path,headers,body,attempts,next_attempt_at
             FROM pending_request WHERE failed=0 AND connection IS ?
             ORDER BY next_attempt_at,created_at,id LIMIT 1",
        )
        .bind(connection)
        .fetch_optional(pool)
        .await?;
        let Some(row) = row else {
            sender.ready.notified().await;
            return Ok(());
        };
        let next = row.try_get::<&str, _>(7)?.parse::<DateTime<Utc>>()?;
        let max_wait = delay(retry.max_retry_wait_seconds);
        if let Ok(wait) = (next - Utc::now()).to_std()
            && !wait.is_zero()
            && wait <= max_wait
        {
            drop(row);
            tokio::select! {
                () = sleep(wait) => (),
                () = sender.ready.notified() => (),
            }
            return Ok(());
        }
        let mut saved = Saved {
            id: row.try_get(0)?,
            created: row.try_get(1)?,
            method: row.try_get(2)?,
            path: row.try_get(3)?,
            headers: row.try_get(4)?,
            body: row.try_get(5)?,
            attempts: row.try_get(6)?,
        };
        drop(row);
        let limit = Instant::now() + delay(retry.timeout_seconds);
        // The connection can come up during the attempt.
        let restored = destination.restored();
        let answer = match destination.deliver(&mut saved, limit).await {
            Delivery::Answer(answer) => answer,
            Delivery::Refused(message) => {
                let refusal = Refusal {
                    status: None,
                    message,
                    code: None,
                };
                return self.record(connection, &saved, retry, refusal).await;
            }
            Delivery::Down(reason) => {
                {
                    let mut state = sender.state.lock().await;
                    if state.up != Some(false) {
                        tracing::warn!(
                            id = saved.id,
                            connection,
                            path = log_path(&saved.path),
                            %reason,
                            "connection down"
                        );
                    }
                    state.up = Some(false);
                    state.last_error = Some(reason.clone());
                }
                sqlx::query("UPDATE pending_request SET last_error=? WHERE id=? AND created_at=?")
                    .bind(reason)
                    .bind(saved.id)
                    .bind(&saved.created)
                    .execute(pool)
                    .await?;
                tokio::select! {
                    () = sleep(delay(*reconnect)) => {
                        *reconnect = reconnect
                            .saturating_mul(2)
                            .min(retry.max_reconnect_wait_seconds);
                    }
                    () = retried => *reconnect = retry.retry_wait_seconds,
                    () = restored => *reconnect = retry.retry_wait_seconds,
                }
                return Ok(());
            }
        };
        *reconnect = retry.retry_wait_seconds;
        {
            let mut state = sender.state.lock().await;
            if state.up == Some(false) {
                tracing::info!(
                    id = saved.id,
                    connection,
                    path = log_path(&saved.path),
                    "connection restored"
                );
            }
            state.up = Some(true);
        }
        if let Err(refusal) = answer {
            return self.record(connection, &saved, retry, refusal).await;
        }
        sqlx::query("DELETE FROM pending_request WHERE id=? AND created_at=?")
            .bind(saved.id)
            .bind(&saved.created)
            .execute(pool)
            .await?;
        sender.state.lock().await.last_success = Some(timestamp(Utc::now()));
        Ok(())
    }

    async fn record(
        &self,
        connection: Option<&str>,
        saved: &Saved,
        retry: &StoreAndForward,
        refusal: Refusal,
    ) -> anyhow::Result<()> {
        let Refusal {
            status,
            message,
            code,
        } = refusal;
        let pool = self.store.pool();
        let attempts = saved.attempts.saturating_add(1);
        let failed = attempts >= retry.max_attempts;
        let seconds = retry
            .retry_wait_seconds
            .saturating_mul(1u32.checked_shl(saved.attempts).unwrap_or(u32::MAX))
            .min(retry.max_retry_wait_seconds);
        let next = timestamp(Utc::now() + chrono::Duration::seconds(seconds.into()));
        let changed = sqlx::query(
            "UPDATE pending_request SET failed=?, attempts=?, next_attempt_at=?, last_error=?
            WHERE id=? AND created_at=?",
        )
        .bind(failed)
        .bind(attempts)
        .bind(next)
        .bind(&message)
        .bind(saved.id)
        .bind(&saved.created)
        .execute(pool)
        .await?
        .rows_affected();
        let mut summary = status.map_or_else(|| message, |status| format!("HTTP {status}"));
        if let Some(code) = &code {
            summary.push(' ');
            summary.push_str(code);
        }
        self.sender(connection).state.lock().await.last_error = Some(summary);
        if changed > 0 {
            let path = log_path(&saved.path);
            if failed {
                tracing::error!(
                    id = saved.id,
                    connection,
                    method = saved.method,
                    path,
                    attempts,
                    status,
                    code,
                    "request failed"
                );
            } else {
                tracing::warn!(
                    id = saved.id,
                    connection,
                    method = saved.method,
                    path,
                    attempts,
                    status,
                    code,
                    "request will retry"
                );
            }
        }
        Ok(())
    }
}

/// Read one HTTP answer to a saved write.
pub(crate) fn read_answer(status: u16, body: &[u8], saved: &Saved) -> Result<(), Refusal> {
    let response = serde_json::from_slice::<Value>(body).unwrap_or_default();
    // The sender read the saved body before it sent the write.
    if (200..300).contains(&status) && accepted(&saved.body, &response).unwrap_or(false) {
        return Ok(());
    }
    let (message, code) = failure(status, &response);
    Err(Refusal {
        status: Some(status),
        message,
        code,
    })
}

fn accepted(body: &str, response: &Value) -> anyhow::Result<bool> {
    let request_elements: Vec<Value> = serde_json::from_str(body)?;
    let Some(answers) = response.as_array() else {
        return Ok(false);
    };
    let ids: std::collections::HashSet<_> = answers
        .iter()
        .filter(|answer| answer.get("value").is_some())
        .filter_map(|answer| answer["request_id"].as_str())
        .collect();
    Ok(request_elements.iter().all(|element| {
        element["request_id"]
            .as_str()
            .is_some_and(|id| ids.contains(id))
    }))
}

fn failure(status: u16, response: &Value) -> (String, Option<String>) {
    let error = response
        .get("error")
        .or_else(|| {
            response
                .as_array()?
                .iter()
                .find_map(|element| element.get("error"))
        })
        .unwrap_or(response);
    let Some(code) = error["code"].as_str().filter(|code| {
        !code.is_empty()
            && code.len() <= 64
            && code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    }) else {
        return (format!("HTTP {status}"), None);
    };
    let detail = json!({"code":code,"detail":error["detail"]});
    (
        bounded(format!("HTTP {status} {detail}")),
        Some(code.to_owned()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Connection;

    #[test]
    fn writes_require_request_ids_and_answers_for_every_id() {
        for invalid in [
            "{}",
            "[]",
            r#"[{"request_id":""}]"#,
            r#"[{"request_id":2}]"#,
            r#"[{"request_id":"a"},{"request_id":"a"}]"#,
            "[{}]",
            r#"[["id"]]"#,
        ] {
            assert!(!valid_write(invalid));
        }
        let body = r#"[{"request_id":"a"},{"request_id":"b"}]"#;
        assert!(valid_write(body));
        let mut answer = json!([{"request_id":"b","value":{}},{"request_id":"a","error":{}}]);
        assert!(!accepted(body, &answer).unwrap());
        answer[1] = json!({"request_id":"a","value":{}});
        assert!(accepted(body, &answer).unwrap());
    }

    #[test]
    fn only_short_ascii_error_codes_reach_status_and_logs() {
        for code in ["bad code", "a/b", "é", &"x".repeat(65)] {
            let response = json!({"error":{"code":code,"detail":{"field":"label"}}});
            assert_eq!(failure(400, &response), (String::from("HTTP 400"), None));
        }
        let code = "A_9.".repeat(16);
        let (_, visible) = failure(400, &json!([{"error":{"code":code}}]));
        assert_eq!(visible, Some(code));
    }

    #[tokio::test]
    async fn local_refusals_count_and_a_backward_clock_step_cannot_strand_retries() {
        let directory = tempfile::tempdir().unwrap();
        let token = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(token.path(), "x".repeat(2048)).unwrap();
        let mut config =
            toml::from_str::<crate::EdgeConfig>(include_str!("../edge.example.toml")).unwrap();
        let store = EdgeStore::open(directory.path().join("edge.db"))
            .await
            .unwrap();
        let pending = Pending::new(store, &config.store, &config.connection, false)
            .await
            .unwrap();
        let ConnectionConfig::Http(mut settings) = config.connection.remove("readings").unwrap()
        else {
            panic!("expected HTTP")
        };
        settings.token_file = Some(token.path().into());
        let mut retry = settings.store_and_forward.take().unwrap();
        retry.max_attempts = 2;
        let connection = Arc::new(Connection::new(settings).unwrap());
        // The headers fit until the sender adds the token.
        let headers = json!([["x-data", "a".repeat(31 * 1024)]]).to_string();
        for value in [headers, "invalid JSON".into()] {
            assert!(
                pending
                    .save(
                        crate::writes::Writes::default(),
                        Some("readings".into()),
                        "POST".into(),
                        "/counter/create".into(),
                        value,
                        r#"[{"request_id":"r"}]"#.into()
                    )
                    .await
                    .unwrap()
            );
        }
        let pool = pending.store.pool();
        let mut reconnect = retry.retry_wait_seconds;
        for attempt in 1..=2 {
            if attempt == 2 {
                // Simulate a clock correction between scheduling and selecting the retry.
                sqlx::query("UPDATE pending_request SET next_attempt_at=?")
                    .bind(timestamp(Utc::now() + chrono::Duration::days(365)))
                    .execute(pool)
                    .await
                    .unwrap();
            }
            for _ in 0..2 {
                pending
                    .step(Some("readings"), &connection, &retry, &mut reconnect)
                    .await
                    .unwrap();
            }
            let rows: Vec<(i64, bool)> =
                sqlx::query_as("SELECT attempts,failed FROM pending_request ORDER BY id")
                    .fetch_all(pool)
                    .await
                    .unwrap();
            assert_eq!(rows, [(attempt, attempt == 2); 2]);
        }
    }

    async fn save_topic(pending: &Arc<Pending>) {
        let saved = pending
            .save(
                crate::writes::Writes::default(),
                None,
                "publish".into(),
                "sample.reading".into(),
                "[]".into(),
                "{}".into(),
            )
            .await
            .unwrap();
        assert!(saved);
    }

    async fn topics_store(directory: &tempfile::TempDir) -> (EdgeStore, StoreConfig) {
        let path = directory.path().join("edge.db");
        let store = EdgeStore::open(&path).await.unwrap();
        let config = toml::from_str(&format!("db='{}'", path.display())).unwrap();
        (store, config)
    }

    #[tokio::test]
    async fn topic_messages_and_a_connection_of_any_name_count_apart() {
        let directory = tempfile::tempdir().unwrap();
        let (store, config) = topics_store(&directory).await;
        let example =
            toml::from_str::<crate::EdgeConfig>(include_str!("../edge.example.toml")).unwrap();
        let names = ["", "platform", "topics"];
        let settings = names
            .map(|name| (name.to_owned(), example.connection["readings"].clone()))
            .into();
        let pending = Pending::new(store, &config, &settings, true).await.unwrap();
        for name in names {
            let saved = pending
                .save(
                    crate::writes::Writes::default(),
                    Some(name.into()),
                    "POST".into(),
                    "/counter/create".into(),
                    "[]".into(),
                    "[]".into(),
                )
                .await
                .unwrap();
            assert!(saved);
        }
        for _ in 0..2 {
            save_topic(&pending).await;
        }
        let topics = pending.topics_status().await.unwrap().unwrap();
        assert_eq!(topics["waiting"], 2);
        let connections = pending.status().await.unwrap();
        assert_eq!(connections.as_object().unwrap().len(), names.len());
        for name in names {
            assert_eq!(connections[name]["waiting"], 1, "{name:?}");
        }
    }

    #[tokio::test]
    async fn only_a_refusal_of_a_topic_message_counts_as_an_attempt() {
        /// Gives one fixed result, because only a server gives a real refusal.
        struct Fixed(fn() -> Delivery);
        impl Destination for Fixed {
            fn deliver(&self, _: &mut Saved, _: Instant) -> impl Future<Output = Delivery> + Send {
                std::future::ready((self.0)())
            }
        }
        let down = || Delivery::Down("disconnected".into());
        let refused = || {
            Delivery::Answer(Err(Refusal {
                status: None,
                message: "refused".into(),
                code: None,
            }))
        };
        let directory = tempfile::tempdir().unwrap();
        let (store, config) = topics_store(&directory).await;
        let pending = Pending::new(store, &config, &HashMap::new(), true)
            .await
            .unwrap();
        save_topic(&pending).await;
        // Without waits, each step makes one attempt.
        let retry = StoreAndForward {
            max_attempts: 2,
            retry_wait_seconds: 0,
            max_retry_wait_seconds: 0,
            max_reconnect_wait_seconds: 0,
            timeout_seconds: 5,
        };
        let results: [(fn() -> Delivery, _); 4] = [
            (down, (0, false)),
            (refused, (1, false)),
            (down, (1, false)),
            (refused, (2, true)),
        ];
        for (result, expected) in results {
            pending
                .step(None, &Fixed(result), &retry, &mut 0)
                .await
                .unwrap();
            let row: (i64, bool) = sqlx::query_as("SELECT attempts,failed FROM pending_request")
                .fetch_one(pending.store.pool())
                .await
                .unwrap();
            assert_eq!(row, expected);
        }
        let status = pending.topics_status().await.unwrap().unwrap();
        assert_eq!(
            (&status["waiting"], &status["failed"]),
            (&json!(0), &json!(1))
        );
    }

    #[tokio::test]
    async fn full_store_refuses_or_removes_failed_requests_first_and_rolls_back_if_too_large() {
        let directory = tempfile::tempdir().unwrap();
        let store = EdgeStore::open(directory.path().join("edge.db"))
            .await
            .unwrap();
        let initial: i64 = sqlx::query_scalar(
            "SELECT page_count*page_size
             FROM pragma_page_count,pragma_page_size",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        let mut pending = Arc::new(Pending {
            store,
            senders: HashMap::from([("readings".into(), Sender::default())]),
            topics: None,
            max_bytes: u64::try_from(initial).unwrap() + 100_000,
            when_full: WhenFull::RefuseNew,
        });
        let save = async |pending: &Arc<Pending>, id: &str, size: usize| {
            let body = json!([{"request_id":id,"value":"x".repeat(size)}]).to_string();
            pending
                .save(
                    crate::writes::Writes::default(),
                    Some("readings".into()),
                    "POST".into(),
                    format!("/{id}"),
                    "[]".into(),
                    body,
                )
                .await
                .unwrap()
        };
        assert!(save(&pending, "waiting", 40_000).await);
        assert!(save(&pending, "failed", 40_000).await);
        sqlx::query("UPDATE pending_request SET failed=1 WHERE path='/failed'")
            .execute(pending.store.pool())
            .await
            .unwrap();
        assert!(!save(&pending, "new", 40_000).await);
        assert_eq!(pending.status().await.unwrap()["readings"]["lost"], 1);
        Arc::get_mut(&mut pending).unwrap().when_full = WhenFull::DeleteOldest;
        assert!(!save(&pending, "oversize", 110_000).await);
        assert!(save(&pending, "new", 40_000).await);
        let paths: Vec<String> = sqlx::query_scalar("SELECT path FROM pending_request ORDER BY id")
            .fetch_all(pending.store.pool())
            .await
            .unwrap();
        assert_eq!(paths, ["/waiting", "/new"]);
        assert_eq!(pending.status().await.unwrap()["readings"]["lost"], 3);

        let used: i64 = sqlx::query_scalar(USED_BYTES)
            .fetch_one(pending.store.pool())
            .await
            .unwrap();
        Arc::get_mut(&mut pending).unwrap().max_bytes = u64::try_from(used).unwrap();
        assert!(save(&pending, "small", 1).await);
        assert_eq!(pending.status().await.unwrap()["readings"]["lost"], 3);
    }
}
