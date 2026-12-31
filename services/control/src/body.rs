//! Body handling for native control HTTP endpoints.

use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Full, combinators::UnsyncBoxBody};
use hyper::{Request, Response, StatusCode, body::Incoming};
use wamn_http::native_routes::CONTROL_BODY_READ_TIMEOUT;

pub type HttpBody = UnsyncBoxBody<Bytes, hyper::Error>;

pub fn incoming(request: Request<Incoming>) -> Request<HttpBody> {
    request.map(BodyExt::boxed_unsync)
}

#[derive(Debug)]
pub enum ReadError {
    Invalid,
    TooLarge,
    Timeout,
}

pub async fn read_limited(mut body: HttpBody, maximum: u64) -> Result<Vec<u8>, ReadError> {
    tokio::time::timeout(CONTROL_BODY_READ_TIMEOUT, async {
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|_| ReadError::Invalid)?;
            if let Ok(data) = frame.into_data() {
                if bytes.len().saturating_add(data.len()) as u64 > maximum {
                    return Err(ReadError::TooLarge);
                }
                bytes.extend_from_slice(&data);
            }
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| ReadError::Timeout)?
}

pub(super) fn full(bytes: Bytes) -> HttpBody {
    Full::new(bytes)
        .map_err(|never| match never {})
        .boxed_unsync()
}

pub fn empty_response(status: StatusCode) -> Response<HttpBody> {
    let body = Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed_unsync();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
}
