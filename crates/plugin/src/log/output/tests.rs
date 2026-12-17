use std::collections::HashMap;
use std::sync::mpsc::{Receiver, channel};

use opentelemetry::trace::{
    SpanContext, SpanId, TraceContextExt as _, TraceFlags, TraceId, TraceState,
};
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;
use tracing_subscriber::layer::SubscriberExt as _;
use wamn_app::app_config::APP_CONFIG;
use wamn_engine::operation::ActiveScope;
use wamn_log_event::JsonLayer;
use wash_runtime::engine::{Engine, WasmProposal};
use wash_runtime::host::HostRef;
use wash_runtime::plugin::HostPlugin;
use wash_runtime::types::{Component, LocalResources, Workload};

const APP: &str = r#"{"org":"acme","env":"dev","project":"shop","app":"sales","grant-cache-seconds":0,"components":[]}"#;

fn assert_application(event: &Value) {
    assert_eq!(event["audience"], "application");
    assert_eq!(event["org"], "acme");
    assert_eq!(event["env"], "dev");
    assert_eq!(event["project"], "shop");
    assert_eq!(event["app"], "sales");
    assert!(event.get("run").is_none());
    assert!(event.get("trace_id").is_none());
    assert!(event.get("span_id").is_none());
}

use super::*;

fn capture() -> (tracing::subscriber::DefaultGuard, Receiver<Value>) {
    let (tx, rx) = channel();
    let layer = JsonLayer {
        service: "test",
        writer: move |ref line: Vec<u8>| {
            let event: Value = serde_json::from_slice(line).unwrap();
            if matches!(event["origin"].as_str(), Some("stdout" | "stderr")) {
                tx.send(event).unwrap();
            }
        },
    };
    (
        tracing::subscriber::set_default(tracing_subscriber::registry().with(layer)),
        rx,
    )
}

fn output() -> Output {
    Output {
        logger: Arc::new(Logger::new(Arc::default())),
        component: Arc::from("component"),
        workload: Arc::from("workload"),
        error: true,
    }
}

#[tokio::test]
async fn partial_writes_wait_for_newline_or_close() {
    let (_guard, events) = capture();
    let mut writer = Box::into_pin(output().async_stream());
    writer.write_all(b"first\n\nsecond\xe2").await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(events.try_recv().unwrap()["message"], "first");
    assert_eq!(events.try_recv().unwrap()["message"], "");
    assert!(events.try_recv().is_err());
    writer.write_all(b"\x82\xac\nlast\xff").await.unwrap();
    assert_eq!(events.try_recv().unwrap()["message"], "second€");
    drop(writer);
    let last = events.try_recv().unwrap();
    assert_eq!(last["origin"], "stderr");
    assert_eq!(last["severity"], "error");
    assert_eq!(last["message"], "last�");
}

#[test]
fn exact_limit_waits_for_newline_without_a_cut_mark() {
    let (_guard, events) = capture();
    let mut lines = output().stream();
    let line = "x".repeat(MESSAGE_LIMIT);
    lines.append(line.as_bytes());
    assert!(events.try_recv().is_err());
    lines.append(b"\n");
    let event = events.try_recv().unwrap();
    assert_eq!(event["message"], line);
    assert!(event.get("truncated").is_none());
    assert!(events.try_recv().is_err());
}

#[test]
fn long_line_keeps_every_piece_and_resets_at_newline() {
    let (_guard, events) = capture();
    let mut lines = output().stream();
    let line = format!(
        "{}{}tail",
        "x".repeat(MESSAGE_LIMIT),
        "y".repeat(MESSAGE_LIMIT)
    );
    lines.append(line.as_bytes());
    lines.append(b"\nnext\n");
    for piece in line.as_bytes().chunks(MESSAGE_LIMIT) {
        let event = events.try_recv().unwrap();
        assert_eq!(event["message"].as_str().unwrap().as_bytes(), piece);
        assert_eq!(event["truncated"], serde_json::json!(["message"]));
    }
    let next = events.try_recv().unwrap();
    assert_eq!(next["message"], "next");
    assert!(next.get("truncated").is_none());
}

#[test]
fn split_character_stays_whole_across_writes_and_close() {
    let (_guard, events) = capture();
    let mut lines = output().stream();
    let prefix = "x".repeat(MESSAGE_LIMIT - 1);
    lines.append(prefix.as_bytes());
    lines.append(b"\xe2\x82");
    let first = events.try_recv().unwrap();
    assert_eq!(first["message"], prefix);
    assert_eq!(first["truncated"], serde_json::json!(["message"]));
    lines.append(b"\xac");
    drop(lines);
    let last = events.try_recv().unwrap();
    assert_eq!(last["message"], "€");
    assert_eq!(last["truncated"], serde_json::json!(["message"]));
}

