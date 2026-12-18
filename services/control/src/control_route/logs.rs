//! Read retained application diagnostics after project authorization.

use std::{path::Path, time::Instant};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use wamn_app::native_routes::{DeliveryError, Refusal, parse_route};
use wamn_identity_protocol::PrincipalId;
use wamn_log_event::{LogContext, Severity, emit};
use wamn_routes::{
    HostAttachment, host_operations as routes,
    host_wire::{DeclaredRefusal, LogReadRequest, LogReadResult},
};

use super::{ControlRoutes, invalid_input};
use crate::log_read::{Incomplete, Outcome, Query, Refusal as ReadRefusal};

const RESPONSE_LIMIT: &str = "response_limit";

fn utc(value: &str, field: &str) -> Result<DateTime<Utc>, Refusal> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .filter(|time| time.offset().local_minus_utc() == 0)
        .map(|time| time.to_utc())
        .ok_or_else(|| invalid_input(field))
}

fn query(input: &LogReadRequest, max_rows: u32) -> Result<Query<'_>, Refusal> {
    let start = utc(&input.start, "start")?;
    let end = utc(&input.end, "end")?;
    if end <= start {
        return Err(invalid_input("end"));
    }
    if !(1..=max_rows).contains(&input.row_limit) {
        return Err(invalid_input("row_limit"));
    }
    Ok(Query {
        project: input.project.as_str(),
        env: input.env.as_str(),
        app: input.app.as_str(),
        start,
        end,
        lowest: input.lowest.parse().map_err(|_| invalid_input("lowest"))?,
        connection_id: input.connection_id.as_deref(),
        trace_id: input.trace_id.as_deref(),
        run: input.run.as_deref(),
        row_limit: input.row_limit,
        retention: std::collections::BTreeMap::new(),
        now: Utc::now(),
    })
}

impl ControlRoutes<'_> {
    pub(super) async fn read_logs(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &Value,
    ) -> Result<Value, Refusal> {
        let started = Instant::now();
        let handlers = self.execution.handlers;
        let reader = &handlers.log_reader;
        let input = parse_route(&routes::LOG_READ, payload)?;
        let mut query = query(&input, reader.settings.max_rows)?;
        // Inactive applications and environments retain their history.
        let known: bool = self
            .read(caller, async |connection| {
                sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM registry.env_app
                     WHERE org=$1 AND project=$2 AND env=$3 AND app=$4)",
                )
                .bind(self.org.as_str())
                .bind(query.project)
                .bind(query.env)
                .bind(query.app)
                .fetch_one(connection)
                .await
                .map_err(anyhow::Error::from)
                .map_err(Refusal::from)
            })
            .await?;
        if !known {
            return Err(DeclaredRefusal::NotFound {
                field: json!("app"),
            }
            .into());
        }
        query.retention.clone_from(&handlers.retention);
        let mut files = 0;
        let outcome = reader
            .read_counted(
                Path::new("/work"),
                self.org.as_str(),
                handlers.log_store.as_ref(),
                &query,
                &mut files,
            )
            .await;
        let mut fields = outcome_fields(&outcome);
        fields.insert("caller".into(), json!(caller));
        fields.insert("files".into(), json!(files));
        fields.insert("duration_ms".into(), json!(started.elapsed().as_millis()));
        emit(
            Severity::Info,
            &LogContext {
                org: Some(self.org.as_str()),
                project: Some(query.project),
                env: Some(query.env),
                app: Some(query.app),
                operation: Some(attachment.route.operation.name()),
                ..Default::default()
            },
            "log.read",
            &fields,
        );
        let result = match outcome {
            Outcome::Rows(rows) => LogReadResult {
                rows,
                incomplete: None,
            },
            Outcome::Incomplete(rows, Incomplete::ResponseLimit) => LogReadResult {
                rows,
                incomplete: Some(RESPONSE_LIMIT),
            },
            Outcome::Refused(reason) => return Err(refusal(&reason)),
        };
        Ok(routes::LOG_READ
            .answer(result)
            .map_err(anyhow::Error::from)?)
    }
}

fn outcome_fields(outcome: &Outcome) -> serde_json::Map<String, Value> {
    let mut fields = serde_json::Map::new();
    let (status, count) = match outcome {
        Outcome::Rows(rows) => ("complete", rows.len()),
        Outcome::Incomplete(rows, Incomplete::ResponseLimit) => {
            fields.insert("incomplete".into(), json!(RESPONSE_LIMIT));
            ("incomplete", rows.len())
        }
        Outcome::Refused(reason) => {
            fields.insert("refusal".into(), json!(reason));
            ("refused", 0)
        }
    };
    fields.insert("outcome".into(), json!(status));
    fields.insert("rows".into(), json!(count));
    fields
}

