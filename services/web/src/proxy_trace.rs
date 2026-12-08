//! Trace the HTTP exchange while preserving the streaming response.

use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::task::{Context, Poll};

use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::{Request, Response};
use hyper_util::client::legacy::connect::capture_connection;
use opentelemetry::propagation::Injector;
use tracing::{Instrument as _, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

use crate::{Proxy, ProxyBody};

impl Proxy {
    pub(super) async fn send(
        &self,
        mut request: Request<ProxyBody>,
        upstream: &'static str,
    ) -> Result<Response<ResponseBody>, hyper_util::client::legacy::Error> {
        let forward = Span::current();
        let context = forward.context();
        let headers = request.headers_mut();
        headers.remove("traceparent");
        headers.remove("tracestate");
        opentelemetry::global::get_text_map_propagator(|propagator| {
            propagator.inject_context(&context, &mut TraceHeaders(headers));
        });

        let outbound = tracing::info_span!("wamn.edge.outbound", upstream);
        if outbound.is_disabled() {
            return self.client.request(request).await.map(|response| {
                response.map(|body| ResponseBody {
                    body,
                    transfer: None,
                })
            });
        }

        async {
            let connection = capture_connection(&mut request);
            let mut response = pin!(self.client.request(request));
            let mut connecting = Some(tracing::info_span!("wamn.edge.connect"));
            let mut first_byte = None;
            let response = poll_fn(|cx| {
                let result = response.as_mut().poll(cx);
                // Hyper publishes the selected connection as part of polling
                // the request, before it starts to send it on that connection.
                if connecting.is_some() && connection.connection_metadata().is_some() {
                    drop(connecting.take());
                    first_byte = Some(tracing::info_span!("wamn.edge.first_byte"));
                }
                result
            })
            .await;
            drop(first_byte);
            drop(connecting);
            Ok(response?.map(|body| ResponseBody {
                transfer: (!body.is_end_stream()).then(|| BodyTrace {
                    forward,
                    outbound: Span::current(),
                    transfer: tracing::info_span!("wamn.edge.body"),
                }),
                body,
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
    body: Incoming,
    transfer: Option<BodyTrace>,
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
        if self.body.is_end_stream() || matches!(&frame, Poll::Ready(None | Some(Err(_)))) {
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
            let proxy = crate::proxy(include_bytes!("fixtures/rollout-ca.pem"))?;
            let request = Request::builder()
                .uri(format!("http://{address}/"))
                .header("traceparent", "invalid incoming header")
                .body(
                    Empty::<Bytes>::new()
                        .map_err(|never| match never {})
                        .boxed_unsync(),
                )?;
            let edge = tracing::info_span!("wamn.edge.forward");
            let context = edge.context();
            let response = proxy.send(request, "host").instrument(edge).await?;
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
