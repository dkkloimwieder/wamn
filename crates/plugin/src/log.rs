//! Guest diagnostics use host authority independently of trace sampling.
use std::sync::Arc;

use serde_json::{Map, Value};
use wamn_engine::invocation_scope::InvocationScopes;
use wamn_log_event::{Audience, FIELDS_LIMIT, LogContext, Origin, Severity, emit, value_budget};
use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx, extract_active_ctx};
use wash_runtime::engine::workload::{ResolvedWorkload, WorkloadItem};
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::wit::{WitInterface, WitWorld};

mod output;

mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        inline: "package wamn:diagnostics; world logger {
            import wamn:log/logging@0.1.0;
            import wasi:logging/logging@0.1.0-draft;
        }",
        path: ["../../wit/wamn-log", "../../wit/wasi-logging"],
        imports: { default: trappable },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

use bindings::{wamn::log::logging as guest, wasi::logging::logging as wasi};

const ID: &str = "wamn-log";

pub fn interfaces() -> [WitInterface; 2] {
    [
        WitInterface::from("wamn:log/logging@0.1.0"),
        WitInterface::from("wasi:logging/logging@0.1.0-draft"),
    ]
}

#[derive(Debug)]
pub struct Logger {
    scopes: Arc<InvocationScopes>,
    target: Option<wamn_registry::Triple>,
}

#[derive(Default)]
pub(crate) struct Binding {
    pub name: Arc<str>,
    pub app: Option<Arc<wamn_app::app_config::AppConfig>>,
}

pub(crate) fn binding(scopes: &InvocationScopes, scope: &str) -> Option<Binding> {
    scopes.read::<Binding, _>(scope, |binding| Binding {
        name: Arc::clone(&binding.name),
        app: binding.app.as_ref().map(Arc::clone),
    })
}

/// The edge has no application name or SQL invocation.
#[derive(Debug)]
pub struct EdgeInvocation {
    pub component: String,
    pub package: String,
    pub digest: wamn_digest::Digest,
    pub operation: String,
}

impl Logger {
    pub fn new(scopes: Arc<InvocationScopes>) -> Self {
        Self {
            scopes,
            target: None,
        }
    }

    pub fn edge(scopes: Arc<InvocationScopes>, target: wamn_registry::Triple) -> Self {
        Self {
            scopes,
            target: Some(target),
        }
    }

    fn write(
        &self,
        scope: &str,
        context: LogContext<'_>,
        severity: Severity,
        message: &str,
        fields: &Map<String, Value>,
    ) {
        let bound = binding(&self.scopes, scope);
        let app = bound.as_ref().and_then(|b| b.app.as_deref());
        let mut context = LogContext {
            component: bound.as_ref().map(|b| b.name.as_ref()),
            ..context
        };
        if let Some(app) = app {
            context.org = Some(app.org.as_str());
            context.env = Some(app.env.as_str());
            context.project = Some(app.project.as_str());
            context.app = Some(app.app.as_str());
            context.audience = Audience::Application;
        }
        if context.origin.is_printed() {
            return emit(severity, &context, message, fields);
        }
        // Releases without connections have no ReleaseContext. Every admitted
        // application call still carries the host's session identity.
        let (target, name, run) = self
            .scopes
            .read::<crate::scope_registry::Authority, _>(scope, |authority| {
                let id = &authority.identity;
                (
                    id.project_env_key
                        .as_ref()
                        .map(wamn_registry::ProjectEnvKey::triple),
                    id.app.clone(),
                    authority.causation.as_ref().map(|cause| cause.run.clone()),
                )
            })
            .unwrap_or_default();
        context.run = run.as_deref();
        let call = crate::invocation::invocation(&self.scopes, scope);
        let edge = self
            .scopes
            .read::<Arc<EdgeInvocation>, _>(scope, Arc::clone);
        if app.is_none()
            && let Some(target) = target.as_ref().or(self.target.as_ref())
        {
            context.org = Some(target.org.as_str());
            context.env = Some(target.env.as_str());
            context.project = Some(target.project.as_str());
            context.app = name.as_ref().map(wamn_registry::AppName::as_str);
            if context.app.is_some() {
                context.audience = Audience::Application;
            }
        }
        let digest;
        if let Some(call) = &call {
            context.component = Some(call.component.as_str());
            context.package = Some(call.package_id.as_str());
            context.operation = Some(call.operation.as_str());
            digest = call.component_digest.to_string();
            context.digest = Some(&digest);
        } else if let Some(call) = &edge {
            context.component = Some(&call.component);
            context.package = Some(&call.package);
            context.operation = Some(&call.operation);
            digest = call.digest.to_string();
            context.digest = Some(&digest);
        } else if let Some(component) = app.and_then(|app| {
            app.components
                .iter()
                .find(|c| Some(c.name.as_str()) == context.component)
        }) {
            context.package = Some(component.package.as_str());
            digest = component.digest.to_string();
            context.digest = Some(&digest);
        }
        emit(severity, &context, message, fields);
    }
}

