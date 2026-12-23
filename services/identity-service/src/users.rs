//! Identity requests from the control service, operation workers and host pods.

use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{Request, Response, StatusCode, body::Incoming};
use sqlx::PgConnection as Client;
use wamn_authentication::identity_error::{IdentityErrorType, IdentityRefusal};
use wamn_identity::authentication_event::{ClientAddress, Event, EventType, Outcome};
use wamn_identity::identity::{
    create_or_reuse_user,
    issuer::{Issuer, begin_user_write},
};
use wamn_identity::password::RefusalCause;
use wamn_identity::password_requests::{self, Attempt, DeliveryFailure};
use wamn_identity::workload_identity;
use wamn_identity_protocol::PrincipalId;
use wamn_identity_protocol::nats::{
    ENSURE_ACCOUNT_PATH, REFRESH_ACCOUNT_PATH, REVOKE_DEVICE_PATH, SIGN_DEVICE_PATH,
    SIGN_HOST_USER_PATH, SIGN_USER_PATH,
};
use wamn_identity_protocol::wire::{
    IdentityRefusalCode, PrincipalRequest, UserRequest, UserResponse,
};
use wamn_registry::OrgId;

use crate::{
    Database, Inner, authentication_event, connect_database,
    mail::Mailer,
    nats,
    password::{admission_reply, refusal, throttled},
    refusal_response, response, unavailable, workload,
};

const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub(super) async fn respond(
    inner: &Arc<Inner>,
    request: Request<Incoming>,
    source: ClientAddress,
) -> Response<Full<Bytes>> {
    let mut event = authentication_event::workload_event(request.uri().path())
        .map(|event_type| Event::new(event_type, source));
    let reply = match Arc::clone(&inner.request_permits).try_acquire_owned() {
        Err(_) => {
            set_outcome(&mut event, Outcome::RequestBusy);
            throttled()
        }
        Ok(permit) => {
            if let Ok(reply) =
                tokio::time::timeout(REQUEST_TIMEOUT, handle(inner, request, &mut event, permit))
                    .await
            {
                reply
            } else {
                if let Some(event) = &mut event
                    && event.outcome.is_some()
                {
                    event.outcome = Some(Outcome::TimedOut);
                }
                unavailable!(limit = ?REQUEST_TIMEOUT, "identity workload timed out")
            }
        }
    };
    if let Some(event) = event {
        authentication_event::finish(inner, event);
    }
    reply
}

fn set_outcome(event: &mut Option<Event>, outcome: Outcome) {
    if let Some(event) = event {
        event.outcome = Some(outcome);
    }
}