fn refusal(reason: &ReadRefusal) -> Refusal {
    match reason {
        ReadRefusal::Busy => Refusal::Delivery(DeliveryError::Retry { after_ms: 1000 }),
        ReadRefusal::NoStore => DeclaredRefusal::NotFound {
            field: json!("log_store"),
        }
        .into(),
        ReadRefusal::NotFound => DeclaredRefusal::NotFound {
            field: json!("object"),
        }
        .into(),
        ReadRefusal::RangeLimit
        | ReadRefusal::FileLimit
        | ReadRefusal::ByteLimit
        | ReadRefusal::ResourceLimit => DeclaredRefusal::InvalidInput {
            field: json!("start"),
            message: Some(format!("{reason:?}: request a shorter time range")),
        }
        .into(),
        ReadRefusal::AccessDenied
        | ReadRefusal::StoreOther
        | ReadRefusal::Deadline
        | ReadRefusal::UnreadableObject
        | ReadRefusal::ChildFailure => Refusal::Delivery(DeliveryError::ExecutionFailed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log_read::Settings;
    use wamn_routes::host_wire::{CLI_RESPONSE_BYTES, outcome_element};

    #[test]
    fn log_event_reports_the_reason_without_row_content() {
        let refused = outcome_fields(&Outcome::Refused(ReadRefusal::NoStore));
        assert_eq!(refused["refusal"], "no_store");
        assert!(!refused.contains_key("incomplete"));

        let partial = Outcome::Incomplete(
            vec![json!({"message":"private"})],
            Incomplete::ResponseLimit,
        );
        let fields = outcome_fields(&partial);
        assert_eq!(fields["incomplete"], RESPONSE_LIMIT);
        assert_eq!(fields["rows"], 1);
        assert!(!fields.contains_key("refusal"));
        assert!(!serde_json::to_string(&fields).unwrap().contains("private"));
    }

    #[test]
    fn log_scope_time_severity_and_rows_are_validated() {
        let max = Settings::default().max_rows;
        let mut payload = json!({
            "project":"alpha", "env":"dev", "app":"orders",
            "start":"2026-12-18T00:00:00Z", "end":"2026-12-18T01:00:00+00:00",
            "lowest":"info", "row_limit":max,
            "connection_id":"external", "run":"run-1", "trace_id":"trace-1"
        });
        let input = parse_route(&routes::LOG_READ, &payload).unwrap();
        let valid = query(&input, max).unwrap();
        assert_eq!(valid.row_limit, max);
        assert_eq!(valid.connection_id, Some("external"));
        assert_eq!(valid.run, Some("run-1"));
        assert_eq!(valid.trace_id, Some("trace-1"));
        for (field, value) in [
            ("project", json!("bad name")),
            ("env", json!("bad name")),
            ("app", json!("bad name")),
            ("start", json!("yesterday")),
            ("end", json!("2026-12-18T06:00:00+03:00")),
            ("end", json!(input.start)),
            ("end", json!("2026-12-17T23:00:00Z")),
            ("lowest", json!("unknown")),
            ("row_limit", json!(0)),
            ("row_limit", json!(max + 1)),
        ] {
            let old = std::mem::replace(&mut payload[field], value);
            assert!(
                parse_route(&routes::LOG_READ, &payload)
                    .and_then(|input| query(&input, max).map(|_| ()))
                    .is_err(),
                "{field}"
            );
            payload[field] = old;
        }
    }

    #[test]
    fn maximum_encoded_rows_fit_the_cli_with_the_response_envelope() {
        let settings = Settings::default();
        let mut rows = vec![json!({"message":""}); settings.max_rows as usize];
        let extra = settings.response_bytes - serde_json::to_vec(&rows).unwrap().len();
        let count = rows.len();
        for (index, row) in rows.iter_mut().enumerate() {
            row["message"] = "x"
                .repeat(extra / count + usize::from(index < extra % count))
                .into();
        }
        assert_eq!(
            serde_json::to_vec(&rows).unwrap().len(),
            settings.response_bytes
        );
        let answer = routes::LOG_READ
            .answer(LogReadResult {
                rows,
                incomplete: Some(RESPONSE_LIMIT),
            })
            .unwrap();
        let envelope = outcome_element(None, Ok(answer));
        assert!(serde_json::to_vec(&envelope).unwrap().len() <= CLI_RESPONSE_BYTES);
    }
}