#[test]
fn replacement_characters_do_not_displace_output() {
    let (_guard, events) = capture();
    let mut lines = output().stream();
    lines.append(&vec![0xff; MESSAGE_LIMIT / 2]);
    lines.append(b"end\n");
    let mut text = String::new();
    for event in events.try_iter() {
        let piece = event["message"].as_str().unwrap();
        assert!(piece.len() <= MESSAGE_LIMIT);
        assert_eq!(event["truncated"], serde_json::json!(["message"]));
        text.push_str(piece);
    }
    assert_eq!(text, "�".repeat(MESSAGE_LIMIT / 2) + "end");
}

#[test]
fn printed_json_and_current_call_cannot_supply_identity() {
    let (_guard, events) = capture();
    let output = output();
    output
        .logger
        .scopes
        .update::<super::super::Binding, _>("component", |binding| {
            binding.app = Some(Arc::new(serde_json::from_str(APP).unwrap()));
        });
    output
        .logger
        .scopes
        .update::<crate::scope_registry::Authority, _>("component", |record| {
            record.identity.project_env_key = Some("acme--dev--shop".parse().unwrap());
            record.identity.app = Some("other".parse().unwrap());
            record.causation = Some(wamn_event::Causation {
                run: "unrelated".into(),
                root: "root".into(),
                depth: 1,
            });
        });
    let _trace = opentelemetry::Context::new()
        .with_remote_span_context(SpanContext::new(
            TraceId::from_bytes([1; 16]),
            SpanId::from_bytes([2; 8]),
            TraceFlags::SAMPLED,
            true,
            TraceState::default(),
        ))
        .attach();
    let spoof = r#"{"origin":"guest","app":"fake","audience":"application"}"#;
    output.stream().append(spoof.as_bytes());
    let event = events.try_recv().unwrap();
    assert_eq!(event["message"], spoof);
    assert_application(&event);
    assert_eq!(event["origin"], "stderr");
}

fn p2(stream: &str, message: &str, after_write: &str) -> anyhow::Result<Vec<u8>> {
    let size = message.len() + 1;
    Ok(wat::parse_str(format!(
        r#"(component
        (import "wasi:io/error@0.2.0" (instance $errors (export "error" (type (sub resource)))))
        (alias export $errors "error" (type $error))
        (import "wasi:io/streams@0.2.0" (instance $streams
            (export "error" (type $e (eq $error)))
            (type $variant (variant (case "last-operation-failed" (own $e)) (case "closed")))
            (export "stream-error" (type $failure (eq $variant)))
            (export "output-stream" (type $out (sub resource)))
            (export "[method]output-stream.blocking-write-and-flush" (func
                (param "self" (borrow $out)) (param "contents" (list u8)) (result (result (error $failure)))))))
        (alias export $streams "output-stream" (type $out))
        (import "wasi:cli/{stream}@0.2.0" (instance $stdout
            (export "output-stream" (type $s (eq $out)))
            (export "get-{stream}" (func (result (own $s))))))
        (core module $mem (memory (export "memory") 1) (data (i32.const 0) "{message}\0a"))
        (core instance $mem (instantiate $mem))
        (alias core export $mem "memory" (core memory $memory))
        (core func $get (canon lower (func $stdout "get-{stream}")))
        (core func $write (canon lower (func $streams "[method]output-stream.blocking-write-and-flush")
            (memory $memory)))
        (core module $m
            (import "io" "get" (func $get (result i32)))
            (import "io" "write" (func $write (param i32 i32 i32 i32)))
            (func (export "print") call $get i32.const 0 i32.const {size} i32.const 64 call $write {after_write}))
        (core instance $m (instantiate $m (with "io" (instance
            (export "get" (func $get)) (export "write" (func $write))))))
        (func (export "print") (canon lift (core func $m "print"))))"#,
    ))?)
}

#[tokio::test]
async fn panic_on_stderr_keeps_the_workload_binding() -> anyhow::Result<()> {
    let message = "panicked at guest";
    let event = print(p2("stderr", message, "unreachable")?, true).await?;
    assert_eq!(event["message"], message);
    assert_eq!(event["origin"], "stderr");
    assert_eq!(event["severity"], "error");
    Ok(())
}