async fn handle(
    inner: &Inner,
    request: Request<Incoming>,
    event: &mut Option<Event>,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Response<Full<Bytes>> {
    let (parts, body) = request.into_parts();
    let Some(token) = workload::bearer(&parts.headers) else {
        set_outcome(event, Outcome::WorkloadRefused);
        return forbidden();
    };
    let Some(api) = &inner.kubernetes else {
        tracing::warn!("identity Kubernetes client is unavailable");
        return unavailable();
    };
    let route = parts.uri.path();
    let account = match api
        .review_service_account_token(token, wamn_identity_client::TOKEN_AUDIENCE)
        .await
    {
        Ok(Some(account)) => account,
        Ok(None) => {
            set_outcome(event, Outcome::WorkloadRefused);
            return forbidden();
        }
        Err(error) => {
            tracing::warn!(%error, "check identity workload token failed");
            return unavailable();
        }
    };
    if matches!(
        route,
        ENSURE_ACCOUNT_PATH | SIGN_USER_PATH | SIGN_HOST_USER_PATH
    ) {
        let event = event
            .as_mut()
            .expect("NATS workload route has an authentication event");
        let Some(bytes) = json_body(&parts.headers, body).await else {
            event.workload = Some(account.name);
            event.outcome = Some(Outcome::RequestInvalid);
            return invalid();
        };
        let mut db = match connect_database(&inner.connection).await {
            Ok(db) => db,
            Err(error) => return unavailable!(%error),
        };
        db.workload_permit = Some(permit);
        let mapping = match workload_identity::mapped_env(&mut db.client, &account.namespace).await
        {
            Ok(Some(mapping)) => mapping,
            Ok(None) => {
                event.workload = Some(account.name);
                return nats::scope_refused(event);
            }
            Err(error) => {
                tracing::warn!(%error, "read NATS workload namespace mapping failed");
                return unavailable();
            }
        };
        let reply = match route {
            ENSURE_ACCOUNT_PATH => {
                nats::ensure_account(inner, db.client, &mapping, &account.name, &bytes, event).await
            }
            SIGN_HOST_USER_PATH => {
                if let Some(pod) =
                    workload_identity::host(&mapping, &account.name, account.pod_name.as_deref())
                {
                    let reply = nats::sign_host_user(inner, &pod, &bytes, event);
                    event.workload = Some(pod);
                    reply
                } else {
                    nats::scope_refused(event)
                }
            }
            _ => nats::sign_user(inner, db.client, api, &mapping, &account, &bytes, event).await,
        };
        event.org = Some(mapping.org);
        event.workload.get_or_insert(account.name);
        return finish_nats(inner, event, reply).await;
    }
    let Some(org) = workload_identity::org(account.namespace, &account.name) else {
        set_outcome(event, Outcome::WorkloadRefused);
        return forbidden();
    };
    if let Some(event) = event {
        event.workload = Some(account.name);
        if event.event_type == EventType::InvitationRequest {
            event.org = Some(org.clone());
        }
    }
    let mut db = match connect_database(&inner.connection).await {
        Ok(db) => db,
        Err(error) => return unavailable!(%error),
    };
    db.workload_permit = Some(permit);
    match Issuer(&mut db.client).org_activity(&org).await {
        Ok(Some(true)) => (),
        Ok(Some(false)) => {
            set_outcome(event, Outcome::OrgInactive);
            return forbidden();
        }
        Ok(None) => {
            set_outcome(event, Outcome::OrgUnknown);
            return forbidden();
        }
        Err(_) => return unavailable!("read identity org activity failed"),
    }
    if !matches!(
        route,
        REFRESH_ACCOUNT_PATH | SIGN_DEVICE_PATH | REVOKE_DEVICE_PATH
    ) && let Some(reply) = admission_reply(
        &password_requests::admit(
            &mut Issuer(&mut db.client),
            &inner.issuer,
            Attempt::Control(&org),
        )
        .await,
        event.as_mut(),
    ) {
        return reply;
    }
    let Some(bytes) = json_body(&parts.headers, body).await else {
        set_outcome(event, Outcome::RequestInvalid);
        return invalid();
    };

    if matches!(route, SIGN_DEVICE_PATH | REVOKE_DEVICE_PATH) {
        return nats::change_device(inner, db.client, &org, route, &bytes).await;
    }
    if route == REFRESH_ACCOUNT_PATH {
        return nats::refresh_account(inner, db.client, &org, &bytes).await;
    }
    if route == "/users" {
        let Ok(request) = serde_json::from_slice::<UserRequest>(&bytes) else {
            return invalid();
        };
        return create_user(&mut db.client, &request).await;
    }

    let Ok(request) = serde_json::from_slice::<PrincipalRequest>(&bytes) else {
        set_outcome(event, Outcome::RequestInvalid);
        return invalid();
    };
    if route == "/invitations" {
        let Some(state) = &inner.passwords else {
            return response(StatusCode::NOT_FOUND, "text/plain", b"not found\n".to_vec());
        };
        return invite(
            db,
            &state.mail,
            &org,
            request.principal_id,
            event
                .as_mut()
                .expect("invitation route has an authentication event"),
        )
        .await;
    }

    reconcile_login(&mut db.client, &org, &request.principal_id).await
}

async fn finish_nats(
    inner: &Inner,
    event: &mut Event,
    reply: Response<Full<Bytes>>,
) -> Response<Full<Bytes>> {
    if event.outcome != Some(Outcome::Succeeded) {
        return reply;
    }
    // NATS signing issues credentials in memory. Publish the reply only after the append.
    event.outcome = None;
    let recorded = authentication_event::append(inner, None, event, Outcome::Succeeded).await;
    if recorded { reply } else { unavailable() }
}

async fn json_body(headers: &hyper::HeaderMap, body: Incoming) -> Option<Bytes> {
    let mut types = headers.get_all(hyper::header::CONTENT_TYPE).iter();
    if !types
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
        })
        || types.next().is_some()
    {
        return None;
    }
    Some(Limited::new(body, 8192).collect().await.ok()?.to_bytes())
}

async fn reconcile_login(
    client: &mut Client,
    org: &OrgId,
    principal: &PrincipalId,
) -> Response<Full<Bytes>> {
    let Ok(mut tx) = begin_user_write(client).await else {
        tracing::warn!("begin login reconciliation failed");
        return unavailable();
    };
    if let Err(error) = wamn_identity::identity::org::reconcile_login(&mut tx, principal, org).await
    {
        return match error.refusal() {
            Some(IdentityRefusal::UserNotFound) => {
                refusal_response(StatusCode::NOT_FOUND, IdentityRefusalCode::UserNotFound)
            }
            _ => unavailable!("login reconciliation failed"),
        };
    }
    if tx.commit().await.is_err() {
        tracing::warn!("commit login reconciliation failed");
        return unavailable();
    }
    response(StatusCode::NO_CONTENT, "application/json", Vec::new())
}

