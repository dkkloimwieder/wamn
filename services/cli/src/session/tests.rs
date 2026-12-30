//! The CLI session file and credential exchange through a local HTTP listener.

use std::{env::VarError, os::unix::fs::PermissionsExt as _, time::Duration};

use anyhow::Context as _;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use cookie::Cookie;
use http_body_util::{BodyExt as _, Full};
use hyper::{
    Method, Response, StatusCode,
    header::{AUTHORIZATION, CONNECTION, COOKIE, ORIGIN, SET_COOKIE},
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};
use url::Url;
use wamn_identity_protocol::{
    records::WEB_CLIENT_ID,
    wire::{self, BrowserRenewal, BrowserSessionResponse, RENEWAL_COOKIE, SESSION_COOKIE},
};

use super::super::Session;
use super::{ControlHost, Credentials, SessionFile, component_verbs, org_audience, session_url};

struct Call {
    request: hyper::http::request::Parts,
    body: Bytes,
}

async fn listen(
    responses: Vec<impl Into<Option<Response<Full<Bytes>>>> + Send + 'static>,
) -> anyhow::Result<(Url, JoinHandle<anyhow::Result<Vec<Call>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = Url::parse(&format!("http://{}", listener.local_addr()?))?;
    let server = tokio::spawn(async move {
        timeout(Duration::from_secs(10), async {
            let mut calls = Vec::new();
            for response in responses {
                let (stream, _) = listener.accept().await?;
                let Some(mut response) = response.into() else {
                    // Drop the connection before sending a response.
                    continue;
                };
                response.headers_mut().insert(CONNECTION, "close".parse()?);
                let (sender, mut received) = tokio::sync::mpsc::unbounded_channel();
                let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                    let sender = sender.clone();
                    let response = response.clone();
                    async move {
                        let (request, body) = request.into_parts();
                        let body = body.collect().await?.to_bytes();
                        assert!(sender.send(Call { request, body }).is_ok());
                        Ok::<_, hyper::Error>(response)
                    }
                });
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await?;
                calls.push(received.recv().await.context("observe the test request")?);
            }
            Ok::<_, anyhow::Error>(calls)
        })
        .await?
    });
    Ok((url, server))
}

fn fixture_session(id: &str, expires_in: u64) -> Session {
    fixture_session_for(id, expires_in, "00112233-4455-6677-8899-aabbccddeeff", "acme")
}

fn fixture_session_for(id: &str, expires_in: u64, subject: &str, org: &str) -> Session {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let expires_at = now + expires_in;
    let claims = json!({
        "iss": "https://identity.example.test",
        "sub": subject,
        "aud": org_audience(&org.parse().unwrap()),
        "exp": expires_at,
        "iat": now,
        "jti": id,
        "client_id": WEB_CLIENT_ID,
    });
    Session {
        access_token: format!(
            "fixture.{}.signature",
            URL_SAFE_NO_PAD.encode(claims.to_string())
        ),
        renewal_token: format!("renewal-{id}"),
        expires_at,
        login_expires_at: now + 3600,
    }
}

fn renewed(session: &Session) -> anyhow::Result<Response<Full<Bytes>>> {
    let times = BrowserSessionResponse {
        sub: "00112233-4455-6677-8899-aabbccddeeff".parse()?,
        expires_at: session.expires_at,
        login_expires_at: session.login_expires_at,
    };
    Ok(Response::builder()
        .header(
            SET_COOKIE,
            Cookie::build((SESSION_COOKIE, session.access_token.as_str()))
                .secure(true)
                .path("/")
                .to_string(),
        )
        .header(
            SET_COOKIE,
            Cookie::build((RENEWAL_COOKIE, session.renewal_token.as_str()))
                .secure(true)
                .path("/")
                .to_string(),
        )
        .body(Full::new(Bytes::from(serde_json::to_vec(&times)?)))?)
}

