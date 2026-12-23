//! Durable outgoing writes. Each configured connection sends one request at a time.
use crate::config::{ConnectionConfig, StoreAndForward, StoreConfig, WhenFull};
use crate::connection::{Connection, Delivery, bounded};
use crate::store::EdgeStore;
use chrono::{DateTime, SecondsFormat, Utc};

use serde_json::{Value, json};
use sqlx::Row as _;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify};
use tokio::time::{sleep, timeout};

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
}

#[derive(Debug)]
pub(crate) struct Pending {
    store: EdgeStore,
    max_bytes: u64,
    when_full: WhenFull,
    senders: HashMap<String, Sender>,
}

pub(crate) struct Saved {
    id: i64,
    created: String,
    pub method: String,
    pub path: String,
    pub body: String,
    pub headers: String,
    attempts: u32,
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

fn log_save_error(connection: &str, error: &anyhow::Error) {
    tracing::error!(connection, error=%format_args!("{error:#}"), "could not save request");
}

const USED_BYTES: &str = "SELECT (page_count-freelist_count)*page_size
    FROM pragma_page_count,pragma_freelist_count,pragma_page_size";

impl Pending {
    pub async fn new(
        store: EdgeStore,
        config: &StoreConfig,
        settings: &HashMap<String, ConnectionConfig>,
    ) -> anyhow::Result<Arc<Self>> {
        let mut senders: HashMap<_, _> = settings
            .iter()
            .filter(|(_, s)| s.store_and_forward().is_some())
            .map(|(name, _)| (name.to_owned(), Sender::default()))
            .collect();
        let counts: Vec<(String, i64)> =
            sqlx::query_as("SELECT connection,count(*) FROM pending_request GROUP BY connection")
                .fetch_all(store.pool())
                .await?;
        for (connection, count) in counts {
            senders.entry(connection).or_insert_with_key(|connection| {
                tracing::warn!(%connection, count, "stored requests have no sender");
                Sender::default()
            });
        }
        Ok(Arc::new(Self {
            store,
            max_bytes: config.max_bytes.get(),
            when_full: config.when_full,
            senders,
        }))
    }

    pub async fn status(&self) -> anyhow::Result<Value> {
        let mut result = json!({});
        for (name, sender) in &self.senders {
            let (waiting, oldest, failed): (i64, Option<String>, i64) = sqlx::query_as(
                "SELECT count(*) FILTER(WHERE failed=0),
                  min(created_at) FILTER(WHERE failed=0),
                  count(*) FILTER(WHERE failed=1)
            FROM pending_request WHERE failed IN (0,1) AND connection=?",
            )
            .bind(name)
            .fetch_one(self.store.pool())
            .await?;
            let state = sender.state.lock().await;
            result[name] = json!({
                "up": state.up.unwrap_or(false),
                "waiting": waiting,
                "oldest": oldest,
                "failed": failed,
                "lost": state.deleted + state.refused,
                "last_success": state.last_success,
                "last_error": state.last_error,
            });
        }
        Ok(result)
    }

