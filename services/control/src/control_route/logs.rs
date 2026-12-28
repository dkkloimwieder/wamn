//! Read retained application diagnostics after project authorization.

use std::{path::Path, time::Instant};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use wamn_app::native_routes::{DeliveryError, Refusal, parse_route};
use wamn_authentication::authorization::principal_grants;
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

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum AccessRefusal {
    UnknownProject,
    UnknownEnv,
    NoAccess,
    NoLogin,
    InactiveUser,
    NoGrant,
}

async fn project_log_access(
    client: &mut sqlx::PgConnection,
    caller: &PrincipalId,
    attachment: &HostAttachment,
) -> Result<Option<AccessRefusal>, Refusal> {
    let mut transaction = wamn_identity::identity::transaction::read_connection(client, caller)
        .await
        .map_err(anyhow::Error::from)?;
    let grants = principal_grants(&mut transaction, caller)
        .await
        .map_err(anyhow::Error::from)?;
    transaction.commit().await.map_err(anyhow::Error::from)?;
    if grants.present && !grants.active {
        return Ok(Some(AccessRefusal::InactiveUser));
    }
    let allowed = grants
        .roles
        .values()
        .any(|permissions| permissions.contains(&attachment.reference));
    Ok((!allowed).then_some(AccessRefusal::NoGrant))
}

