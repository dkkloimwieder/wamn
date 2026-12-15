//! Shared JSON diagnostics for native services and guest log adapters.

use std::fmt::{self, Debug, Write as _};

use chrono::{SecondsFormat, Utc};
use opentelemetry::trace::TraceContextExt as _;
use serde_json::{Map, Value, json};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::{Layer, layer::Context};
use uuid::Uuid;

const TARGET: &str = "wamn::log_event";
pub const MESSAGE_LIMIT: usize = 16 * 1024;
pub const FIELDS_LIMIT: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub enum Severity {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Critical,
}

#[derive(Debug, Default)]
pub enum Audience {
    Application,
    #[default]
    Platform,
}

/// Source of a diagnostic event.
#[derive(Debug, Default)]
pub enum Origin {
    #[default]
    Native,
    Guest,
    WasiLogging,
    Stdout,
    Stderr,
}

impl Origin {
    pub fn is_printed(&self) -> bool {
        matches!(self, Self::Stdout | Self::Stderr)
    }
}

/// Supplied by the host from invocation authority or a workload binding.
#[derive(Debug, Default)]
pub struct LogContext<'a> {
    pub audience: Audience,
    pub origin: Origin,
    pub message_cut: bool,
    pub fields_cut: bool,
    pub org: Option<&'a str>,
    pub env: Option<&'a str>,
    pub project: Option<&'a str>,
    pub app: Option<&'a str>,
    pub component: Option<&'a str>,
    pub workload: Option<&'a str>,
    pub package: Option<&'a str>,
    pub digest: Option<&'a str>,
    pub operation: Option<&'a str>,
    pub run: Option<&'a str>,
}

/// Emit through the process subscriber. Only the host supplies context.
/// Message text and field names never supply envelope values.
pub fn emit(
    severity: Severity,
    context: &LogContext<'_>,
    message: &str,
    fields: &Map<String, Value>,
) {
    let mut data = Fields::default();
    for (key, value) in fields {
        data.add(key, value);
    }
    let audience = match context.audience {
        Audience::Application
            if [context.org, context.env, context.project, context.app]
                .iter()
                .all(|v| v.is_some_and(|s| !s.is_empty())) =>
        {
            "application"
        }
        _ => "platform",
    };
    let origin = match context.origin {
        Origin::Native => "native",
        Origin::Guest => "guest",
        Origin::WasiLogging => "wasi-logging",
        Origin::Stdout => "stdout",
        Origin::Stderr => "stderr",
    };
    let printed = context.origin.is_printed();
    // A buffered stream can finish under an unrelated invocation.
    let _detached = printed.then(|| opentelemetry::Context::new().attach());
    let cut = context.fields_cut || data.cut;
    let fields_json = data.finish();
    // tracing requires a static level at each call site.
    macro_rules! send {
        ($level:expr) => {
            tracing::event!(target: TARGET, $level, message, audience, origin,
                org = context.org, env = context.env, project = context.project,
                app = context.app, component = context.component, workload = context.workload,
                package = context.package, digest = context.digest, operation = context.operation,
                run = context.run, fields_json = fields_json.as_deref(), fields_cut = cut,
                message_cut = context.message_cut,
                critical = matches!(severity, Severity::Critical))
        };
    }
    match severity {
        Severity::Trace => send!(Level::TRACE),
        Severity::Debug => send!(Level::DEBUG),
        Severity::Info => send!(Level::INFO),
        Severity::Warn => send!(Level::WARN),
        Severity::Error | Severity::Critical => send!(Level::ERROR),
    }
}

fn escaped_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
        '\0'..='\x1f' => 6,
        _ => ch.len_utf8(),
    }
}

/// Space left for a JSON value after its separator, quoted key and colon.
pub fn value_budget(remaining: usize, key: &str) -> Option<usize> {
    key.chars().try_fold(remaining.checked_sub(4)?, |room, ch| {
        room.checked_sub(escaped_len(ch))
    })
}

// Count JSON escapes before encoding so the cut is always in the source text.
fn prefix(text: &str, mut budget: usize) -> &str {
    for (index, ch) in text.char_indices() {
        let bytes = escaped_len(ch);
        if bytes > budget {
            return &text[..index];
        }
        budget -= bytes;
    }
    text
}

#[derive(Default)]
struct Fields {
    json: String,
    cut: bool,
}

struct LimitedText<'a> {
    output: &'a mut String,
    limit: usize,
}

impl fmt::Write for LimitedText<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = text.floor_char_boundary(self.limit - self.output.len());
        self.output.push_str(&text[..end]);
        if end < text.len() {
            return Err(fmt::Error);
        }
        Ok(())
    }
}