    pub async fn save(
        self: &Arc<Self>,
        writes: crate::writes::Writes,
        name: String,
        method: String,
        path: String,
        headers: String,
        body: String,
    ) -> anyhow::Result<bool> {
        let transaction = async {
            let mut deleted = HashMap::<String, u64>::new();
            let mut tx = self.store.pool().begin().await?;

            let now = timestamp(Utc::now());
            let id = sqlx::query(
                "INSERT INTO pending_request
                 (connection,method,path,headers,body,created_at,next_attempt_at)
                 VALUES(?,?,?,?,?,?,?)",
            )
            .bind(&name)
            .bind(method)
            .bind(path)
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
                let removed = sqlx::query_scalar::<_, String>(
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
        .inspect_err(|error| log_save_error(&name, error))?;
        let Some((tx, deleted)) = transaction else {
            let mut state = self.senders[&name].state.lock().await;
            if state.refused == 0 {
                tracing::error!(connection=%name, "store full, request refused");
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
                .inspect_err(|error| log_save_error(&name, error))?;
            for (connection, count) in deleted {
                let sender = &pending.senders[&connection];
                let mut state = sender.state.lock().await;
                if state.deleted == 0 {
                    tracing::error!(%connection, count, "full store deleted requests");
                }
                state.deleted += count;
            }
            pending.senders[&name].ready.notify_one();
            Ok(true)
        })
        .await?
    }

    pub async fn run(&self, name: &str, connection: &Arc<Connection>, retry: &StoreAndForward) {
        let mut reconnect = retry.retry_wait_seconds;
        loop {
            if let Err(error) = self.step(name, connection, retry, &mut reconnect).await {
                tracing::warn!(connection=name,%error,"cannot process stored request");
                sleep(delay(retry.retry_wait_seconds)).await;
            }
        }
    }

    async fn step(
        &self,
        name: &str,
        connection: &Arc<Connection>,
        retry: &StoreAndForward,
        reconnect: &mut u32,
    ) -> anyhow::Result<()> {
        let sender = &self.senders[name];
        let pool = self.store.pool();
        let row = sqlx::query(
            "SELECT id,created_at,method,path,headers,body,attempts,next_attempt_at
             FROM pending_request WHERE failed=0 AND connection=?
             ORDER BY next_attempt_at,created_at,id LIMIT 1",
        )
        .bind(name)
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
        let saved = Saved {
            id: row.try_get(0)?,
            created: row.try_get(1)?,
            method: row.try_get(2)?,
            path: row.try_get(3)?,
            headers: row.try_get(4)?,
            body: row.try_get(5)?,
            attempts: row.try_get(6)?,
        };
        drop(row);
        let delivery = timeout(delay(retry.timeout_seconds), connection.deliver(&saved))
            .await
            .unwrap_or_else(|error| Delivery::Down(format!("request timeout: {error}")));
        let (status, body) = match delivery {
            Delivery::Answer(status, body) => (status, body),
            Delivery::Refused(reason) => {
                return self.record(name, &saved, retry, None, reason, None).await;
            }
            Delivery::Down(reason) => {
                {
                    let mut state = sender.state.lock().await;
                    if state.up != Some(false) {
                        tracing::warn!(connection=name,%reason,"connection down");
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
                sleep(delay(*reconnect)).await;
                *reconnect = reconnect
                    .saturating_mul(2)
                    .min(retry.max_reconnect_wait_seconds);
                return Ok(());
            }
        };
        *reconnect = retry.retry_wait_seconds;
        {
            let mut state = sender.state.lock().await;
            if state.up == Some(false) {
                tracing::info!(connection = name, "connection restored");
            }
            state.up = Some(true);
        }
        let response = serde_json::from_slice::<Value>(&body).unwrap_or_default();
        if (200..300).contains(&status) && accepted(&saved.body, &response)? {
            sqlx::query("DELETE FROM pending_request WHERE id=? AND created_at=?")
                .bind(saved.id)
                .bind(&saved.created)
                .execute(pool)
                .await?;
            sender.state.lock().await.last_success = Some(timestamp(Utc::now()));
            return Ok(());
        }
        let (message, code) = failure(status, &response);
        self.record(name, &saved, retry, Some(status), message, code)
            .await
    }

    async fn record(
        &self,
        name: &str,
        saved: &Saved,
        retry: &StoreAndForward,
        status: Option<u16>,
        message: String,
        code: Option<String>,
    ) -> anyhow::Result<()> {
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
        self.senders[name].state.lock().await.last_error = Some(summary);
        if changed > 0 {
            let path = saved.path.split('?').next().unwrap_or_default();
            if failed {
                tracing::error!(
                    id = saved.id,
                    connection = name,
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
                    connection = name,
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
        let pending = Pending::new(store, &config.store, &config.connection)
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
                        "readings".into(),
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
                    .step("readings", &connection, &retry, &mut reconnect)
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
            max_bytes: u64::try_from(initial).unwrap() + 100_000,
            when_full: WhenFull::RefuseNew,
        });
        let save = async |pending: &Arc<Pending>, id: &str, size: usize| {
            let body = json!([{"request_id":id,"value":"x".repeat(size)}]).to_string();
            pending
                .save(
                    crate::writes::Writes::default(),
                    "readings".into(),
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
