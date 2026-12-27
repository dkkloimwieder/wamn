//! Native server-sent notifications for public read operations.

#[cfg(test)]
mod live;
mod project;

use super::commands::WorkloadDrain;
use http_body_util::{BodyExt as _, StreamBody};
use hyper::body::{Bytes, Frame};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::time::Instant;
use wamn_app::app_config::{AppConfig, AppOperationType, ReadModel};
use wamn_app::ingress::{AuthRejection, Header, RoutePolicy, unauthorized};
use wamn_broker::nats::NativeConnection;
use wamn_engine::ingress::IngressRouting;
use wamn_http::native_routes::{error_response, request_headers};
use wamn_package::{AttachmentAuthPolicy, sealed_operation_reference};
use wamn_registry::ProjectEnvKey;
use wasmtime_wasi_http::WasiBody;

type Response = hyper::Response<WasiBody>;
type Changes = BTreeSet<ReadModel>;

pub(super) struct Updates {
    native: Arc<NativeConnection>,
    drain: Arc<WorkloadDrain>,
    projects: Mutex<BTreeMap<ProjectEnvKey, project::Project>>,
}

struct Query<'a> {
    reference: &'a str,
    models: Option<&'a Changes>,
    next: Instant,
    dirty: bool,
}

fn queries<'a>(app: &'a AppConfig, input: &str) -> Option<Vec<Query<'a>>> {
    if input.is_empty() || input.len() > 8192 {
        return None;
    }
    let mut queries = Vec::new();
    for (index, (field, value)) in url::form_urlencoded::parse(input.as_bytes()).enumerate() {
        if index >= 64 || field != "query" {
            return None;
        }
        let (id, operation) =
            app.components
                .iter()
                .flat_map(|c| &c.operations)
                .find(|(id, op)| {
                    op.public
                        && op.type_ == Some(AppOperationType::Read)
                        && sealed_operation_reference(id.as_str()) == value
                })?;
        let reference = sealed_operation_reference(id.as_str());
        if !queries.iter().any(|q: &Query| q.reference == reference) {
            queries.push(Query {
                reference,
                models: operation
                    .read_models
                    .as_ref()
                    .filter(|models| !models.is_empty()),
                next: Instant::now(),
                dirty: false,
            });
        }
    }
    (!queries.is_empty()).then_some(queries)
}

async fn authorize(
    routing: &IngressRouting,
    key: &ProjectEnvKey,
    headers: &[Header],
    queries: &[Query<'_>],
) -> Result<(), AuthRejection> {
    let caller = routing
        .authenticate_policy(
            key,
            &"updates".parse().expect("canonical attachment name"),
            RoutePolicy {
                policy: &AttachmentAuthPolicy::PatAndSession,
            },
            headers,
            &[],
        )
        .await?
        .ok_or_else(unauthorized)?;
    if queries.iter().all(|query| caller.permits(query.reference)) {
        Ok(())
    } else {
        Err(AuthRejection {
            status: 403,
            code: "permission_denied".into(),
        })
    }
}

impl Updates {
    pub(super) fn new(native: Arc<NativeConnection>, drain: Arc<WorkloadDrain>) -> Self {
        Self {
            native,
            drain,
            projects: Mutex::default(),
        }
    }

    pub(super) async fn http(
        self: Arc<Self>,
        routing: Arc<IngressRouting>,
        app: Arc<AppConfig>,
        mut unbound: watch::Receiver<()>,
        request: hyper::Request<WasiBody>,
    ) -> Response {
        if self.drain.is_draining() {
            return unavailable();
        }
        if request.method() != hyper::Method::GET {
            return error_response(405, "method_not_allowed");
        }
        if request.uri().path() != format!("/api/{}/updates", app.app) {
            return error_response(400, "invalid_input");
        }
        let headers = match request_headers(request.headers()) {
            Ok(headers) => headers,
            Err(response) => return response,
        };
        let uri = request.into_parts().0.uri;
        let (mut reply, response) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let key = wamn_registry::project_env_key(&app.org, &app.project, &app.env);
            let Some(mut queries) = queries(&app, uri.query().unwrap_or_default()) else {
                let _ = reply.send(error_response(400, "invalid_input"));
                return;
            };
            let open = async {
                authorize(&routing, &key, &headers, &queries)
                    .await
                    .map_err(|error| error_response(error.status, &error.code))?;
                let followed: Vec<_> = queries
                    .iter()
                    .filter(|q| q.models.is_some())
                    .map(|q| q.reference)
                    .collect();
                let changes = if followed.is_empty() {
                    None
                } else {
                    Some(self.subscribe(&key).await.ok_or_else(unavailable)?)
                };
                Ok((changes, event("ready", &followed)))
            };
            let (mut changes, ready) = tokio::select! {
                biased;
                () = reply.closed() => return,
                () = self.drain.draining() => return,
                _ = unbound.changed() => return,
                result = open => match result {
                    Ok(pair) => pair,
                    Err(error) => { let _ = reply.send(error); return; }
                }
            };
            let (frames, body) = frame_channel();
            if frames.try_send(ready).is_err() || reply.send(body).is_err() {
                return;
            }
            let mut checks = interval(30);
            let stream = async {
                loop {
                    let next = queries.iter().filter(|q| q.dirty).map(|q| q.next).min();
                    tokio::select! {
                        biased;
                        _ = checks.tick() => {
                            if authorize(&routing, &key, &headers, &queries).await.is_err() {
                                return;
                            }
                            continue;
                        }
                        () = async { tokio::time::sleep_until(next.expect("pending change")).await }, if next.is_some() => {}
                        result = async { changes.as_mut().expect("active subscription").recv().await }, if changes.is_some() => {
                            let Ok(models) = result else { return };
                            mark_changed(&mut queries, &models);
                        }
                    }
                    let due = due_queries(&mut queries);
                    if !due.is_empty() && frames.try_send(event("changed", &due)).is_err() {
                        return;
                    }
                }
            };
            tokio::select! {
                biased;
                () = self.drain.draining() => (),
                _ = unbound.changed() => (),
                () = frames.closed() => (),
                () = comments(&frames) => (),
                () = stream => (),
            }
        });
        response.await.unwrap_or_else(|_| unavailable())
    }
}

