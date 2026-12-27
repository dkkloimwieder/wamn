//! Native server-sent notifications for public read operations and screen topics.

#[cfg(test)]
mod live;
mod project;

use super::commands::WorkloadDrain;
use http_body_util::{BodyExt as _, StreamBody};
use hyper::body::{Bytes, Frame};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore, mpsc, watch};
use tokio::time::Instant;
use wamn_app::app_config::{AppConfig, AppOperationType, ReadModel};
use wamn_app::ingress::{AuthRejection, Header, RoutePolicy, unauthorized};
use wamn_broker::nats::NativeConnection;
use wamn_engine::ingress::IngressRouting;
use wamn_event::{TopicSource, TopicSubject};
use wamn_http::native_routes::{error_response, request_headers};
use wamn_package::event_topic::EventTopic;
use wamn_package::{AttachmentAuthPolicy, sealed_operation_reference};
use wamn_registry::ProjectEnvKey;
use wasmtime_wasi_http::WasiBody;

type Response = hyper::Response<WasiBody>;
type Changes = BTreeSet<ReadModel>;

pub(super) struct Updates {
    native: Arc<NativeConnection>,
    drain: Arc<WorkloadDrain>,
    projects: Mutex<BTreeMap<(ProjectEnvKey, project::Source), project::Project>>,
    budget: Arc<Semaphore>,
}

struct Query<'a> {
    reference: &'a str,
    models: Option<&'a Changes>,
    next: Instant,
    dirty: bool,
}

type Topics = BTreeMap<String, Topic>;

struct Topic {
    patterns: Vec<EventTopic>,
    sources: Vec<TopicSource>,
}

impl Topic {
    fn matches(&self, subject: &TopicSubject) -> bool {
        (self.sources.is_empty() || self.sources.contains(&subject.source))
            && self
                .patterns
                .iter()
                .any(|pattern| pattern.overlaps(&subject.topic))
    }
}

struct Request<'a> {
    queries: Vec<Query<'a>>,
    topics: Topics,
}

fn parse<'a>(app: &'a AppConfig, input: &str) -> Option<Request<'a>> {
    if input.len() > 8192 {
        return None;
    }
    let mut queries = Vec::new();
    let mut topics = Topics::default();
    let mut fields = url::form_urlencoded::parse(input.as_bytes()).peekable();
    let mut count = 0;
    while let Some((field, value)) = fields.next() {
        count += 1;
        if count > 64 {
            return None;
        }
        match field.as_ref() {
            "topic" => {
                let (_, patterns) = app
                    .screen_topics
                    .iter()
                    .find(|(id, _)| sealed_operation_reference(id.as_str()) == value)?;
                let mut sources = Vec::new();
                while let Some((field, value)) =
                    fields.next_if(|(field, _)| matches!(field.as_ref(), "app" | "device"))
                {
                    sources.push(if field == "app" {
                        TopicSource::App(value.parse().ok()?)
                    } else {
                        TopicSource::Device(value.parse().ok()?)
                    });
                }
                topics
                    .entry(value.into_owned())
                    .and_modify(|topic| {
                        if sources.is_empty() {
                            topic.sources.clear();
                        } else if !topic.sources.is_empty() {
                            topic.sources.append(&mut sources);
                        }
                    })
                    .or_insert_with(|| Topic {
                        patterns: patterns.clone(),
                        sources,
                    });
            }
            "query" => {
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

            _ => return None,
        }
    }
    (count > 0).then_some(Request { queries, topics })
}

async fn authorize(
    routing: &IngressRouting,
    key: &ProjectEnvKey,
    headers: &[Header],
    queries: &[Query<'_>],
    topics: &Topics,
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
    if queries.iter().all(|query| caller.permits(query.reference))
        && topics.keys().all(|reference| caller.permits(reference))
    {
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
            budget: Arc::new(Semaphore::new(32 << 20)),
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
            let Some(Request {
                mut queries,
                topics,
            }) = parse(&app, uri.query().unwrap_or_default())
            else {
                let _ = reply.send(error_response(400, "invalid_input"));
                return;
            };
            let topics = Arc::new(topics);
            let open = async {
                authorize(&routing, &key, &headers, &queries, &topics)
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
                let messages = if topics.is_empty() {
                    None
                } else {
                    Some(
                        self.messages(&key, Arc::clone(&topics))
                            .await
                            .ok_or_else(unavailable)?,
                    )
                };
                Ok((changes, messages, event("ready", &followed)))
            };
            let (mut changes, messages, ready) = tokio::select! {
                biased;
                () = reply.closed() => return,
                () = self.drain.draining() => return,
                _ = unbound.changed() => return,
                result = open => match result {
                    Ok(pair) => pair,
                    Err(error) => { let _ = reply.send(error); return; }
                }
            };
            let (delivery, incoming) = messages
                .map(|messages| {
                    let (outgoing, incoming) = mpsc::channel(1);
                    ((messages, outgoing), incoming)
                })
                .unzip();
            let (frames, body) = response_channel(incoming);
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
                            if authorize(&routing, &key, &headers, &queries, &topics).await.is_err() {
                                return;
                            }
                            continue;
                        }
                        () = async { tokio::time::sleep_until(next.expect("pending change")).await }, if next.is_some() => {}
                        result = async { changes.as_mut().expect("active subscription").receiver.recv().await }, if changes.is_some() => {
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
                () = async {
                    let (mut messages, outgoing) = delivery.expect("topic subscription");
                    tokio::select! {
                        biased;
                        _ = messages.ended => (),
                        _ = messages.ready.changed() => (),
                        () = forward(messages.receiver, outgoing) => (),
                    }
                }, if delivery.is_some() => (),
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

async fn forward(
    mut queue: mpsc::Receiver<project::Queued>,
    outgoing: mpsc::Sender<project::Queued>,
) {
    while let Ok(space) = outgoing.reserve().await {
        let Some(message) = queue.recv().await else {
            return;
        };
        space.send(message);
    }
}

fn response_channel(
    messages: Option<mpsc::Receiver<project::Queued>>,
) -> (mpsc::Sender<Bytes>, Response) {
    let (sender, body) = mpsc::channel(4);
    let frames = futures_util::stream::unfold(
        (body, messages),
        |(mut body, mut messages)| async move {
            let bytes = tokio::select! {
                biased;
                control = body.recv() => control?,
                message = async { messages.as_mut().expect("topic subscription").recv().await }, if messages.is_some() => message?.bytes,
            };
            if body.is_closed() || messages.as_ref().is_some_and(mpsc::Receiver::is_closed) {
                return None;
            }
            Some((Ok(Frame::data(bytes)), (body, messages)))
        },
    );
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