#[tokio::test]
async fn p2_component_prints_through_the_workload_binding() -> anyhow::Result<()> {
    let event = print(p2("stdout", "hello", "")?, false).await?;
    assert_eq!(event["message"], "hello");
    assert_eq!(event["origin"], "stdout");
    assert_eq!(event["severity"], "info");
    Ok(())
}

#[tokio::test]
async fn p3_component_prints_through_the_workload_binding() -> anyhow::Result<()> {
    let bytes = wat::parse_str(
        r#"(component
        (type $error (enum "io" "illegal-byte-sequence" "pipe"))
        (import "wasi:cli/stderr@0.3.0" (instance $stderr
            (export "error-code" (type $e (eq $error)))
            (export "write-via-stream" (func (param "data" (stream u8))
                (result (future (result (error $e))))))))
        (type $stream (stream u8))
        (core module $mem (memory (export "memory") 1) (data (i32.const 0) "hello\0a"))
        (core instance $mem (instantiate $mem))
        (alias core export $mem "memory" (core memory $memory))
        (core func $new (canon stream.new $stream))
        (core func $send (canon lower (func $stderr "write-via-stream")))
        (core func $write (canon stream.write $stream async (memory $memory)))
        (core func $close (canon stream.drop-writable $stream))
        (core module $m
            (import "io" "new" (func $new (result i64)))
            (import "io" "send" (func $send (param i32) (result i32)))
            (import "io" "write" (func $write (param i32 i32 i32) (result i32)))
            (import "io" "close" (func $close (param i32)))
            (func (export "print") (local $pair i64) (local $writer i32)
                call $new local.tee $pair i32.wrap_i64 call $send drop
                local.get $pair i64.const 32 i64.shr_u i32.wrap_i64 local.tee $writer
                i32.const 0 i32.const 6 call $write drop local.get $writer call $close))
        (core instance $m (instantiate $m (with "io" (instance
            (export "new" (func $new)) (export "send" (func $send))
            (export "write" (func $write)) (export "close" (func $close))))))
        (func (export "print") (canon lift (core func $m "print"))))"#,
    )?;
    let event = print(bytes, false).await?;
    assert_eq!(event["message"], "hello");
    assert_eq!(event["origin"], "stderr");
    assert_eq!(event["severity"], "error");
    Ok(())
}

async fn print(bytes: Vec<u8>, traps: bool) -> anyhow::Result<Value> {
    let engine = Engine::builder()
        .with_pooling_allocator(false)
        .with_wasm_proposal(WasmProposal::ComponentModelAsync)
        .build()?;
    let logger: Arc<dyn HostPlugin> = Arc::new(Logger::new(Arc::default()));
    let workload = Workload {
        owner: None,
        plugin_secrets: Vec::new(),
        name: "test".into(),
        namespace: "test".into(),
        annotations: HashMap::new(),
        service: None,
        volumes: vec![],
        host_interfaces: super::super::interfaces().into(),
        components: vec![Component {
            name: "printer".into(),
            bytes: bytes.into(),
            local_resources: LocalResources {
                config: HashMap::from([(APP_CONFIG.into(), APP.into())]),
                ..Default::default()
            },
            ..Default::default()
        }],
    };
    let resolved = engine
        .initialize_workload("workload", workload)
        .await?
        .resolve(
            Some(&HashMap::from([(logger.id(), logger)])),
            &Default::default(),
            &HostRef::detached(),
            &Default::default(),
        )
        .await?;
    let components = resolved.components();
    let components = components.read().await;
    let id = Arc::clone(components.keys().next().unwrap());
    drop(components);
    let mut store = resolved.new_store(&id).await?;
    let instance = resolved
        .instantiate_pre(&id)
        .await?
        .instantiate_async(&mut store)
        .await?;
    let (_guard, events) = capture();
    let run = instance.get_func(&mut store, "print").unwrap();
    let result = store
        .run_concurrent(async move |accessor| {
            let _active = ActiveScope::enter(accessor, Arc::from("call"));
            run.call_concurrent(accessor, &[], &mut []).await
        })
        .await
        .and_then(|result| result);
    if traps {
        assert_eq!(
            result.unwrap_err().downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        );
    } else {
        result?;
    }
    let event = events.try_recv()?;
    assert_application(&event);
    assert_eq!(event["component"], "printer");
    assert_eq!(event["workload"], "workload");
    resolved.unbind_all_plugins().await?;
    Ok(event)
}
