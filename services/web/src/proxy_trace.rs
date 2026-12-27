//! Trace the HTTP exchange while preserving the streaming response.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::{Request, Response};
use opentelemetry::propagation::Injector;
use tracing::{Instrument as _, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

use crate::upstream::{Destination, Lease};
use crate::{Proxy, ProxyBody};

impl Proxy {
    pub(super) async fn send(
        &self,
        mut request: Request<ProxyBody>,
        destination: Destination,
    ) -> anyhow::Result<Response<ResponseBody>> {
        let forward = Span::current();
        let context = forward.context();
        let headers = request.headers_mut();
        headers.remove("traceparent");
        headers.remove("tracestate");
        opentelemetry::global::get_text_map_propagator(|propagator| {
            propagator.inject_context(&context, &mut TraceHeaders(headers));
        });

        let upstream = destination.label();
        let outbound = tracing::info_span!("wamn.edge.outbound", upstream);
        let trace_body = !outbound.is_disabled();
        async {
            let (response, lease) = self.request(request, destination).await?;
            Ok(response.map(|body| {
                let transfer = (!body.is_end_stream() && trace_body).then(|| BodyTrace {
                    forward,
                    outbound: Span::current(),
                    transfer: tracing::info_span!("wamn.edge.body"),
                });
                ResponseBody::new(body, lease, transfer)
            }))
        }
        .instrument(outbound)
        .await
    }
}

struct TraceHeaders<'a>(&'a mut HeaderMap);

impl Injector for TraceHeaders<'_> {
    fn set(&mut self, key: &str, value: String) {
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(key), HeaderValue::try_from(value)) {
            self.0.insert(name, value);
        }
    }
}

pub(super) struct ResponseBody {
    pub(super) stream_permit: Option<tokio::sync::OwnedSemaphorePermit>,
    body: Incoming,
    lease: Option<Lease>,
    transfer: Option<BodyTrace>,
}

impl ResponseBody {
    fn new(body: Incoming, lease: Lease, transfer: Option<BodyTrace>) -> Self {
        let lease = if body.is_end_stream() {
            lease.reuse();
            None
        } else {
            Some(lease)
        };
        Self {
            stream_permit: None,
            body,
            lease,
            transfer,
        }
    }
}

struct BodyTrace {
    forward: Span,
    outbound: Span,
    transfer: Span,
}

impl Drop for BodyTrace {
    fn drop(&mut self) {
        // The exporter uses the last exit as the end time for entered spans.
        self.forward
            .in_scope(|| self.outbound.in_scope(|| self.transfer.in_scope(|| ())));
    }
}

impl Body for ResponseBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        if matches!(&frame, Poll::Ready(Some(Err(_)))) {
            drop(self.lease.take());
            drop(self.stream_permit.take());
            drop(self.transfer.take());
        } else if self.body.is_end_stream()
            || matches!(&frame, Poll::Ready(None))
            || matches!(&frame, Poll::Ready(Some(Ok(frame))) if frame.is_trailers())
        {
            if let Some(lease) = self.lease.take() {
                lease.reuse();
            }
            drop(self.stream_permit.take());
            drop(self.transfer.take());
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::convert::Infallible;
    use std::time::Duration;

    use bytes::Bytes;
    use http_body_util::{BodyExt as _, Empty};
    use hyper::body::Incoming;
    use hyper::service::service_fn;
    use hyper::{Request, Response};
    use hyper_util::rt::TokioIo;
    use opentelemetry::propagation::TextMapPropagator as _;
    use opentelemetry::trace::{TraceContextExt as _, TracerProvider as _};
    use opentelemetry_sdk::propagation::TraceContextPropagator;
    use opentelemetry_sdk::trace::SdkTracerProvider;
    use tracing::{Instrument as _, instrument::WithSubscriber as _};
    use tracing_opentelemetry::OpenTelemetrySpanExt as _;
    use tracing_subscriber::layer::SubscriberExt as _;

    #[tokio::test]
    async fn forwarded_request_uses_the_edge_parent() -> anyhow::Result<()> {
        opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
        let provider = SdkTracerProvider::builder().build();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("web-test")));
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let address = listener.local_addr()?;
            let upstream = tokio::spawn(async move {
                let (stream, _) = listener.accept().await?;
                let service = service_fn(|mut request: Request<Incoming>| async move {
                    let mut response = Response::new(Empty::<Bytes>::new());
                    if let Some(parent) = request.headers_mut().remove("traceparent") {
                        response.headers_mut().insert("traceparent", parent);
                    }
                    Ok::<_, Infallible>(response)
                });
                hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), service)
                    .await?;
                Ok::<_, anyhow::Error>(())
            });
            let proxy = crate::proxy(
                include_bytes!("fixtures/rollout-ca.pem"),
                Duration::from_secs(3),
            )?;
            let request = Request::builder()
                .uri(format!("http://{address}/"))
                .header(hyper::header::HOST, address.to_string())
                .header("traceparent", "invalid incoming header")
                .body(
                    Empty::<Bytes>::new()
                        .map_err(|never| match never {})
                        .boxed_unsync(),
                )?;
            let edge = tracing::info_span!("wamn.edge.forward");
            let context = edge.context();
            let response = proxy
                .send(request, crate::Destination::Host)
                .instrument(edge)
                .await?;
            let headers = HashMap::from([(
                "traceparent".to_owned(),
                response.headers()["traceparent"].to_str()?.to_owned(),
            )]);
            let propagated = TraceContextPropagator::new().extract(&headers);
            let sent = propagated.span();
            let expected = context.span();
            assert_eq!(
                sent.span_context().trace_id(),
                expected.span_context().trace_id()
            );
            assert_eq!(
                sent.span_context().span_id(),
                expected.span_context().span_id()
            );
            assert_eq!(
                sent.span_context().is_sampled(),
                expected.span_context().is_sampled()
            );
            upstream.await??;
            Ok::<_, anyhow::Error>(())
        })
        .with_subscriber(subscriber)
        .await?
    }
}