async fn invite(
    mut database: Database,
    mail: &Mailer,
    org: &OrgId,
    principal: PrincipalId,
    event: &mut Event,
) -> Response<Full<Bytes>> {
    let invitation = match password_requests::invite(
        &mut Issuer(&mut database.client),
        org,
        &principal,
        event,
    )
    .await
    {
        Ok(invitation) => invitation,
        Err(DeliveryFailure::UnknownPrincipal) => {
            tracing::info!(principal = %principal, cause = %RefusalCause::NoSuchAccount, "password request refused");
            return invalid();
        }
        Err(DeliveryFailure::Refused { error, email }) => {
            event.outcome = Some(Outcome::password(&error));
            return refusal(&error, &email);
        }
        Err(DeliveryFailure::Unavailable) => return unavailable!("read invite recipient failed"),
    };
    let accepted = mail
        .invite(
            &invitation.email,
            &principal,
            invitation.token.secret(),
            invitation.token.expires_at(),
        )
        .await
        .inspect_err(|error| tracing::warn!(%error, "send identity invitation failed"))
        .is_ok();
    if authentication_event::finish_delivery(database, invitation.token, accepted, event).await {
        response(
            StatusCode::CREATED,
            "application/json",
            br#"{"status":"accepted_for_delivery"}"#.to_vec(),
        )
    } else {
        unavailable()
    }
}

/// Create or reuse the user of one email, as `wamn:identity-service`, and reply
/// with the principal and whether it has a password credential.
async fn create_user(client: &mut Client, request: &UserRequest) -> Response<Full<Bytes>> {
    let Ok(mut tx) = begin_user_write(client).await else {
        tracing::warn!("begin user creation failed");
        return unavailable();
    };
    let account = match create_or_reuse_user(&mut tx, &request.email, &request.display_name).await {
        Ok(account) => account,
        Err(error) => {
            let status = match error.error_type() {
                IdentityErrorType::InvalidInput => StatusCode::BAD_REQUEST,
                IdentityErrorType::Conflict => StatusCode::CONFLICT,
                _ => return unavailable!("create identity user failed"),
            };
            return refusal_response(status, error.to_string());
        }
    };
    if tx.commit().await.is_err() {
        tracing::warn!("commit user creation failed");
        return unavailable();
    }
    let body = UserResponse {
        principal_id: account.principal_id,
        enrolled: account.enrolled,
    };
    response(
        StatusCode::OK,
        "application/json",
        serde_json::to_vec(&body).expect("user response"),
    )
}

pub(super) fn forbidden() -> Response<Full<Bytes>> {
    response(
        StatusCode::FORBIDDEN,
        "application/json",
        br#"{"error":"workload identity refused"}"#.to_vec(),
    )
}

fn invalid() -> Response<Full<Bytes>> {
    response(
        StatusCode::BAD_REQUEST,
        "application/json",
        br#"{"error":"invalid user management request"}"#.to_vec(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password::tests::demo_members;
    use wamn_identity::identity::password::issue_invitation;
    use wamn_identity_protocol::PlatformComponent;
    use wamn_test_infrastructure::database::system;

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn failed_delivery_consumes_only_the_new_invitation() {
        let system = system().await.unwrap();
        let (mut admin, url, members) =
            demo_members(&system, &[("alice", "alice@example.invalid", "Alice")]).await;
        let principal = members[0];
        let mut issuer = connect_database(url.as_str()).await.unwrap();
        let earlier = issue_invitation(
            &mut issuer.client,
            PlatformComponent::IdentityService,
            &principal,
        )
        .await
        .unwrap();
        // A full disk refuses the local mail record.
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let mail = Mailer::Local(tokio::sync::Mutex::new(tokio::fs::File::from_std(full)));
        let reply = invite(
            issuer,
            &mail,
            &"demo".parse().unwrap(),
            principal,
            &mut Event::new(
                EventType::InvitationRequest,
                ClientAddress::Socket("127.0.0.1".parse().unwrap()),
            ),
        )
        .await;
        assert_eq!(reply.status(), StatusCode::SERVICE_UNAVAILABLE);
        let unconsumed: Vec<bool> = sqlx::query_scalar(
            "SELECT token_hash = $1 FROM identity.password_token WHERE consumed_at IS NULL",
        )
        .bind(wamn_digest::bytes_sha256(earlier.secret().as_bytes()).to_string())
        .fetch_all(&mut admin.client)
        .await
        .unwrap();
        assert_eq!(unconsumed, [true]);
    }
}
