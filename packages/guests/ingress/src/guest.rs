//! WASI HTTP shell over release route data and typed host invocation.

use crate::bindings;

use bindings::exports::wasi::http::handler::Guest;
use bindings::wasi::http::types::{ErrorCode, Fields, Method, Request, Response};
use wit_bindgen::rt::async_support::{
    FutureReader, FutureWriter, StreamReader, StreamResult, spawn_local,
};

use super::{
    AuthRejection, Backend, BodyReadError, BodyReader, Header, HttpResponse, OperationRequest,
    ProviderError, RequestHead, RouteDefinition, SchemaInvalid, handle_request,
    validate_read_limits,
};

#[path = "entry.rs"]
mod entry;

struct Component;

impl Guest for Component {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let head = match request_head(&request) {
            Ok(head) => head,
            Err(name) => {
                return Ok(send_response(super::detailed_error_response(
                    400,
                    "invalid-header",
                    None,
                    Some(serde_json::json!({"header": name})),
                )));
            }
        };
        let mut backend = GuestBackend;
        let mut body = WasiBody {
            request: Some(request),
            stream: None,
            trailers: None,
            result: None,
        };
        let response = handle_request(&mut backend, &mut body, &head).await;
        drop(body);
        Ok(send_response(response))
    }
}

bindings::export!(Component with_types_in bindings);

struct GuestBackend;
impl Backend for GuestBackend {
    type AuthenticatedCaller = bindings::wamn::ingress::routing::AuthenticatedCaller;
    async fn lookup(
        &mut self,
        method: &str,
        path: &str,
    ) -> Result<Option<RouteDefinition>, ProviderError> {
        bindings::wamn::ingress::routing::lookup(method.to_owned(), path.to_owned())
            .await
            .map_err(|()| ProviderError)?
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| ProviderError)
    }
    async fn authenticate(
        &mut self,
        route: &RouteDefinition,
        headers: &[Header],
        body: &[u8],
    ) -> Result<Option<Self::AuthenticatedCaller>, AuthRejection> {
        bindings::wamn::ingress::routing::authenticate(
            route.attachment_id.clone(),
            headers.to_vec(),
            body.to_vec(),
        )
        .await
    }
    async fn finish(&mut self, caller: Self::AuthenticatedCaller, status: u16) {
        bindings::wamn::ingress::routing::finish(caller, status).await;
    }
    fn validate_input(
        &mut self,
        route: &RouteDefinition,
        payload: &str,
    ) -> Result<(), SchemaInvalid> {
        validate_read_limits(route, payload)
    }
    async fn invoke(
        &mut self,
        route: &RouteDefinition,
        request: OperationRequest<&Self::AuthenticatedCaller>,
    ) -> HttpResponse {
        entry::invoke(route, request).await
    }
}

struct WasiBody {
    request: Option<Request>,
    stream: Option<StreamReader<u8>>,
    trailers: Option<FutureReader<Result<Option<Fields>, ErrorCode>>>,
    result: Option<FutureWriter<Result<(), ErrorCode>>>,
}

impl BodyReader for WasiBody {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, BodyReadError> {
        // Only signature routes read the body before authentication.
        if let Some(request) = self.request.take() {
            let (result, receiver) = bindings::wit_future::new(|| Ok(()));
            let (stream, trailers) = Request::consume_body(request, receiver);
            self.stream = Some(stream);
            self.trailers = Some(trailers);
            self.result = Some(result);
        }
        let Some(stream) = self.stream.as_mut() else {
            return Ok(None);
        };
        loop {
            let (status, bytes) = stream.read(Vec::with_capacity(8192)).await;
            match status {
                StreamResult::Complete(_) if !bytes.is_empty() => return Ok(Some(bytes)),
                StreamResult::Complete(_) => {}
                StreamResult::Cancelled => return Err(BodyReadError),
                StreamResult::Dropped => break,
            }
        }
        self.stream.take();
        // A closed stream alone does not establish successful body reception.
        let trailers = self
            .trailers
            .take()
            .expect("request body has trailers future");
        trailers.await.map_err(|_| BodyReadError)?;
        Ok(None)
    }
}

fn request_head(request: &Request) -> Result<RequestHead, String> {
    let method = match request.get_method() {
        Method::Get => "GET".to_string(),
        Method::Head => "HEAD".to_string(),
        Method::Post => "POST".to_string(),
        Method::Put => "PUT".to_string(),
        Method::Delete => "DELETE".to_string(),
        Method::Connect => "CONNECT".to_string(),
        Method::Options => "OPTIONS".to_string(),
        Method::Trace => "TRACE".to_string(),
        Method::Patch => "PATCH".to_string(),
        Method::Other(method) => method,
    };
    let headers: Vec<Header> = request
        .get_headers()
        .copy_all()
        .into_iter()
        .map(|(name, value)| {
            let value = wamn_routes::header_text(&name, value).map_err(str::to_owned)?;
            Ok(Header { name, value })
        })
        .collect::<Result<_, String>>()?;
    // Origin-form HTTP requests carry their authority in the Host header.
    let authority = request.get_authority().unwrap_or_else(|| {
        headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case("host"))
            .map_or_default(|header| header.value.clone())
    });
    Ok(RequestHead {
        method,
        authority,
        target: request
            .get_path_with_query()
            .unwrap_or_else(|| "/".to_string()),
        headers,
    })
}

fn send_response(response: HttpResponse) -> Response {
    let headers = Fields::new();
    for (name, value) in response.cache_headers() {
        let _ = headers.set(name, &[value.into_bytes()]);
    }
    if !response.body.is_empty() {
        let _ = headers.set("content-type", &[b"application/json".to_vec()]);
    }
    let (mut writer, reader) = bindings::wit_stream::new::<u8>();
    let (trailers, trailer_reader) = bindings::wit_future::new(|| Ok(None));
    let (outgoing, _sent) = Response::new(headers, Some(reader), trailer_reader);
    let _ = outgoing.set_status_code(response.status);
    // The host consumes the stream after handle returns the response.
    spawn_local(async move {
        let _ = writer.write_all(response.body).await;
        drop(writer);
        let _ = trailers.write(Ok(None)).await;
    });
    outgoing
}