impl Fields {
    fn add(&mut self, key: &str, value: &Value) {
        if let Value::String(text) = value {
            self.add_text(key, text);
        } else if let Some(room) = self.start(key) {
            let start = self.json.len();
            let mut writer = LimitedText {
                output: &mut self.json,
                limit: FIELDS_LIMIT - 1, // Reserve the closing brace.
            };
            if write!(writer, "{value}").is_err() {
                self.cut = true;
                let part = self.json.split_off(start);
                self.write_text(&part, room);
            }
        }
    }

    fn add_text(&mut self, key: &str, text: &str) {
        if let Some(room) = self.start(key) {
            self.write_text(text, room);
        }
    }

    fn start(&mut self, key: &str) -> Option<usize> {
        // Reserve the closing brace and two quotes for a possible string value.
        let remaining = FIELDS_LIMIT.saturating_sub(self.json.len() + 3);
        let Some(room) = value_budget(remaining, key) else {
            self.cut = true;
            return None;
        };
        let key = serde_json::to_string(key).expect("a string is valid JSON");
        self.json.push(if self.json.is_empty() { '{' } else { ',' });
        self.json.push_str(&key);
        self.json.push(':');
        Some(room)
    }

    fn write_text(&mut self, text: &str, room: usize) {
        let part = prefix(text, room);
        self.cut |= part.len() != text.len();
        self.json
            .push_str(&serde_json::to_string(part).expect("a string is valid JSON"));
    }

    fn finish(mut self) -> Option<String> {
        if self.json.is_empty() {
            return None;
        }
        self.json.push('}');
        Some(self.json)
    }
}

struct Record {
    trusted: bool,
    envelope: Value,
    fields: Fields,
    truncated: Vec<&'static str>,
}

