use std::{
    collections::{HashMap, HashSet},
    fmt,
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use futures_util::{StreamExt, stream::FuturesUnordered};
use http_body_util::{BodyExt, Full};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{AUTHORIZATION, CONTENT_TYPE},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::{net::TcpListener, time::Instant};
use url::form_urlencoded;
use uuid::Uuid;

const LIFETIME: Duration = Duration::from_secs(70);

pub struct Client {
    pub id: String,
    pub secret: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

impl Client {
    fn matches(&self, authorization: &str) -> bool {
        let Some(encoded) = authorization.strip_prefix("Basic ") else {
            return false;
        };
        let Ok(bytes) = BASE64_STANDARD.decode(encoded) else {
            return false;
        };
        let Some((id, secret)) = str::from_utf8(&bytes).ok().and_then(|s| s.split_once(':')) else {
            return false;
        };
        matches_field(id, &self.id) && matches_field(secret, &self.secret)
    }
}

fn matches_field(encoded: &str, expected: &str) -> bool {
    form_urlencoded::parse(encoded.as_bytes()).eq([(expected.into(), "".into())])
}

#[derive(Default)]
struct State {
    requests: usize,
    issued: HashMap<String, Instant>,
}

#[derive(Clone, Default)]
pub struct Tokens(Arc<Mutex<State>>);

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens").finish_non_exhaustive()
    }
}

impl Tokens {
    pub fn requests(&self) -> usize {
        self.0.lock().unwrap().requests
    }

    /// Includes expired tokens so callers can check the entire event history.
    pub fn issued(&self) -> HashSet<String> {
        self.0.lock().unwrap().issued.keys().cloned().collect()
    }

    fn accepts(&self, authorization: &str) -> bool {
        authorization.strip_prefix("Bearer ").is_some_and(|token| {
            self.0
                .lock()
                .unwrap()
                .issued
                .get(token)
                .is_some_and(|time| time.elapsed() < LIFETIME)
        })
    }

    async fn exchange(
        &self,
        client: Option<&Client>,
        authorization: &str,
        body: Incoming,
    ) -> Response<Full<Bytes>> {
        self.0.lock().unwrap().requests += 1;
        let grant = body.collect().await.is_ok_and(|body| {
            form_urlencoded::parse(&body.to_bytes())
                .filter(|(key, _)| key == "grant_type")
                .map(|(_, value)| value)
                .eq(["client_credentials"])
        });
        if !grant || !client.is_some_and(|client| client.matches(authorization)) {
            return json_response(
                StatusCode::UNAUTHORIZED,
                &json!({"error": "invalid_client"}),
            );
        }
        let token = Uuid::new_v4().simple().to_string();
        let response = json_response(
            StatusCode::OK,
            &json!({
                "access_token": token, "token_type": "bearer", "expires_in": LIFETIME.as_secs()
            }),
        );
        self.0.lock().unwrap().issued.insert(token, Instant::now());
        response
    }
}

/// Serve fixed HTTP/1.1 answers until the caller drops the future.
pub async fn serve<W>(
    listener: TcpListener,
    token: String,
    client: Option<Client>,
    tokens: Tokens,
    log: W,
) -> io::Result<()>
where
    W: Write + Send + 'static,
{
    let authorization = format!("Bearer {token}");
    let log = Mutex::new(log);
    let mut routes = matchit::Router::new();
    routes
        .insert("/part/{number}", ())
        .expect("valid part route");
    let service = service_fn(|request: Request<Incoming>| async {
        let (parts, body) = request.into_parts();
        let path = parts.uri.path();
        let number = routes
            .at(path)
            .ok()
            .and_then(|route| route.params.get("number"));
        let auth = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let response = if parts.method == Method::POST && path == "/oauth/token" {
            tokens.exchange(client.as_ref(), auth, body).await
        } else if auth == authorization || (number.is_some() && tokens.accepts(auth)) {
            answer(&parts, number, body).await
        } else {
            empty(StatusCode::UNAUTHORIZED)
        };
        writeln!(
            log.lock().unwrap(),
            "{} {path} {}",
            parts.method,
            response.status().as_u16()
        )?;
        if response.status() == StatusCode::OK
            && parts.method == Method::GET
            && number == Some("slow")
        {
            // Stay five seconds beyond the bound HTTP deadline in crates/http/src/transport.rs.
            tokio::time::sleep(wamn_app::MAX_HOST_CALL_DURATION + Duration::from_secs(5)).await;
        }
        Ok::<_, io::Error>(response)
    });
    let mut connections = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                connections.push(http1::Builder::new().serve_connection(TokioIo::new(stream), &service));
            }
            _ = connections.next(), if !connections.is_empty() => {}
        }
    }
}

async fn answer(
    parts: &hyper::http::request::Parts,
    number: Option<&str>,
    body: Incoming,
) -> Response<Full<Bytes>> {
    let value = match (&parts.method, number) {
        (&Method::GET, Some("missing")) => return empty(StatusCode::NOT_FOUND),
        (&Method::GET, Some("fail")) => return empty(StatusCode::INTERNAL_SERVER_ERROR),
        (&Method::GET, Some(n)) => json!({"number": n, "name": format!("Part {n}")}),
        (&Method::PUT, Some(n)) => {
            let media = parts
                .headers
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<mime::Mime>().ok());
            if media.is_none_or(|m| m.essence_str() != "application/json")
                || !body
                    .collect()
                    .await
                    .is_ok_and(|bytes| serde_json::from_slice::<Value>(&bytes.to_bytes()).is_ok())
            {
                return empty(StatusCode::BAD_REQUEST);
            }
            json!({"number": n, "stored": false})
        }
        _ => return empty(StatusCode::NOT_FOUND),
    };
    json_response(StatusCode::OK, &value)
}

fn json_response(status: StatusCode, value: &Value) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(value.to_string())))
        .unwrap()
}

fn empty(status: StatusCode) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .body(Full::default())
        .unwrap()
}