impl ControlRoutes<'_> {
    fn log_event(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        input: &LogReadRequest,
        started: Instant,
        files: usize,
        mut fields: serde_json::Map<String, Value>,
    ) {
        fields.insert("caller".into(), json!(caller));
        fields.insert("files".into(), json!(files));
        fields.insert("duration_ms".into(), json!(started.elapsed().as_millis()));
        emit(
            Severity::Info,
            &LogContext {
                org: Some(self.org.as_str()),
                project: Some(input.project.as_str()),
                env: Some(input.env.as_str()),
                app: Some(input.app.as_str()),
                operation: Some(attachment.route.operation.name()),
                ..Default::default()
            },
            "log.read",
            &fields,
        );
    }

    pub(super) async fn admits_logs(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &Value,
    ) -> Result<bool, Refusal> {
        let started = Instant::now();
        let input = parse_route(&routes::LOG_READ, payload)?;
        let mut control = self.read_transaction(caller).await?;
        if self
            .admits(
                &mut control,
                caller,
                super::Admission::Envs(&input.project, &input.env, None),
            )
            .await?
        {
            control.commit().await.map_err(anyhow::Error::from)?;
            return Ok(true);
        }
        let access = sqlx::query_as::<_, (bool, bool)>(
            "SELECT EXISTS (SELECT FROM registry.project_env
                WHERE org=p.org AND project=p.id AND env=$3),
                identity.has_project_access($4, p.org, $3, p.id)
             FROM registry.project p JOIN registry.org o ON o.id=p.org
             WHERE p.org=$1 AND p.id=$2 AND p.active AND o.active",
        )
        .bind(self.org.as_str())
        .bind(input.project.as_str())
        .bind(input.env.as_str())
        .bind(uuid::Uuid::from(*caller))
        .fetch_optional(&mut *control)
        .await
        .map_err(anyhow::Error::from)?;
        control.commit().await.map_err(anyhow::Error::from)?;
        let refusal = match access {
            None => Some(AccessRefusal::UnknownProject),
            Some((false, _)) => Some(AccessRefusal::UnknownEnv),
            Some((true, false)) => Some(AccessRefusal::NoAccess),
            Some((true, true)) => self.log_grant(attachment, caller, &input).await?,
        };
        let Some(reason) = refusal else {
            return Ok(true);
        };
        let mut fields = serde_json::Map::new();
        fields.insert("outcome".into(), json!("refused"));
        fields.insert("refusal".into(), json!(reason));
        fields.insert("rows".into(), json!(0));
        self.log_event(attachment, caller, &input, started, 0, fields);
        Ok(false)
    }

    async fn log_grant(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        input: &LogReadRequest,
    ) -> Result<Option<AccessRefusal>, Refusal> {
        let Ok(login) = self.login(&input.project, &input.env).await else {
            return Ok(Some(AccessRefusal::NoLogin));
        };
        let mut client = wamn_postgres::connect(login).await?;
        project_log_access(&mut client, caller, attachment).await
    }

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
        let fields = outcome_fields(&outcome);
        self.log_event(attachment, caller, &input, started, files, fields);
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

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn dev_admin_can_read_logs_only_in_dev() -> anyhow::Result<()> {
        let fixture = crate::host_route::tests::environments::Environments::start().await?;
        for env in ["dev", "prod"] {
            let (status, body) = fixture
                .dev_read(
                    "log/read",
                    json!({
                        "project":"alpha", "env":env, "app":"orders",
                        "start":"2026-12-18T00:00:00Z", "end":"2026-12-18T01:00:00Z",
                        "lowest":"info", "row_limit":1
                    }),
                )
                .await?;
            if env == "dev" {
                assert_eq!(status, 200);
                assert_eq!(body[0]["error"]["code"], "not_found");
            } else {
                assert_eq!(status, 403);
                assert_eq!(body["error"]["code"], "permission-denied");
            }
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn log_read_uses_current_grants_in_the_requested_environment() -> anyhow::Result<()> {
        use crate::host_route::tests::{
            control_issuer, control_sessions, request, serve_control_http,
        };
        use tracing_subscriber::prelude::*;
        use wamn_authentication::administration::{GrantAuthority, GrantChange, mutate_grant};
        use wamn_identity::identity::{create_or_reuse_user, org};
        use wamn_identity_protocol::records::MemberGrants;
        use wamn_postgres::provisioning_transaction::provisioning_transaction;
        use wamn_routes::{HostOperation, HostRouteSet};
        use wamn_test_infrastructure::database;

        let (_, logs) = HostRouteSet::Control
            .attachments()
            .find(|(_, route)| route.route.operation == HostOperation::LogRead)
            .expect("log.read control route");
        let key = "acme--dev--alpha".parse()?;
        let system = database::system().await?;
        let mut admin = system.admin().await?;
        let org = "acme".parse()?;
        let project = "alpha".parse()?;
        let env = "dev".parse()?;
        let mut seed = provisioning_transaction(&mut admin).await?;
        sqlx::raw_sql(
            "INSERT INTO registry.project (org, id) VALUES ('acme', 'alpha');
             SELECT registry.provision_env('acme', 'dev');
             INSERT INTO registry.project_env (org, env, project, instance_suffix)
               VALUES ('acme', 'dev', 'alpha', 'a1b2c3d4');",
        )
        .execute(&mut *seed)
        .await?;
        let caller = create_or_reuse_user(&mut seed, "reader@example.invalid", "Reader")
            .await?
            .principal_id;
        org::invite_member(&mut seed, &caller, &org, &MemberGrants::default()).await?;
        org::grant_member(&mut seed, &caller, &org, &project, &env).await?;
        org::grant_project_admin(&mut seed, &caller, &org, &project, &env).await?;
        seed.commit().await?;

        let user = uuid::Uuid::from(caller);
        let dev = database::project().await?;
        let prod = database::project().await?;
        let beta = database::project().await?;
        for project in [&dev, &prod, &beta] {
            let mut client = project.admin().await?;
            let mut seed = provisioning_transaction(&mut client).await?;
            sqlx::query(
                r#"INSERT INTO platform."user" (id, issuer, sub, type, email)
                VALUES ($1, 'https://reader.invalid', 'reader', 'user', 'reader@example.invalid')"#,
            )
            .bind(user)
            .execute(&mut *seed)
            .await?;
            sqlx::raw_sql(
                "INSERT INTO platform.role (name) VALUES ('reader'), ('admin');
                INSERT INTO platform.user_role (user_id, role_name)
                SELECT id, 'reader' FROM platform.\"user\" WHERE email='reader@example.invalid';",
            )
            .execute(&mut *seed)
            .await?;
            seed.commit().await?;
        }
        let check = async |project: &database::Project, expected| -> anyhow::Result<()> {
            let login = project.login_url(wamn_role::PLATFORM_LOGIN)?;
            let mut client = wamn_postgres::connect(login.as_str()).await?;
            let access = project_log_access(&mut client, &caller, logs)
                .await
                .unwrap();
            assert_eq!(access, expected);
            Ok(())
        };
        let mut client = dev.admin().await?;
        let permission = async |client: &mut sqlx::PgConnection, grant| -> anyhow::Result<()> {
            let mut tx = provisioning_transaction(client).await?;
            mutate_grant(
                &mut tx,
                &key,
                GrantAuthority::Provisioning,
                GrantChange::Permission {
                    role: "reader",
                    reference: &logs.reference,
                    grant,
                },
            )
            .await?;
            tx.commit().await?;
            Ok(())
        };
        check(&dev, Some(AccessRefusal::NoGrant)).await?;
        permission(&mut client, true).await?;
        check(&dev, None).await?;
        check(&prod, Some(AccessRefusal::NoGrant)).await?;
        check(&beta, Some(AccessRefusal::NoGrant)).await?;
        for (role_active, user_active, expected) in [
            (false, true, Some(AccessRefusal::NoGrant)),
            (true, false, Some(AccessRefusal::InactiveUser)),
            (true, true, None),
        ] {
            let mut tx = provisioning_transaction(&mut client).await?;
            sqlx::query("UPDATE platform.role SET active=$1 WHERE name='reader'")
                .bind(role_active)
                .execute(&mut *tx)
                .await?;
            sqlx::query(r#"UPDATE platform."user" SET active=$1 WHERE id=$2"#)
                .bind(user_active)
                .bind(user)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            check(&dev, expected).await?;
        }
        permission(&mut client, false).await?;
        check(&dev, Some(AccessRefusal::NoGrant)).await?;
        let mut tx = provisioning_transaction(&mut client).await?;
        sqlx::query("INSERT INTO platform.user_role (user_id, role_name) VALUES ($1, 'admin')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let mut issuer = control_issuer(&system).await?;
        let identity = &system.identity_issuer;
        let (auth, tokens) =
            control_sessions(&mut admin, &mut issuer, identity, &org, &[caller]).await?;
        let login = &system.control_login;
        let url = system.login_url(login.login.as_str(), &login.password)?;
        let (address, _server) =
            serve_control_http(url.to_string(), org.clone(), identity, auth).await?;

        // Revoke in control before the project copy changes.
        let mut tx = provisioning_transaction(&mut admin).await?;
        org::revoke_project_admin(&mut tx, &caller, &org, &project, &env).await?;
        tx.commit().await?;
        let list = "GET /wamn_control/env/list?project=%22alpha%22";
        assert_eq!(request(address, &tokens[0], list, "").await?.0, 403);
        check(&dev, Some(AccessRefusal::NoGrant)).await?;

        permission(&mut client, true).await?;
        check(&dev, None).await?;
        let mut tx = provisioning_transaction(&mut admin).await?;
        org::revoke_member(&mut tx, &caller, &org, &project, &env).await?;
        tx.commit().await?;

        let (sender, events) = std::sync::mpsc::channel();
        let layer = wamn_log_event::JsonLayer {
            service: "control",
            writer: move |line: Vec<u8>| sender.send(line).unwrap(),
        };
        let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
        let input = json!({
            "project":project, "env":env, "app":"orders",
            "start":"2026-12-18T00:00:00Z", "end":"2026-12-18T01:00:00Z",
            "lowest":"info", "row_limit":1
        });
        let query = wamn_routes::read_query::encode_read_query(input.as_object().unwrap());
        let line = format!("GET /wamn_control/log/read?{query}");
        let (status, body) = request(address, &tokens[0], &line, "").await?;
        assert_eq!(status, 403);
        assert_eq!(body["error"]["code"], "permission-denied");
        let event = events
            .try_iter()
            .map(|line| serde_json::from_slice::<Value>(&line).unwrap())
            .find(|event| event["message"] == "log.read")
            .expect("log.read event");
        let fields: Value = serde_json::from_str(event["fields_json"].as_str().unwrap())?;
        assert_eq!(fields["refusal"], "no_access");
        Ok(())
    }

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
