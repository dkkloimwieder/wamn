use super::*;
use http_body_util::Full;
use hyper::{Request, Response, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::task::JoinHandle;
use tracing_subscriber::fmt::MakeWriter;

struct Logs(Arc<Mutex<Vec<u8>>>);

impl<'a> MakeWriter<'a> for Logs {
    type Writer = <Mutex<Vec<u8>> as MakeWriter<'a>>::Writer;

    fn make_writer(&'a self) -> Self::Writer {
        self.0.make_writer()
    }
}

pub(crate) async fn server(
    status: u16,
    body: Value,
    inspect: impl Fn(Request<bytes::Bytes>) + Send + Sync + 'static,
) -> anyhow::Result<(String, JoinHandle<anyhow::Result<()>>)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let service = service_fn(|request: Request<Incoming>| async {
            let (parts, body_bytes) = request.into_parts();
            inspect(Request::from_parts(
                parts,
                body_bytes.collect().await?.to_bytes(),
            ));
            Ok::<_, anyhow::Error>(
                Response::builder()
                    .status(status)
                    .body(Full::new(bytes::Bytes::from(body.to_string())))?,
            )
        });
        http1::Builder::new()
            .keep_alive(false)
            .serve_connection(TokioIo::new(stream), service)
            .await?;
        Ok(())
    });
    Ok((endpoint, task))
}

pub(crate) fn api(endpoint: &str) -> anyhow::Result<KubernetesApi> {
    let mut config = kube::Config::new(endpoint.parse()?);
    config.default_namespace = "acme".into();
    Ok(KubernetesApi::from_config(config)?)
}

pub(crate) fn identity(endpoint: String) -> PushIdentity {
    PushIdentity {
        project: "example".into(),
        cluster_issuer:
            "https://container.googleapis.com/v1/projects/example/locations/us/clusters/test".into(),
        endpoint: Some(endpoint),
    }
}

fn capture() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
    let logs = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(Logs(Arc::clone(&logs)))
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    tracing::warn!("capture check");
    (logs, guard)
}

#[tokio::test]
async fn registry_token_exchange_keeps_credentials_private() -> anyhow::Result<()> {
    let (logs, _guard) = capture();
    let subject = uuid::Uuid::new_v4().to_string();
    let access = uuid::Uuid::new_v4().to_string();
    let expiration = Utc::now() + TimeDelta::minutes(12);
    let org = "acme".parse()?;
    let check_error = |error: anyhow::Error, status: u16| {
        for text in [format!("{error:#}"), format!("{error:?}")] {
            assert!(!text.contains(&subject) && !text.contains(&access));
            assert!(text.contains(&status.to_string()));
        }
    };
    for status in [403, 200] {
        let (url, task) = server(status, json!({"status":subject}), |_| {}).await?;
        let result = identity(String::new())
            .issue(&api(&url)?, &org, String::new())
            .await;
        task.await??;
        check_error(result.unwrap_err(), status);
    }
    for (status, body, valid) in [
        (403, json!({"error":access}), false),
        (
            200,
            json!({"access_token":access,"expires_in":subject}),
            false,
        ),
        (200, json!({"access_token":access,"expires_in":3600}), true),
        (200, json!({"access_token":access}), true),
    ] {
        let (url, kube) = server(
            201,
            json!({"status":{"token":subject,"expirationTimestamp":expiration}}),
            |request| {
                assert_eq!(request.method(), hyper::Method::POST);
                assert_eq!(
                    request.uri().path(),
                    "/api/v1/namespaces/acme/serviceaccounts/wamn-publish-acme/token"
                );
                let body: Value = serde_json::from_slice(request.body()).unwrap();
                assert_eq!(
                    body["spec"],
                    json!({"audiences":["example.svc.id.goog"],"expirationSeconds":900})
                );
            },
        )
        .await?;
        let expected = format!(
            "identitynamespace:example.svc.id.goog:{}",
            identity(String::new()).cluster_issuer
        );
        let fallback = body.get("expires_in").is_none();
        let marker = subject.clone();
        let (sts, exchange) = server(status, body, move |request| {
            assert_eq!(request.method(), hyper::Method::POST);
            assert_eq!(request.uri().path(), "/v1/token");
            assert_eq!(
                request.headers()[hyper::header::CONTENT_TYPE],
                "application/x-www-form-urlencoded"
            );
            assert!(!request.headers().contains_key(hyper::header::AUTHORIZATION));
            let mut fields: Vec<_> = url::form_urlencoded::parse(request.body()).collect();
            fields.sort_unstable();
            assert!(fields.iter().map(|(k, v)| (k.as_ref(), v.as_ref())).eq([
                ("audience", expected.as_str()),
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange"
                ),
                (
                    "requested_token_type",
                    "urn:ietf:params:oauth:token-type:access_token"
                ),
                ("scope", "https://www.googleapis.com/auth/cloud-platform"),
                ("subject_token", marker.as_str()),
                ("subject_token_type", "urn:ietf:params:oauth:token-type:jwt"),
            ]));
        })
        .await?;
        let start = Utc::now();
        let result = identity(format!("{sts}/v1/token"))
            .issue(&api(&url)?, &org, "registry".into())
            .await;
        kube.await??;
        tokio::time::timeout(REQUEST_TIMEOUT, exchange).await???;
        if valid {
            let result = result?;
            assert_eq!(result.username.as_deref(), Some("oauth2accesstoken"));
            assert!(result.password.is_some_and(|value| value == access));
            let expires = result.expires_at.unwrap().parse::<DateTime<Utc>>()?;
            if fallback {
                assert_eq!(expires.timestamp(), expiration.timestamp());
            } else {
                assert!(
                    (start.timestamp() + 3600..=Utc::now().timestamp() + 3600)
                        .contains(&expires.timestamp())
                );
            }
        } else {
            check_error(result.unwrap_err(), status);
        }
    }
    let logs = logs.lock().unwrap();
    let text = std::str::from_utf8(&logs)?;
    assert!(text.contains("capture check"));
    assert!(!text.contains(&subject) && !text.contains(&access));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn registry_token_exchange_times_out() -> anyhow::Result<()> {
    let (logs, _guard) = capture();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let start = tokio::time::Instant::now();
    let marker = uuid::Uuid::new_v4().to_string();
    let subject = Subject {
        token: marker.clone(),
        expiration: Utc::now() + TimeDelta::minutes(15),
    };
    let error = exchange(&endpoint, "example", "issuer", subject, String::new())
        .await
        .unwrap_err();
    assert_eq!(start.elapsed(), std::time::Duration::from_secs(10));
    assert!(!format!("{error:#} {error:?}").contains(&marker));
    let logs = logs.lock().unwrap();
    assert!(!std::str::from_utf8(&logs)?.contains(&marker));
    Ok(())
}

#[tokio::test]
async fn registry_token_without_identity_returns_only_the_publishing_address() -> anyhow::Result<()>
{
    let registry = Registry::new(
        "registry:5000/org-acme".into(),
        Some(PodRegistry {
            publishing: "localhost:5001".into(),
            address: "registry:5000".into(),
        }),
        None,
    );
    let result = registry
        .issue(&api("http://127.0.0.1:0")?, &"acme".parse()?)
        .await?;
    let answer = wamn_routes::host_operations::REGISTRY_TOKEN_ISSUE.answer(result)?;
    assert!(answer.eq(&json!({"registry":"localhost:5001/org-acme"})));
    Ok(())
}