fn assert_session_call(
    call: &Call,
    url: &Url,
    path: &str,
    session: &Session,
) -> anyhow::Result<()> {
    assert_eq!(call.request.method, Method::POST);
    assert_eq!(call.request.uri.path(), path);
    assert_eq!(
        call.request.headers[ORIGIN],
        url.origin().ascii_serialization()
    );
    assert!(!call.request.headers.contains_key(AUTHORIZATION));
    let cookies = call.request.headers[COOKIE].to_str()?;
    let cookies = Cookie::split_parse(cookies)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!("read fixture request cookies"))?;
    assert!(cookies.iter().any(|cookie| cookie.name() == SESSION_COOKIE && cookie.value() == session.access_token));
    assert!(
        cookies.iter().any(
            |cookie| cookie.name() == RENEWAL_COOKIE && cookie.value() == session.renewal_token
        )
    );
    let request: BrowserRenewal<'_> = serde_json::from_slice(&call.body)?;
    assert_eq!(request.aud, org_audience(&"acme".parse().unwrap()));
    Ok(())
}

fn assert_control_call(call: &Call, operation: &str, session: &Session) -> anyhow::Result<()> {
    assert_eq!(
        call.request.uri.path(),
        component_verbs::route(operation)?
            .path()
            .context("control route path")?
    );
    assert!(call.request.headers[AUTHORIZATION] == format!("Bearer {}", session.access_token));
    Ok(())
}

fn empty(status: StatusCode) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .body(Full::default())
        .unwrap()
}

fn started() -> Response<Full<Bytes>> {
    Response::new(Full::new(Bytes::from_static(
        br#"[{"value":{"job":"test-job"}}]"#,
    )))
}

fn succeeded() -> Response<Full<Bytes>> {
    Response::new(Full::new(Bytes::from_static(
        br#"[{"value":{"state":"succeeded","log":""}}]"#,
    )))
}

async fn deploy(url: &Url) -> anyhow::Result<()> {
    ControlHost {
        url: url.to_string(),
        credentials: Credentials::Supplied(secrecy::SecretBox::default()),
        audience: None,
    }
    .project("app.deploy", &"apps".parse()?, &"dev".parse()?, json!({}))
    .await
}

#[tokio::test]
async fn a_lost_status_read_recovers() -> anyhow::Result<()> {
    let (url, server) = listen(vec![Some(started()), None, Some(succeeded())]).await?;
    deploy(&url).await?;
    let calls = server.await??;
    assert_eq!(
        calls[1].request.uri.path(),
        component_verbs::route("operation.status")?.path().unwrap()
    );
    Ok(())
}

#[tokio::test]
async fn transient_status_responses_recover() -> anyhow::Result<()> {
    for status in [
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::GATEWAY_TIMEOUT,
    ] {
        let (url, server) = listen(vec![started(), empty(status), succeeded()]).await?;
        deploy(&url).await?;
        let calls = server.await??;
        assert_eq!(calls[1].request.uri, calls[2].request.uri);
    }
    Ok(())
}