fn interval(seconds: u64) -> tokio::time::Interval {
    let period = Duration::from_secs(seconds);
    let mut timer = tokio::time::interval_at(Instant::now() + period, period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer
}

fn mark_changed(queries: &mut [Query<'_>], models: &Changes) {
    for query in queries {
        query.dirty |= query.models.is_some_and(|read| !read.is_disjoint(models));
    }
}

fn due_queries<'a>(queries: &mut [Query<'a>]) -> Vec<&'a str> {
    let now = Instant::now();
    let mut due = Vec::new();
    for query in queries {
        if query.dirty && now >= query.next {
            query.dirty = false;
            query.next = now + Duration::from_secs(1);
            due.push(query.reference);
        }
    }
    due
}

fn unavailable() -> Response {
    error_response(503, "updates_unavailable")
}

fn event(name: &str, queries: &[&str]) -> Bytes {
    let data = serde_json::to_string(queries).expect("string array");
    format!("event: {name}\ndata: {data}\n\n").into()
}

async fn comments(frames: &mpsc::Sender<Bytes>) {
    let mut timer = interval(15);
    loop {
        timer.tick().await;
        if frames.try_send(Bytes::from_static(b": \n\n")).is_err() {
            return;
        }
    }
}

fn frame_channel() -> (mpsc::Sender<Bytes>, Response) {
    let (sender, body) = mpsc::channel(4);
    let frames = futures_util::stream::unfold(body, |mut body| async move {
        let bytes = body.recv().await?;
        (!body.is_closed()).then_some((Ok(Frame::data(bytes)), body))
    });
    let response = hyper::Response::builder()
        .header("content-type", "text/event-stream")
        .header("cache-control", "private, no-store, no-transform")
        .header("x-accel-buffering", "no")
        .body(StreamBody::new(frames).boxed_unsync())
        .expect("static stream headers");
    (sender, response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn slow_reader_ends_the_stream() {
        let (frames, mut response) = frame_channel();
        tokio::time::timeout(Duration::from_secs(76), async move {
            comments(&frames).await;
            assert_eq!(frames.capacity(), 0);
        })
        .await
        .unwrap();
        assert!(response.body_mut().frame().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn sends_immediately_then_keeps_the_last_change() {
        let mut queries = [Query {
            reference: "a:b/c",
            models: None,
            next: Instant::now(),
            dirty: true,
        }];
        assert_eq!(due_queries(&mut queries), ["a:b/c"]);
        tokio::time::advance(Duration::from_millis(999)).await;
        queries[0].dirty = true;
        assert!(due_queries(&mut queries).is_empty());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(due_queries(&mut queries), ["a:b/c"]);
        assert!(due_queries(&mut queries).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn bulk_changes_send_one_event() -> anyhow::Result<()> {
        let mut models = Changes::new();
        for name in ["issue", "comment"] {
            models.insert(ReadModel {
                package: "tracker".parse()?,
                model: name.parse()?,
            });
        }
        let mut queries = [Query {
            reference: "a:b/c",
            models: Some(&models),
            next: Instant::now(),
            dirty: false,
        }];
        for _ in 0..1000 {
            mark_changed(&mut queries, &models);
        }
        assert_eq!(due_queries(&mut queries), ["a:b/c"]);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(due_queries(&mut queries).is_empty());
        Ok(())
    }
}