fn decode(fields: Vec<guest::Field>) -> (Map<String, Value>, bool) {
    let mut data = Map::new();
    let mut remaining = FIELDS_LIMIT - 1;
    for field in fields {
        let raw = field.value.encoded_json;
        // Drop and mark the remaining fields before parsing any that exceed the budget.
        let Some(room) =
            value_budget(remaining, &field.name).and_then(|room| room.checked_sub(raw.len()))
        else {
            return (data, true);
        };
        remaining = room;
        data.entry(field.name)
            .or_insert_with(|| serde_json::from_str(&raw).unwrap_or(Value::String(raw)));
    }
    (data, false)
}

macro_rules! severity {
    ($module:ident, $level:expr) => {{
        use $module::Level;
        match $level {
            Level::Trace => Severity::Trace,
            Level::Debug => Severity::Debug,
            Level::Info => Severity::Info,
            Level::Warn => Severity::Warn,
            Level::Error => Severity::Error,
            Level::Critical => Severity::Critical,
        }
    }};
}

impl guest::Host for ActiveCtx<'_> {
    fn log(
        &mut self,
        level: guest::Level,
        message: String,
        fields: Vec<guest::Field>,
    ) -> wash_runtime::wasmtime::Result<()> {
        let logger = self.try_get_plugin::<Logger>(ID)?;
        let (fields, fields_cut) = decode(fields);
        logger.write(
            &self.component_id,
            LogContext {
                workload: Some(&self.workload_id),
                origin: Origin::Guest,
                fields_cut,
                ..Default::default()
            },
            severity!(guest, level),
            &message,
            &fields,
        );
        Ok(())
    }
}

impl wasi::Host for ActiveCtx<'_> {
    fn log(
        &mut self,
        level: wasi::Level,
        context: String,
        message: String,
    ) -> wash_runtime::wasmtime::Result<()> {
        let logger = self.try_get_plugin::<Logger>(ID)?;
        let fields = Map::from_iter([("context".to_owned(), Value::String(context))]);
        logger.write(
            &self.component_id,
            LogContext {
                workload: Some(&self.workload_id),
                origin: Origin::WasiLogging,
                ..Default::default()
            },
            severity!(wasi, level),
            &message,
            &fields,
        );
        Ok(())
    }
}

