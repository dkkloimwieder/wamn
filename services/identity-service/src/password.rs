//! Password endpoints share bounded work, database throttling, and session authority.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{Request, Response, StatusCode, body::Incoming};
use serde::Deserialize;
use sqlx::PgConnection as Client;
use wamn_identity::authentication_event::{Event, Outcome};
use wamn_identity::control_admission::org_audience_org;
use wamn_identity::identity::issuer::{Admission, Issuer};
use wamn_identity::password::{
    Password, PasswordError, PasswordErrorType, PasswordWork, RefusalCause, password_work,
};
use wamn_identity::password_requests::{self, Attempt, DeliveryFailure};
use wamn_identity::session_exchange::{self, Exchange, ExchangeFailure, RenewalAction, Session};
use wamn_identity::session_token;
use wamn_identity_protocol::{PrincipalId, wire};
use wamn_registry::OrgId;

use zeroize::Zeroizing;

use crate::{
    IdentityServiceError, Inner, authentication_event,
    mail::{MailConfig, Mailer},
    response, session, unavailable,
};

// The service admits at most two password hashing jobs per replica, with no queue.
// Database windows cap the whole issuer at 120/minute, source at 20, account at 5.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST_BYTES: usize = 8192;

#[derive(Debug)]
pub(super) struct State {
    pub(super) mail: Mailer,
    work: PasswordWork,
}
impl State {
    pub(super) fn new(mail: MailConfig) -> Result<Self, IdentityServiceError> {
        Ok(Self {
            mail: Mailer::new(mail)?,
            work: password_work(),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrollmentRequest {
    principal_id: wamn_identity_protocol::PrincipalId,
    invitation: String,
    password: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginRequest {
    email: String,
    password: String,
    aud: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenewalRequest {
    renewal_token: String,
    aud: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryRequest {
    email: String,
    org: OrgId,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetRequest {
    email: String,
    secret: String,
    password: String,
}

pub(super) async fn respond(
    inner: &Arc<Inner>,
    state: &State,
    request: Request<Incoming>,
    mut event: Event,
) -> Response<Full<Bytes>> {
    let reply = match inner.request_permits.try_acquire() {
        Err(_) => {
            event.outcome = Some(Outcome::RequestBusy);
            throttled()
        }
        Ok(_permit) => {
            if let Ok(started_at) = session_token::unix_seconds()
                .inspect_err(|error| tracing::warn!(%error, "read session clock failed"))
            {
                if let Ok(reply) = tokio::time::timeout(
                    REQUEST_TIMEOUT,
                    handle(inner, state, request, started_at, &mut event),
                )
                .await
                {
                    reply
                } else {
                    if event.outcome.is_some() {
                        event.outcome = Some(Outcome::TimedOut);
                    }
                    unavailable!(limit = ?REQUEST_TIMEOUT, "identity password request timed out")
                }
            } else {
                unavailable()
            }
        }
    };
    authentication_event::finish(inner, event);
    reply
}

async fn handle(
    inner: &Inner,
    state: &State,
    request: Request<Incoming>,
    started_at: i64,
    event: &mut Event,
) -> Response<Full<Bytes>> {
    let mut connection = match crate::RequestConnection::acquire(&inner.pool).await {
        Ok(database) => database,
        Err(sqlx::Error::PoolTimedOut) => {
            let limit = inner.pool.options().get_acquire_timeout();
            return unavailable!(?limit, "acquire password database connection timed out");
        }
        Err(_) => return unavailable!("acquire password database connection failed"),
    };
    let reply = handle_request(inner, state, request, started_at, event, &mut connection).await;
    if !reply.status().is_server_error() {
        connection.release();
    }
    reply
}

async fn handle_request(
    inner: &Inner,
    state: &State,
    request: Request<Incoming>,
    started_at: i64,
    event: &mut Event,
    connection: &mut crate::RequestConnection,
) -> Response<Full<Bytes>> {
    let database = connection.as_mut();
    if let Some(reply) = admission_reply(
        &password_requests::admit(
            &mut Issuer(database),
            &inner.issuer,
            Attempt::Source(event.client_ip()),
        )
        .await,
        Some(&mut *event),
    ) {
        return reply;
    }
    event.outcome = Some(Outcome::RequestInvalid);
    let (parts, body) = request.into_parts();
    let mut types = parts.headers.get_all(hyper::header::CONTENT_TYPE).iter();
    if !types.next().and_then(|v| v.to_str().ok()).is_some_and(|v| {
        v.split(';')
            .next()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    }) || types.next().is_some()
    {
        return invalid();
    }
    let Ok(body) = Limited::new(body, MAX_REQUEST_BYTES).collect().await else {
        return invalid();
    };
    let bytes = Zeroizing::new(body.to_bytes().to_vec());
    match parts.uri.path() {
        wire::PASSWORD_ENROLL_PATH => {
            let Ok(request) = serde_json::from_slice::<EnrollmentRequest>(&bytes) else {
                return invalid();
            };
            let secret = Zeroizing::new(request.invitation);
            let principal = request.principal_id;
            event.outcome = Some(Outcome::Unavailable);
            let password = match Password::new(request.password) {
                Ok(value) => value,
                Err(error) => {
                    return enrollment_refusal(database, &principal, &error, event).await;
                }
            };
            if let Some(reply) = admission_reply(
                &password_requests::admit(
                    &mut Issuer(database),
                    &inner.issuer,
                    Attempt::Enrollment(&principal),
                )
                .await,
                Some(&mut *event),
            ) {
                return reply;
            }
            match Issuer(database)
                .enroll(&state.work, &principal, &secret, password, event)
                .await
            {
                Ok(()) => response(StatusCode::NO_CONTENT, "application/json", Vec::new()),
                Err(error) => enrollment_refusal(database, &principal, &error, event).await,
            }
        }
        wire::PASSWORD_SESSION_PATH => {
            let Ok(LoginRequest {
                email,
                password,
                aud: audience,
            }) = serde_json::from_slice(&bytes)
            else {
                capture_lossy_email(&bytes, event);
                return invalid();
            };
            event.attempted_email(&email);
            event.org = org_audience_org(&audience);
            let Ok(password) = Password::new(password) else {
                event.outcome = Some(Outcome::PasswordPolicyRefused);
                return session::unauthorized();
            };
            let Some(email) = password_requests::password_email(&email) else {
                event.outcome = Some(Outcome::EmailInvalid);
                return session::unauthorized();
            };
            if let Some(reply) = admission_reply(
                &password_requests::admit(
                    &mut Issuer(database),
                    &inner.issuer,
                    Attempt::Login(&email),
                )
                .await,
                Some(&mut *event),
            ) {
                return reply;
            }
            event.outcome = Some(Outcome::Unavailable);
            let exchange = Exchange {
                issuer: &inner.issuer,
                audience: &audience,
                started_at,
                envelope: &inner.envelope,
            };
            match session_exchange::login(
                &mut Issuer(database),
                exchange,
                &state.work,
                &email,
                password,
                Some(event),
            )
            .await
            {
                Ok(session) => renewable_response(&session),
                Err(error) => exchange_failure(&error, event),
            }
        }
        wire::PASSWORD_RECOVER_PATH | wire::PASSWORD_RESET_PATH => {
            enum Action {
                Recover(OrgId),
                Reset(Zeroizing<String>, String),
            }
            let (email, action) = if parts.uri.path() == wire::PASSWORD_RESET_PATH {
                let Ok(request) = serde_json::from_slice::<ResetRequest>(&bytes) else {
                    capture_lossy_email(&bytes, event);
                    return invalid();
                };
                (
                    request.email,
                    Action::Reset(Zeroizing::new(request.secret), request.password),
                )
            } else {
                let Ok(request) = serde_json::from_slice::<RecoveryRequest>(&bytes) else {
                    capture_lossy_email(&bytes, event);
                    return invalid();
                };
                event.org = Some(request.org.clone());
                (request.email, Action::Recover(request.org))
            };
            event.attempted_email(&email);
            let Some(email) = password_requests::password_email(&email) else {
                event.outcome = Some(Outcome::EmailInvalid);
                return invalid();
            };
            let mut store = Issuer(database);
            if let Some(reply) = admission_reply(
                &password_requests::admit(&mut store, &inner.issuer, Attempt::Recovery(&email))
                    .await,
                Some(&mut *event),
            ) {
                return reply;
            }
            event.outcome = Some(Outcome::Unavailable);
            let org = match action {
                Action::Recover(org) => org,
                Action::Reset(secret, password) => {
                    match password_requests::reset(
                        &mut store,
                        &state.work,
                        &email,
                        &secret,
                        password,
                        event,
                    )
                    .await
                    {
                        Ok(()) => (),
                        Err(error) => return delivery_failure(&error, &email, event),
                    }
                    let notified = state.mail.password_changed(&email).await.is_ok();
                    return response(StatusCode::OK, "application/json", serde_json::to_vec(&serde_json::json!({"status":"password_reset", "notification": if notified { "accepted_for_delivery" } else { "unavailable" }})).expect("fixed response"));
                }
            };
            let mut delivery = connection.take_for_delivery();
            let completed = password_requests::pad_recovery(async {
                let database = delivery.as_mut();
                match password_requests::recover(&mut Issuer(database), &email, &org, event).await {
                    Ok(token) => {
                        let accepted = state
                            .mail
                            .reset(&org, &email, token.secret(), token.expires_at())
                            .await
                            .is_ok();
                        authentication_event::finish_delivery(delivery, token, accepted, event)
                            .await;
                    }
                    Err(error) => {
                        let _ = delivery_failure(&error, &email, event);
                    }
                }
            })
            .await;
            if !completed && event.outcome.is_some() {
                event.outcome = Some(Outcome::TimedOut);
            }
            response(
                StatusCode::ACCEPTED,
                "application/json",
                br#"{"status":"if_eligible_email_will_arrive"}"#.to_vec(),
            )
        }
        wire::PASSWORD_RENEW_PATH | wire::PASSWORD_LOGOUT_PATH | wire::PASSWORD_LOGOUT_ALL_PATH => {
            let Ok(request) = serde_json::from_slice::<RenewalRequest>(&bytes) else {
                return invalid();
            };
            event.org = org_audience_org(&request.aud);
            event.outcome = Some(Outcome::Unavailable);
            let secret = Zeroizing::new(request.renewal_token);
            let exchange = Exchange {
                issuer: &inner.issuer,
                audience: &request.aud,
                started_at,
                envelope: &inner.envelope,
            };
            let action = match parts.uri.path() {
                wire::PASSWORD_RENEW_PATH => RenewalAction::Renew,
                wire::PASSWORD_LOGOUT_PATH => RenewalAction::Logout,
                _ => RenewalAction::LogoutAll,
            };
            match session_exchange::renewal(&mut Issuer(database), exchange, action, &secret, event)
                .await
            {
                Ok(Some(session)) => renewable_response(&session),
                Ok(None) => logged_out(),
                Err(error) => exchange_failure(&error, event),
            }
        }
        _ => invalid(),
    }
}

fn exchange_failure(error: &ExchangeFailure, event: &mut Event) -> Response<Full<Bytes>> {
    match error {
        ExchangeFailure::Unauthorized => session::unauthorized(),
        ExchangeFailure::Unavailable => unavailable!("identity session exchange failed"),
        ExchangeFailure::Password(error) => {
            if event.outcome == Some(Outcome::Unavailable) {
                event.outcome = Some(Outcome::password(error));
            }
            password_failure(error)
        }
    }
}

fn delivery_failure(
    error: &DeliveryFailure<'_>,
    email: &str,
    event: &mut Event,
) -> Response<Full<Bytes>> {
    match error {
        DeliveryFailure::Unavailable => unavailable!("read recovery recipient failed"),
        DeliveryFailure::UnknownPrincipal => {
            tracing::info!(email = %email, cause = %RefusalCause::NoSuchAccount, "password request refused");
            invalid()
        }
        DeliveryFailure::Refused { error, email } => {
            event.outcome = Some(Outcome::password(error));
            refusal(error, email)
        }
    }
}

fn renewable_response(Session { token, renewal }: &Session) -> Response<Full<Bytes>> {
    match serde_json::to_vec(&wire::SessionResponse {
        sub: token.claims().sub,
        access_token: token.token(),
        token_type: "Bearer",
        expires_at: token.claims().exp,
        renewal_token: renewal.secret(),
        login_expires_at: renewal.login.expires_at,
    }) {
        Ok(bytes) => response(StatusCode::OK, "application/json", bytes),
        Err(error) => unavailable!(%error, "encode session response failed"),
    }
}

fn logged_out() -> Response<Full<Bytes>> {
    response(StatusCode::NO_CONTENT, "application/json", Vec::new())
}

/// Log the cause of a refusal with the account's email, then answer as
/// `password_failure`. The wire text stays the same for every cause.
pub(super) fn refusal(error: &PasswordError, email: &str) -> Response<Full<Bytes>> {
    log_refusal(error, email);
    password_failure(error)
}

fn log_refusal(error: &PasswordError, email: &str) {
    if let Some(cause) = error.cause() {
        if let Some(reason) = error.reason() {
            tracing::info!(email = %email, cause = %cause, reason, "password request refused");
        } else {
            tracing::info!(email = %email, cause = %cause, "password request refused");
        }
    }
}

/// An enrollment request names a principal, not an email, so look the email up
/// for the log line.
async fn enrollment_refusal(
    client: &mut Client,
    principal: &PrincipalId,
    error: &PasswordError,
    event: &mut Event,
) -> Response<Full<Bytes>> {
    event.outcome = Some(Outcome::password(error));
    if let Some(cause) = error.cause() {
        match Issuer(client).enrollment_email(principal).await {
            Ok(Some(email)) => {
                event.principal_id = Some(*principal);
                return refusal(error, &email);
            }
            Ok(None) => {
                tracing::info!(principal = %principal, cause = %cause, "password request refused");
            }
            Err(_) => (),
        }
    }
    password_failure(error)
}

pub(super) fn admission_reply(
    result: &Result<Admission, wamn_authentication::identity_error::IdentityError>,
    event: Option<&mut Event>,
) -> Option<Response<Full<Bytes>>> {
    match result {
        Ok(Admission::Allowed) => None,
        Ok(Admission::Denied(outcome)) => {
            if let Some(event) = event {
                event.outcome = *outcome;
            }
            Some(throttled())
        }
        Err(_) => {
            tracing::warn!("check identity request admission failed");
            if let Some(event) = event {
                event.outcome = Some(Outcome::Unavailable);
            }
            Some(unavailable())
        }
    }
}

fn capture_lossy_email(bytes: &[u8], event: &mut Event) {
    #[derive(Deserialize)]
    struct Email {
        email: String,
    }
    if let std::borrow::Cow::Owned(json) = String::from_utf8_lossy(bytes) {
        let json = Zeroizing::new(json);
        if let Ok(request) = serde_json::from_str::<Email>(&json) {
            event.attempted_email(&request.email);
        }
    }
}

fn password_failure(error: &PasswordError) -> Response<Full<Bytes>> {
    match error.error_type() {
        PasswordErrorType::Busy => throttled(),
        PasswordErrorType::Infrastructure => unavailable!(%error, "password operation failed"),
        PasswordErrorType::Policy | PasswordErrorType::Refused => invalid(),
    }
}
fn invalid() -> Response<Full<Bytes>> {
    response(
        StatusCode::BAD_REQUEST,
        "application/json",
        br#"{"error":"password request refused"}"#.to_vec(),
    )
}
pub(super) fn throttled() -> Response<Full<Bytes>> {
    let mut reply = response(
        StatusCode::TOO_MANY_REQUESTS,
        "application/json",
        br#"{"error":"try again later"}"#.to_vec(),
    );
    reply.headers_mut().insert(
        hyper::header::RETRY_AFTER,
        hyper::header::HeaderValue::from_static("60"),
    );
    reply
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    use super::*;
    use crate::{IdentityConfig, IdentityService, Listener};
    use crate::{client_address, connect_database};
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use serde_json::json;
    use sqlx::Row as _;
    use std::convert::Infallible;
    use tokio::net::TcpListener;
    use wamn_http_client::{HttpClient, HttpResponse};
    use wamn_identity_protocol::PlatformComponent;
    use wamn_test_infrastructure::database::{
        PASSWORD, System, database_admin_url, observer, system,
    };

    fn mail_link(mail: &serde_json::Value) -> url::Url {
        mail["text"]
            .as_str()
            .unwrap()
            .lines()
            .find_map(|line| url::Url::parse(line).ok())
            .unwrap()
    }

    async fn response_body(mut response: HttpResponse) -> Vec<u8> {
        const LIMIT: usize = 64 * 1024;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.unwrap() {
            assert!(
                chunk.len() <= LIMIT - body.len(),
                "response exceeds {LIMIT} bytes"
            );
            body.extend_from_slice(&chunk);
        }
        body
    }

    async fn response_json(response: HttpResponse) -> serde_json::Value {
        serde_json::from_slice(&response_body(response).await).unwrap()
    }

    #[test]
    fn client_address_uses_the_forwarded_header_on_the_password_listener() {
        use crate::IpSource;

        let peer = "192.0.2.1".parse().unwrap();
        let forwarded = "2001:db8::1".parse().unwrap();
        let mut headers = hyper::HeaderMap::new();
        headers.insert("x-forwarded-for", "192.0.2.2, 2001:db8::1".parse().unwrap());
        assert_eq!(
            client_address(Listener::Password, &headers, peer),
            Some((forwarded, IpSource::Forwarded))
        );
    }

    async fn control_token_review(service: &mut IdentityService) -> tokio::task::JoinHandle<()> {
        let review_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let review_endpoint = format!("http://{}", review_listener.local_addr().unwrap());
        let state = Arc::get_mut(&mut service.inner).unwrap();
        let mut config = kube::Config::new(review_endpoint.parse().unwrap());
        config.default_namespace = "platform".into();
        config.auth_info.token = Some("fixture-reviewer".into());
        state.kubernetes =
            Some(wamn_kubernetes_client::client::KubernetesApi::from_config(config).unwrap());
        tokio::spawn(async move {
            while let Ok((tcp, _)) = review_listener.accept().await {
                let handler = service_fn(|_: Request<Incoming>| async {
                    let status = json!({"status": {
                        "authenticated": true,
                        "audiences": [wamn_identity_client::TOKEN_AUDIENCE],
                        "user": {"username": "system:serviceaccount:demo:wamn-control-demo"},
                    }});
                    Ok::<_, Infallible>(response(
                        StatusCode::CREATED,
                        "application/json",
                        status.to_string().into_bytes(),
                    ))
                });
                hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(tcp), handler)
                    .await
                    .unwrap();
            }
        })
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn control_admission_uses_its_org_counter_and_records_the_socket_ip() {
        let system = system().await.unwrap();
        let issuer = &system.identity_issuer;
        let (mut admin, url, _) = demo_members(&system, &[]).await;
        let scratch = tempfile::tempdir().unwrap();
        let key = scratch.path().join("envelope-key");
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&key)
            .unwrap()
            .write_all(&[42; 32])
            .unwrap();
        let mut service = IdentityService::connect(
            IdentityConfig::new(issuer, url.as_str())
                .await
                .unwrap()
                .with_local_mail(
                    scratch.path().join("outbox.jsonl"),
                    "example.invalid".parse().unwrap(),
                ),
            wamn_key::from_file(&key).unwrap(),
        )
        .await
        .unwrap();
        let review_task = control_token_review(&mut service).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let (tcp, peer) = listener.accept().await.unwrap();
                let inner = Arc::clone(&service.inner);
                let handler = service_fn(move |request| {
                    let service = IdentityService {
                        inner: Arc::clone(&inner),
                    };
                    async move { service.respond(request, peer.ip(), Listener::General).await }
                });
                hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(tcp), handler)
                    .await
                    .unwrap();
            }
        });
        let client = HttpClient::builder(Duration::from_secs(5)).build().unwrap();
        let reply = client
            .post(format!("http://{address}/password/session"))
            .header("x-forwarded-for", "192.0.2.42")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::NOT_FOUND);
        response_body(reply).await;
        sqlx::query(
            "INSERT INTO identity.password_attempt (bucket, started_at, attempts) VALUES
             ('global', clock_timestamp(), 120), ($1, clock_timestamp(), 20),
             ('control:demo', clock_timestamp(), 119)",
        )
        .bind(format!("source:{}", address.ip()))
        .execute(&mut admin.client)
        .await
        .unwrap();
        let endpoint = format!("http://{address}/invitations");
        let reply = client
            .post(&endpoint)
            .bearer_auth("fixture-token")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        response_body(reply).await;
        let forwarded = "192.0.2.7";
        let reply = client
            .post(&endpoint)
            .bearer_auth("fixture-token")
            .header("x-forwarded-for", forwarded)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::TOO_MANY_REQUESTS);
        let recorded = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = sqlx::query_as::<_, (String, String, Option<String>)>(
                    "SELECT host(ip_address), ip_source, host(peer_ip_address)
                     FROM identity.authentication_event
                     WHERE event_type = 'invitation_request' AND outcome = 'account_rate_limited'",
                )
                .fetch_optional(&mut admin.client)
                .await
                .unwrap();
                if let Some(event) = event {
                    break event;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(recorded, (address.ip().to_string(), "socket".into(), None));
        server.abort();
        review_task.abort();
    }

    /// Add one active member of org `demo` per user.
    /// Return the administrator connection, the issuer login URL, and the members.
    pub(crate) async fn demo_members(
        system: &System,
        users: &[(&str, &str, &str)],
    ) -> (crate::Database, url::Url, Vec<PrincipalId>) {
        let url = database_admin_url(&system.postgres, &system.database).unwrap();
        let mut admin = connect_database(url.as_str()).await.unwrap();
        sqlx::query("INSERT INTO platform.login_principal(login,principal_id) VALUES(current_user,wamn_authority.platform_principal($1)) ON CONFLICT(login) DO UPDATE SET principal_id=EXCLUDED.principal_id")
            .bind(PlatformComponent::Provisioning.principal_name()).execute(&mut admin.client).await.unwrap();
        let mut members = Vec::new();
        for (subject, email, display_name) in users {
            let id = sqlx::query_scalar::<_, sqlx::types::Uuid>(
                "INSERT INTO identity.principal (type, subject, email, display_name)
                 VALUES ('user', $1, $2, $3) RETURNING id",
            )
            .bind(subject)
            .bind(email)
            .bind(display_name)
            .fetch_one(&mut admin.client)
            .await
            .unwrap();
            members.push(PrincipalId::from(id));
        }
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin.client)
                .await
                .unwrap();
        sqlx::query("INSERT INTO registry.org (id) VALUES ('demo')")
            .execute(&mut *tx)
            .await
            .unwrap();
        for member in &members {
            sqlx::query(
                "INSERT INTO identity.org_membership (principal_id, org) VALUES ($1, 'demo')",
            )
            .bind(sqlx::types::Uuid::from(*member))
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let login = system.declared_login("wamn_identity_issuer").unwrap();
        let url = system.login_url(login, PASSWORD).unwrap();
        (admin, url, members)
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn invitation_and_recovery_use_the_requested_active_membership() {
        use wamn_identity::authentication_event::{ClientAddress, EventType};

        let system = system().await.unwrap();
        let email = "alice@example.invalid";
        let (mut admin, url, members) = demo_members(&system, &[("alice", email, "Alice")]).await;
        let alice = members[0];
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin.client)
                .await
                .unwrap();
        sqlx::query("INSERT INTO registry.org (id, active) VALUES ('second', true), ('other', true), ('inactive', false)")
            .execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO identity.org_membership (principal_id, org) VALUES ($1, 'second'), ($1, 'inactive')")
            .bind(sqlx::types::Uuid::from(alice)).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();

        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("mail.jsonl");
        let service = IdentityService::connect(
            IdentityConfig::new(&system.identity_issuer, url.as_str())
                .await
                .unwrap()
                .with_local_mail(path.clone(), "example.invalid".parse().unwrap()),
            wamn_key::from_secret(&[42; 32]).unwrap(),
        )
        .await
        .unwrap();
        let state = service.inner.passwords.as_ref().unwrap();
        let address = ClientAddress::Socket("127.0.0.1".parse().unwrap());
        let mut event = Event::new(EventType::InvitationRequest, address);
        let org: OrgId = "second".parse().unwrap();
        event.org = Some(org.clone());
        let reply = crate::users::invite(
            connect_database(url.as_str()).await.unwrap(),
            &state.mail,
            &org,
            alice,
            &mut event,
        )
        .await;
        assert_eq!(reply.status(), StatusCode::CREATED);
        let mail = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let link = mail_link(&mail);
        assert_eq!(link.scheme(), "https");
        assert_eq!(link.host_str(), Some("second.example.invalid"));
        assert_eq!(link.path(), "/invite");
        let (principal, secret) = link.fragment().unwrap().split_once(':').unwrap();
        assert!(principal == alice.to_string());
        let mut issuer = connect_database(url.as_str()).await.unwrap();
        Issuer(&mut issuer.client)
            .enroll(
                &state.work,
                &alice,
                secret,
                Password::new("a long enough password".into()).unwrap(),
                &mut Event::new(EventType::PasswordEnroll, address),
            )
            .await
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/password/recover", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            loop {
                let (tcp, peer) = listener.accept().await.unwrap();
                let inner = Arc::clone(&service.inner);
                tokio::spawn(async move {
                    let service = IdentityService { inner };
                    let handler = service_fn(|request| {
                        service.respond(request, peer.ip(), Listener::Password)
                    });
                    hyper::server::conn::http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(tcp), handler)
                        .await
                        .unwrap();
                });
            }
        });
        let client = HttpClient::builder(Duration::from_secs(10))
            .build()
            .unwrap();
        for body in [
            json!({"email":email}),
            json!({"email":email,"org":"bad.org"}),
        ] {
            let reply = client.post(&endpoint).json(&body).send().await.unwrap();
            assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        }
        let recover = async |email: &str, org: &str| {
            let sent = tokio::time::Instant::now();
            let reply = client
                .post(&endpoint)
                .json(&json!({"email":email,"org":org}))
                .send()
                .await
                .unwrap();
            assert_eq!(reply.status(), StatusCode::ACCEPTED);
            // Every answer waits for the fixed delay of the recovery path.
            assert!(sent.elapsed() >= Duration::from_secs(6), "{org}");
            response_body(reply).await
        };
        let (unknown, missing, inactive, first, second) = tokio::join!(
            recover("unknown@example.invalid", "other"),
            recover(email, "other"),
            recover(email, "inactive"),
            recover(email, "demo"),
            recover(email, "second"),
        );
        server.abort();
        for body in [missing, inactive, first, second] {
            assert!(body == unknown);
        }
        let mut hosts = Vec::new();
        for line in std::fs::read_to_string(&path).unwrap().lines().skip(1) {
            let mail = serde_json::from_str(line).unwrap();
            let link = mail_link(&mail);
            assert_eq!(link.scheme(), "https");
            assert_eq!(link.path(), "/reset");
            assert!(link.fragment().is_some_and(|secret| !secret.is_empty()));
            hosts.push(link.host_str().unwrap().to_owned());
        }
        hosts.sort();
        assert_eq!(hosts, ["demo.example.invalid", "second.example.invalid"]);
        let mut observer = observer(&system.postgres, &system.database).await.unwrap();
        let tokens: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM identity.password_token WHERE purpose = 'reset'",
        )
        .fetch_one(&mut observer)
        .await
        .unwrap();
        assert_eq!(tokens, 2);

        let outcomes = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let rows: Vec<(String, String)> = sqlx::query_as(
                    "SELECT org, outcome FROM identity.authentication_event
                     WHERE event_type = 'password_recovery_request' AND org IS NOT NULL
                     AND attempted_email = $1 ORDER BY org",
                )
                .bind(email)
                .fetch_all(&mut observer)
                .await
                .unwrap();
                if rows.len() >= 4 {
                    break rows;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            outcomes,
            [
                ("demo".into(), "delivery_accepted".into()),
                ("inactive".into(), "org_inactive".into()),
                ("other".into(), "membership_missing".into()),
                ("second".into(), "delivery_accepted".into()),
            ]
        );
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn operator_invitation_recovery_and_shared_admission() {
        let system = system().await.unwrap();
        let issuer = &system.identity_issuer;
        let (mut admin, url, members) = demo_members(
            &system,
            &[
                ("alice", "alice@example.invalid", "Alice"),
                ("bob", "bob@example.invalid", "Bob"),
            ],
        )
        .await;
        let [alice, bob] = <[_; 2]>::try_from(members).unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let key = scratch.path().join("envelope-key");
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&key)
            .unwrap()
            .write_all(&[42; 32])
            .unwrap();
        let mail_path = scratch.path().join("mail.jsonl");
        let mut service = IdentityService::connect(
            IdentityConfig::new(issuer, url.as_str())
                .await
                .unwrap()
                .with_local_mail(mail_path.clone(), "example.invalid".parse().unwrap()),
            wamn_key::from_file(&key).unwrap(),
        )
        .await
        .unwrap();
        let review_task = control_token_review(&mut service).await;
        // Each delivered mail is the next line of the local mail file.
        let mut delivered = 0;
        let mut next_mail = || {
            let line = std::fs::read_to_string(&mail_path)
                .unwrap()
                .lines()
                .nth(delivered)
                .map(str::to_owned)
                .unwrap();
            delivered += 1;
            serde_json::from_str::<serde_json::Value>(&line).unwrap()
        };
        let general_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let password_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", general_listener.local_addr().unwrap());
        let password_endpoint = format!("http://{}", password_listener.local_addr().unwrap());
        let requests = tokio::spawn(async move {
            for _ in 0..18 {
                let (accepted, listener) = tokio::select! {
                    accepted = general_listener.accept() => (accepted, Listener::General),
                    accepted = password_listener.accept() => (accepted, Listener::Password),
                };
                let (tcp, peer) = accepted.unwrap();
                let inner = Arc::clone(&service.inner);
                let handler = service_fn(move |request| {
                    let service = IdentityService {
                        inner: Arc::clone(&inner),
                    };
                    async move { service.respond(request, peer.ip(), listener).await }
                });
                hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(tcp), handler)
                    .await
                    .unwrap();
            }
        });
        let client = HttpClient::builder(Duration::from_secs(10))
            .build()
            .unwrap();
        let reply = client
            .post(format!("{endpoint}/invitations"))
            .bearer_auth("fixture-token")
            .json(&json!({"principal_id":alice.to_string().as_str()}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 201);
        assert_eq!(
            response_json(reply).await["status"],
            "accepted_for_delivery"
        );
        let mail = next_mail();
        assert_eq!(mail["to"], "alice@example.invalid");
        let link = mail_link(&mail);
        let (_, secret) = link.fragment().unwrap().split_once(':').unwrap();
        let reply = client.post(format!("{password_endpoint}/password/enroll")).json(&json!({"principal_id":alice.to_string().as_str(),"invitation":secret,"password":"a long enough password"})).send().await.unwrap();
        assert_eq!(reply.status(), 204);
        // `/users` creates a user once, folds its email into the subject and
        // reports whether it has a password credential.
        let mut users = Vec::new();
        for (email, display_name) in [
            (" Carol@Example.Invalid ", "Carol"),
            ("carol@example.invalid", "Other"),
            ("alice@example.invalid", "Alice"),
            ("bob@example.invalid", "Bob"),
            ("not-an-email", "Nobody"),
        ] {
            let reply = client
                .post(format!("{endpoint}/users"))
                .bearer_auth("fixture-token")
                .json(&json!({"email": email, "display_name": display_name}))
                .send()
                .await
                .unwrap();
            users.push((reply.status().as_u16(), response_json(reply).await));
        }
        let carol = users[0].1["principal_id"].as_str().unwrap().to_owned();
        let alice_id = alice.to_string();
        let bob_id = bob.to_string();
        for ((status, body), (principal, enrolled)) in users[..4].iter().zip([
            (carol.as_str(), false),
            (carol.as_str(), false),
            (alice_id.as_str(), true),
            (bob_id.as_str(), false),
        ]) {
            assert_eq!(*status, 200);
            assert_eq!(body["principal_id"], principal);
            assert_eq!(body["enrolled"], enrolled);
        }
        assert_eq!(users[4].0, 400);
        assert!(users[4].1["error"].is_string());
        let row = sqlx::query(
            "SELECT subject, email, display_name, updated_by::text \
                 FROM identity.principal WHERE id = $1",
        )
        .bind(sqlx::types::Uuid::from(
            carol.parse::<PrincipalId>().unwrap(),
        ))
        .fetch_one(&mut admin.client)
        .await
        .unwrap();
        let actor = wamn_test_infrastructure::identity::platform_principal_id(
            &mut admin.client,
            &PlatformComponent::IdentityService.principal_name(),
        )
        .await
        .unwrap();
        assert_eq!(
            (0..4).map(|index| row.get(index)).collect::<Vec<String>>(),
            [
                "carol@example.invalid",
                "carol@example.invalid",
                "Carol",
                &actor.to_string()
            ]
        );
        sqlx::query("UPDATE identity.principal SET active = false WHERE id = $1")
            .bind(sqlx::types::Uuid::from(bob))
            .execute(&mut admin.client)
            .await
            .unwrap();
        let disabled = client
            .post(format!("{endpoint}/users"))
            .bearer_auth("fixture-token")
            .json(&json!({"email": "bob@example.invalid", "display_name": "Bob"}))
            .send()
            .await
            .unwrap();
        assert_eq!(disabled.status(), 409);
        let unknown = client
            .post(format!("{password_endpoint}/password/recover"))
            .json(&json!({"email":"unknown@example.invalid", "org":"demo"}))
            .send()
            .await
            .unwrap();
        assert_eq!(unknown.status(), 202);
        let unknown_body = response_body(unknown).await;
        let recovery = client
            .post(format!("{password_endpoint}/password/recover"))
            .json(&json!({"email":"alice@example.invalid", "org":"demo"}))
            .send()
            .await
            .unwrap();
        assert_eq!(recovery.status(), 202);
        assert_eq!(response_body(recovery).await, unknown_body);
        let mail = next_mail();
        assert!(!mail["subject"].as_str().unwrap().is_empty());
        let link = mail_link(&mail);
        let secret = link.fragment().unwrap();
        let reset_body = json!({"email":"alice@example.invalid", "secret":secret, "password":"a replacement long password"});
        let reset = client
            .post(format!("{password_endpoint}/password/reset"))
            .json(&reset_body)
            .send()
            .await
            .unwrap();
        assert_eq!(reset.status(), 200);
        assert_eq!(
            response_json(reset).await["notification"],
            "accepted_for_delivery"
        );
        let notification = next_mail();
        assert!(!notification["subject"].as_str().unwrap().is_empty());
        assert!(!notification["text"].as_str().unwrap().contains(secret));
        let repeated = client
            .post(format!("{password_endpoint}/password/reset"))
            .json(&reset_body)
            .send()
            .await
            .unwrap();
        assert_eq!(repeated.status(), 400);
        for path in [
            wamn_identity_protocol::nats::SIGN_USER_PATH,
            wamn_identity_protocol::nats::SIGN_HOST_USER_PATH,
        ] {
            let refused = client
                .post(format!("{endpoint}{path}"))
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(refused.status(), 403);
        }
        for (path, status) in [("logout", 204), ("logout-all", 401)] {
            let reply = client
                .post(format!("{password_endpoint}/password/{path}"))
                .json(&json!({"renewal_token": "malformed", "aud": "urn:wamn:org:demo"}))
                .send()
                .await
                .unwrap();
            assert_eq!(reply.status(), status);
        }
        let long_email = "é".repeat(600);
        let invalid = client.post(format!("{password_endpoint}/password/session"))
            .header("x-forwarded-for", "2001:db8::42")
            .json(&json!({"email": long_email, "password": "long enough password", "aud": "urn:wamn:org:unregistered"}))
            .send().await.unwrap();
        assert_eq!(invalid.status(), 401);
        let invalid = client.post(format!("{password_endpoint}/password/session"))
            .header("content-type", "application/json")
            .body(b"{\"email\":\"broken\xff@example.invalid\",\"password\":\"long enough password\",\"aud\":\"urn:wamn:org:demo\"}".to_vec())
            .send().await.unwrap();
        assert_eq!(invalid.status(), 400);

        // Refusal appends run off the reply path.
        let rows = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let rows = sqlx::query(
                    "SELECT event_type, outcome, attempted_email, host(ip_address) AS ip,
                            ip_source, host(peer_ip_address) AS peer, org, workload, principal_id::text AS principal
                     FROM identity.authentication_event",
                )
                .fetch_all(&mut admin.client)
                .await
                .unwrap();
                if rows.len() >= 12 {
                    break rows;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        let mut decisions: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.get::<&str, _>("event_type"),
                    row.get::<&str, _>("outcome"),
                )
            })
            .collect();
        decisions.sort_unstable();
        assert_eq!(
            decisions,
            [
                ("invitation_request", "delivery_accepted"),
                ("nats_host_credential_issue", "workload_refused"),
                ("nats_workload_credential_issue", "workload_refused"),
                ("password_enroll", "succeeded"),
                ("password_recovery_request", "delivery_accepted"),
                ("password_recovery_request", "unknown_email"),
                ("password_reset", "succeeded"),
                ("password_reset", "token_consumed"),
                ("password_sign_in", "email_invalid"),
                ("password_sign_in", "request_invalid"),
                ("session_sign_out", "token_malformed"),
                ("session_sign_out_all", "token_malformed"),
            ]
        );
        let get = |outcome| {
            rows.iter()
                .find(|row| row.get::<&str, _>("outcome") == outcome)
                .unwrap()
        };
        let invitation = rows
            .iter()
            .find(|row| row.get::<&str, _>("event_type") == "invitation_request")
            .unwrap();
        assert_eq!(invitation.get::<&str, _>("org"), "demo");
        assert_eq!(invitation.get::<&str, _>("workload"), "wamn-control-demo");
        assert_eq!(invitation.get::<&str, _>("principal"), alice_id);
        assert_eq!(invitation.get::<Option<&str>, _>("attempted_email"), None);
        let unknown = get("unknown_email");
        assert_eq!(
            unknown.get::<&str, _>("attempted_email"),
            "unknown@example.invalid"
        );
        assert_eq!(unknown.get::<Option<&str>, _>("principal"), None);
        let forwarded = get("email_invalid");
        assert_eq!(forwarded.get::<&str, _>("attempted_email"), "é".repeat(512));
        assert_eq!(forwarded.get::<&str, _>("ip"), "2001:db8::42");
        assert_eq!(forwarded.get::<&str, _>("ip_source"), "forwarded");
        assert_eq!(forwarded.get::<&str, _>("peer"), "127.0.0.1");
        assert_eq!(forwarded.get::<&str, _>("org"), "unregistered");
        let malformed = get("request_invalid");
        assert_eq!(
            malformed.get::<&str, _>("attempted_email"),
            "broken�@example.invalid"
        );
        assert_eq!(malformed.get::<&str, _>("ip"), "127.0.0.1");
        assert_eq!(malformed.get::<&str, _>("ip_source"), "socket");
        assert_eq!(malformed.get::<Option<&str>, _>("peer"), None);
        review_task.abort();
        requests.await.unwrap();
    }
}
