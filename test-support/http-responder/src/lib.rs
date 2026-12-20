use std::{
    io::{self, Write},
    sync::Mutex,
    time::Duration,
};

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
use tokio::net::TcpListener;

/// Serve fixed HTTP/1.1 answers until the caller drops the future.
pub async fn serve<W>(listener: TcpListener, token: String, log: W) -> io::Result<()>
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
        let response = if parts
            .headers
            .get(AUTHORIZATION)
            .is_some_and(|value| value == authorization.as_str())
        {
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
    Response::builder()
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