#[tokio::test]
async fn a_refusal_or_http_500_ends_polling_after_one_read() -> anyhow::Result<()> {
    for response in [
        Response::new(Full::new(Bytes::from_static(
            br#"[{"error":{"code":"forbidden"}}]"#,
        ))),
        empty(StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        let (url, server) = listen(vec![started(), response]).await?;
        assert!(timeout(Duration::from_secs(5), deploy(&url)).await?.is_err());
        let calls = server.await??;
        assert_eq!(calls.len(), 2);
    }
    Ok(())
}

#[tokio::test]
async fn polling_stops_at_the_limit_with_the_last_read_error() -> anyhow::Result<()> {
    let (url, server) = listen(vec![started(), empty(StatusCode::BAD_GATEWAY)]).await?;
    let start = tokio::time::Instant::now();
    let limit = crate::operation_verbs::POLL_LIMIT;
    let deployment = timeout(limit + Duration::from_secs(10), deploy(&url));
    let (result, calls) = tokio::join!(deployment, async {
        let calls = server.await;
        // Once the listener closes, all remaining reads fail to connect.
        tokio::time::pause();
        calls
    });
    calls??;
    assert!(start.elapsed() >= limit);
    assert!(result?.unwrap_err().is::<wamn_http_client::HttpError>());
    Ok(())
}

#[tokio::test]
async fn a_start_command_is_sent_once_on_http_503() -> anyhow::Result<()> {
    let (url, server) = listen(vec![empty(StatusCode::SERVICE_UNAVAILABLE)]).await?;
    let error = deploy(&url).await.unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<component_verbs::StatusError>()
            .unwrap()
            .status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(server.await??.len(), 1);
    Ok(())
}

#[tokio::test]
async fn app_credentials_prefer_the_token_then_the_saved_origin() -> anyhow::Result<()> {
    let config = tempfile::tempdir()?;
    let app_url = "https://stock.example:8443/shop/stock/api";
    let origin = "https://stock.example:8443";
    let session_file = |url| Ok(SessionFile::in_directory(url, config.path()));

    let supplied = ControlHost::select(
        app_url.into(),
        Ok("fixture".into()),
        Err(VarError::NotPresent),
        |_| panic!("a supplied token bypasses the session file"),
    )?;
    assert!(matches!(supplied.credentials, Credentials::Supplied(_)));

    let saved = ControlHost::select(
        app_url.into(),
        Err(VarError::NotPresent),
        Err(VarError::NotPresent),
        session_file,
    )?;
    let Credentials::Saved(file) = &saved.credentials else {
        panic!("use the saved session when the token is unset");
    };
    let expected = SessionFile::in_directory(session_url(origin)?, config.path());
    assert_eq!(file.path, expected.path);

    let result = saved
        .send::<()>(async |_| panic!("a request requires credentials"))
        .await;
    assert!(result.is_err());

    let management = "https://mgmt.stock.example:8443";
    let dev = "https://dev.stock.example:8443";
    for (target, configured, expected) in [
        (app_url, management, management),
        (dev, management, management),
        (dev, origin, dev),
        (dev, "https://mgmt.stock.example", dev),
        (dev, "https://mgmt.other.example:8443", dev),
        (
            "https://a.dev.stock.example:8443",
            management,
            "https://a.dev.stock.example:8443",
        ),
    ] {
        let client = ControlHost::select(
            target.into(),
            Err(VarError::NotPresent),
            Ok(configured.into()),
            session_file,
        )?;
        let Credentials::Saved(file) = client.credentials else {
            panic!("use a saved session without a supplied token");
        };
        assert_eq!(file.origin, session_url(expected)?);
    }
    Ok(())
}

#[tokio::test]
async fn session_files_are_private_and_scoped_to_the_normalized_url() -> anyhow::Result<()> {
    let config = tempfile::tempdir()?;
    let file = SessionFile::in_directory(session_url("https://ACME.example:443")?, config.path());
    let same = SessionFile::in_directory(session_url("https://acme.example/")?, config.path());
    let other = SessionFile::in_directory(session_url("https://other.example/")?, config.path());
    let first = fixture_session("first", 900);
    let second = fixture_session("second", 900);
    let _lock = file.create_and_lock().await?;
    file.save(&first)?;
    other.save(&second)?;
    assert_eq!(file.path, same.path);
    assert_ne!(file.path, other.path);
    assert_eq!(
        file.directory().metadata()?.permissions().mode() & 0o777,
        0o700
    );
    for (file, expected) in [(&same, first), (&other, second)] {
        assert_eq!(file.path.metadata()?.permissions().mode() & 0o777, 0o600);
        let saved = file.required()?;
        assert!(saved.access_token == expected.access_token);
        assert!(saved.renewal_token == expected.renewal_token);
        assert_eq!(saved.expires_at, expected.expires_at);
        assert_eq!(saved.login_expires_at, expected.login_expires_at);
    }
    Ok(())
}

#[tokio::test]
async fn a_control_call_renews_before_expiry() -> anyhow::Result<()> {
    let first = fixture_session("first", 15);
    let second = fixture_session("second", 900);
    let value = json!({"projects": []});
    let (url, server) = listen(vec![
        renewed(&second)?,
        Response::new(Full::new(Bytes::from(serde_json::to_vec(
            &json!([{"value":value}]),
        )?))),
    ])
    .await?;
    let config = tempfile::tempdir()?;
    let file = SessionFile::in_directory(url.clone(), config.path());
    drop(file.create_and_lock().await?);
    file.save(&first)?;
    let client = ControlHost {
        url: url.to_string(),
        credentials: Credentials::Saved(file),
        audience: None,
    };
    assert_eq!(
        client.call("control.mine", &json!({})).await?["projects"],
        value["projects"]
    );
    let calls = server.await??;
    assert_session_call(&calls[0], &url, wire::PASSWORD_RENEW_PATH, &first)?;
    assert_control_call(&calls[1], "control.mine", &second)?;
    let saved = SessionFile::in_directory(url, config.path()).required()?;
    assert!(saved.renewal_token == second.renewal_token);
    assert_eq!(saved.expires_at, second.expires_at);
    Ok(())
}

#[tokio::test]
async fn a_status_poll_renews_once_after_401_and_returns_the_second_error() -> anyhow::Result<()> {
    let first = fixture_session("first", 900);
    let second = fixture_session("second", 900);
    let (url, server) = listen(vec![
        Response::new(Full::new(Bytes::from_static(
            br#"[{"value":{"job":"test-job"}}]"#,
        ))),
        empty(StatusCode::UNAUTHORIZED),
        renewed(&second)?,
        empty(StatusCode::UNAUTHORIZED),
    ])
    .await?;
    let config = tempfile::tempdir()?;
    let file = SessionFile::in_directory(url.clone(), config.path());
    drop(file.create_and_lock().await?);
    file.save(&first)?;
    let client = ControlHost {
        url: url.to_string(),
        credentials: Credentials::Saved(file),
        audience: None,
    };
    let error = client
        .project("app.deploy", &"apps".parse()?, &"dev".parse()?, json!({}))
        .await
        .expect_err("the retried poll must return the server refusal");
    assert!(error.to_string().contains("401"));
    let calls = server.await??;
    assert_control_call(&calls[0], "app.deploy", &first)?;
    assert_control_call(&calls[1], "operation.status", &first)?;
    assert_session_call(&calls[2], &url, wire::PASSWORD_RENEW_PATH, &first)?;
    assert_control_call(&calls[3], "operation.status", &second)?;
    Ok(())
}

#[tokio::test]
async fn renewal_refuses_a_saved_session_for_another_user_or_org() -> anyhow::Result<()> {
    let config = tempfile::tempdir()?;
    let file = SessionFile::in_directory(session_url("https://acme.example")?, config.path());
    drop(file.create_and_lock().await?);
    let rejected = fixture_session("rejected", 900);
    for saved in [
        fixture_session_for(
            "other-user",
            900,
            "10112233-4455-6677-8899-aabbccddeeff",
            "acme",
        ),
        fixture_session_for(
            "other-org",
            900,
            "00112233-4455-6677-8899-aabbccddeeff",
            "other",
        ),
    ] {
        file.save(&saved)?;
        let result = file.renew(Some(&rejected.access_token)).await;
        assert!(
            matches!(result, Err(error) if error.to_string().contains("session user or org changed"))
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_control_call_refuses_a_renewal_for_another_org() -> anyhow::Result<()> {
    let first = fixture_session("first", 900);
    let second = fixture_session_for("second", 900, "00112233-4455-6677-8899-aabbccddeeff", "other");
    let (url, server) = listen(vec![empty(StatusCode::UNAUTHORIZED), renewed(&second)?]).await?;
    let config = tempfile::tempdir()?;
    let file = SessionFile::in_directory(url.clone(), config.path());
    drop(file.create_and_lock().await?);
    file.save(&first)?;
    let client = ControlHost {
        url: url.to_string(),
        credentials: Credentials::Saved(file),
        audience: None,
    };
    let error = client
        .call("control.mine", &json!({}))
        .await
        .expect_err("renewal changed org");
    assert!(error.to_string().contains("session user or org changed"));
    server.await??;
    Ok(())
}

#[tokio::test]
async fn logout_revokes_the_login_and_removes_its_file() -> anyhow::Result<()> {
    let (url, server) = listen(vec![empty(StatusCode::NO_CONTENT)]).await?;
    let config = tempfile::tempdir()?;
    let file = SessionFile::in_directory(url.clone(), config.path());
    let session = fixture_session("owner", 900);
    drop(file.create_and_lock().await?);
    file.save(&session)?;
    assert!(file.revoke().await?);
    let calls = server.await??;
    assert_session_call(&calls[0], &url, wire::PASSWORD_LOGOUT_PATH, &session)?;
    assert!(!file.path.try_exists()?);
    assert!(!file.revoke().await?);
    Ok(())
}