impl Visit for Record {
    fn record_str(&mut self, field: &Field, value: &str) {
        let name = field.name();
        if name == "message" {
            let end = value.floor_char_boundary(MESSAGE_LIMIT);
            if end < value.len() {
                self.truncated.push("message");
            }
            self.envelope[name] = json!(&value[..end]);
        } else if self.trusted {
            self.envelope[name] = json!(value);
        } else {
            self.fields.add_text(name, value);
        }
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        match field.name() {
            "critical" if self.trusted && value => self.envelope["severity"] = json!("critical"),
            "message_cut" if self.trusted && value => self.truncated.push("message"),
            "fields_cut" if self.trusted => self.fields.cut = value,
            name if !self.trusted => self.fields.add(name, &json!(value)),
            _ => {}
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.fields.add(field.name(), &json!(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields.add(field.name(), &json!(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.fields.add(field.name(), &json!(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let message = field.name() == "message";
        let mut text = String::new();
        let mut writer = LimitedText {
            output: &mut text,
            limit: if message {
                MESSAGE_LIMIT
            } else {
                FIELDS_LIMIT - self.fields.json.len()
            },
        };
        if write!(writer, "{value:?}").is_err() {
            if message {
                self.truncated.push("message");
            } else {
                self.fields.cut = true;
            }
        }
        self.record_str(field, &text);
    }
}

#[derive(Debug)]
pub struct JsonLayer<W> {
    pub service: &'static str,
    pub writer: W,
}

/// Write one JSON line per event. A failed diagnostic must not stop the service.
pub fn stderr(service: &'static str) -> JsonLayer<impl Fn(&[u8])> {
    use std::io::Write as _;
    JsonLayer {
        service,
        writer: |line: &[u8]| {
            let _ = std::io::stderr().write_all(line);
        },
    }
}

impl<S: Subscriber, W: Fn(&[u8]) + Send + Sync + 'static> Layer<S> for JsonLayer<W> {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let mut record = Record {
            trusted: event.metadata().target() == TARGET,
            envelope: json!({
                "schema_version": 1,
                "event_id": Uuid::now_v7().to_string(),
                "time": Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true),
                "severity": event.metadata().level().as_str().to_ascii_lowercase(),
                "audience": "platform", "origin": "native", "message": "",
                "service": self.service,
            }),
            fields: Fields::default(),
            truncated: Vec::new(),
        };
        event.record(&mut record);
        let mut line = record.envelope;
        if record.fields.cut {
            record.truncated.push("fields_json");
        }
        if let Some(fields) = record.fields.finish() {
            line["fields_json"] = Value::String(fields);
        }
        if !record.truncated.is_empty() {
            line["truncated"] = json!(record.truncated);
        }
        opentelemetry::Context::map_current(|context| {
            let span = context.span();
            let ids = span.span_context();
            if ids.is_valid() {
                line["trace_id"] = json!(ids.trace_id().to_string());
                line["span_id"] = json!(ids.span_id().to_string());
            }
        });
        let mut line = line.to_string();
        line.push('\n');
        if line.len() < 16 * 1024 * 1024 {
            (self.writer)(line.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use opentelemetry::trace::{SpanContext, SpanId, TraceFlags, TraceId, TraceState};
    use tracing_subscriber::{Registry, layer::SubscriberExt as _};

    use super::*;

    fn capture(send: impl FnOnce()) -> Value {
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&output);
        let layer = JsonLayer {
            service: "test",
            writer: move |line: &[u8]| {
                let mut bytes = sink.lock().unwrap();
                assert!(bytes.is_empty());
                bytes.extend_from_slice(line);
            },
        };
        tracing::subscriber::with_default(Registry::default().with(layer), send);
        let bytes = output.lock().unwrap();
        let line = bytes.strip_suffix(b"\n").unwrap();
        assert!(!line.contains(&b'\n'));
        serde_json::from_slice(line).unwrap()
    }

    #[test]
    fn native_fields_cannot_supply_context() {
        let line = capture(|| {
            tracing::warn!(
                audience = "application",
                org = "other",
                retry = 3,
                "retrying"
            );
        });
        assert_eq!(line["schema_version"], 1);
        assert_eq!(line["service"], "test");
        assert_eq!(line["severity"], "warn");
        assert_eq!(line["message"], "retrying");
        assert_eq!(line["origin"], "native");
        assert_eq!(line["audience"], "platform");
        assert!(line.get("org").is_none());
        assert!(line.get("truncated").is_none());
        Uuid::parse_str(line["event_id"].as_str().unwrap()).unwrap();
        chrono::DateTime::parse_from_rfc3339(line["time"].as_str().unwrap()).unwrap();
        let fields: Value = serde_json::from_str(line["fields_json"].as_str().unwrap()).unwrap();
        assert_eq!(
            fields,
            json!({"audience":"application","org":"other","retry":3})
        );
    }

    #[test]
    fn guest_text_cannot_replace_unsampled_context() {
        let trace = TraceId::from_bytes([1; 16]);
        let span = SpanId::from_bytes([2; 8]);
        let _guard = opentelemetry::Context::new()
            .with_remote_span_context(SpanContext::new(
                trace,
                span,
                TraceFlags::NOT_SAMPLED,
                false,
                TraceState::default(),
            ))
            .attach();
        let context = LogContext {
            audience: Audience::Application,
            origin: Origin::Guest,
            org: Some("ours"),
            env: Some("dev"),
            project: Some("example"),
            app: Some("demo"),
            ..LogContext::default()
        };
        let spoof = json!({"audience":"platform","org":"other"});
        let message = spoof.to_string();
        let line = capture(|| {
            emit(
                Severity::Critical,
                &context,
                &message,
                spoof.as_object().unwrap(),
            );
        });
        assert_eq!(line["message"], message);
        assert_eq!(line["audience"], "application");
        assert_eq!(line["origin"], "guest");
        assert_eq!(line["org"], "ours");
        assert_eq!(line["env"], "dev");
        assert_eq!(line["project"], "example");
        assert_eq!(line["app"], "demo");
        assert!(line.get("run").is_none());
        assert_eq!(line["severity"], "critical");
        assert_eq!(line["trace_id"], trace.to_string());
        assert_eq!(line["span_id"], span.to_string());
        assert_eq!(
            serde_json::from_str::<Value>(line["fields_json"].as_str().unwrap()).unwrap(),
            spoof
        );
    }

    #[test]
    fn incomplete_scope_and_oversized_structured_value() {
        let context = LogContext {
            audience: Audience::Application,
            org: Some("ours"),
            ..LogContext::default()
        };
        let fields = json!({"detail": ["x".repeat(FIELDS_LIMIT)]});
        let line = capture(|| {
            emit(
                Severity::Info,
                &context,
                "result",
                fields.as_object().unwrap(),
            );
        });
        assert_eq!(line["audience"], "platform");
        assert_eq!(line["org"], "ours");
        assert_eq!(line["truncated"], json!(["fields_json"]));
        let text = line["fields_json"].as_str().unwrap();
        assert!(text.len() <= FIELDS_LIMIT);
        let kept: Value = serde_json::from_str(text).unwrap();
        assert!(
            fields["detail"]
                .to_string()
                .starts_with(kept["detail"].as_str().unwrap())
        );
    }

    #[test]
    fn message_and_fields_cut_at_character_boundaries() {
        let prefix = "a".repeat(MESSAGE_LIMIT - 1);
        let message = format!("{prefix}é");
        let large = "\n€".repeat(FIELDS_LIMIT / 4);
        let line = capture(|| tracing::info!(message, first = true, large = large.as_str()));
        assert_eq!(line["message"], prefix);
        assert_eq!(line["truncated"], json!(["message", "fields_json"]));
        let text = line["fields_json"].as_str().unwrap();
        assert!(text.len() <= FIELDS_LIMIT);
        let fields: Value = serde_json::from_str(text).unwrap();
        assert_eq!(fields["first"], true);
        let kept = fields["large"].as_str().unwrap();
        assert!(large.starts_with(kept) && kept.len() < large.len());
        assert!(FIELDS_LIMIT - text.len() < '€'.len_utf8());
    }
}