#[async_trait::async_trait]
impl HostPlugin for Logger {
    fn id(&self) -> &'static str {
        ID
    }

    fn world(&self) -> WitWorld {
        WitWorld {
            imports: interfaces().into(),
            ..Default::default()
        }
    }

    fn wasi_overrides(&self) -> WitWorld {
        output::interfaces()
    }

    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        interfaces: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        output::bind(item)?;
        if interfaces.contains("wamn", "log", &[]) {
            guest::add_to_linker::<_, SharedCtx>(item.linker()?, extract_active_ctx)?;
        }
        if interfaces.contains("wasi", "logging", &[]) {
            wasi::add_to_linker::<_, SharedCtx>(item.linker()?, extract_active_ctx)?;
        }
        let app = wamn_engine::app::bind_app_config(&self.scopes, item)?;
        if self.target.is_some() {
            item.add_plugin(
                wamn_engine::invocation_scope::INVOCATION_SCOPES_ID,
                Arc::clone(&self.scopes) as _,
            );
        }
        self.scopes.update::<Binding, _>(item.id(), |binding| {
            binding.name = Arc::from(match &*item {
                WorkloadItem::Component(component) => component.name(),
                WorkloadItem::Service(service) => service.id(),
            });
            binding.app = app;
        });
        self.scopes.bind_workload(item.id(), item.workload_id());
        Ok(())
    }

    async fn on_workload_resolved(
        &self,
        workload: &ResolvedWorkload,
        component_id: &str,
    ) -> anyhow::Result<()> {
        // Only ingress receives the application configuration in the chart.
        let components = workload.components();
        let components = components.read().await;
        if let Some(route) = components
            .values()
            .find(|c| c.name() == wamn_registry::resource_names::INGRESS_COMPONENT)
            && let Some(app) = wamn_engine::app::bound_app_config(&self.scopes, route.id())
        {
            self.scopes
                .update_existing::<Binding, _>(component_id, |binding| {
                    binding.app = Some(app);
                });
        }
        Ok(())
    }

    async fn on_workload_unbind(&self, workload: &str, _: WitInterfaces<'_>) -> anyhow::Result<()> {
        self.scopes.revoke_workload(workload);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt as _;
    use wamn_log_event::JsonLayer;

    #[test]
    fn oversized_guest_value_is_dropped_before_decoding() {
        let (fields, cut) = decode(vec![guest::Field {
            name: "large".into(),
            value: guest::JsonValue {
                encoded_json: format!(r#""{}""#, "x".repeat(FIELDS_LIMIT)),
            },
        }]);
        assert!(cut && fields.is_empty());
    }

    #[test]
    fn guest_fields_share_one_budget_including_escaped_names() {
        let key = |i: usize| format!("{i:04}{}", "\n".repeat(256));
        let fields = (0..2048)
            .map(|i| guest::Field {
                name: key(i),
                value: guest::JsonValue {
                    encoded_json: "true".into(),
                },
            })
            .collect();
        let (fields, cut) = decode(fields);
        assert!(cut);
        let size = serde_json::to_vec(&fields).unwrap().len();
        assert!(size <= FIELDS_LIMIT);
        let next = serde_json::json!({(key(fields.len())): true});
        assert!(size + next.to_string().len() - 1 > FIELDS_LIMIT);
    }

    #[test]
    fn invocation_without_connections_keeps_identity_and_first_field_values() {
        let logger = Logger::new(Arc::default());
        logger
            .scopes
            .update::<crate::scope_registry::Authority, _>("call", |record| {
                record.identity.project_env_key = Some("acme--dev--shop".parse().unwrap());
                record.identity.app = Some("sales".parse().unwrap());
                record.causation = Some(wamn_event::Causation {
                    run: "run-1".into(),
                    root: "root".into(),
                    depth: 1,
                });
            });
        let (fields, fields_cut) = decode(
            [("app", "fake"), ("data", "[1,true]"), ("data", "null")]
                .map(|(name, encoded_json)| guest::Field {
                    name: name.into(),
                    value: guest::JsonValue {
                        encoded_json: encoded_json.into(),
                    },
                })
                .into(),
        );
        assert!(!fields_cut);
        let (tx, rx) = std::sync::mpsc::channel();
        let layer = JsonLayer {
            service: "test",
            writer: move |ref line: Vec<u8>| {
                tx.send(serde_json::from_slice::<Value>(line).unwrap())
                    .unwrap()
            },
        };
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            for origin in [Origin::Guest, Origin::WasiLogging] {
                logger.write(
                    "call",
                    LogContext {
                        workload: Some("workload"),
                        origin,
                        ..Default::default()
                    },
                    Severity::Info,
                    "message",
                    &fields,
                );
            }
        });
        let event = rx.try_recv().unwrap();
        assert_eq!(event["run"], "run-1");
        assert_eq!(rx.try_recv().unwrap()["run"], "run-1");
        assert_eq!(event["audience"], "application");
        assert_eq!(event["app"], "sales");
        assert_eq!(event["org"], "acme");
        assert_eq!(event["env"], "dev");
        assert_eq!(event["project"], "shop");
        let fields: Value = serde_json::from_str(event["fields_json"].as_str().unwrap()).unwrap();
        assert_eq!(fields["app"], "fake");
        assert_eq!(fields["data"], serde_json::json!([1, true]));
    }
}
