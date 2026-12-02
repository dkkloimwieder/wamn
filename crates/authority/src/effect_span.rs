//! Shared fields and duration metrics for host effect spans.
//!
//! Each host interface chooses a span name. The `tracing::info_span!` macro
//! requires a constant name, so [`effect_span`] takes a string literal.
//!
//! The host supplies `wamn.project_env_key`, `wamn.project`, and `wamn.component`.
//! An empty string means that the host has no value. During a scoped call,
//! `wamn.component` records the invocation scope ID.
//!
//! The HTTP connection, blobstore, and PostgreSQL plugins use [`record_graph`]
//! to record the eight fields from a bound invocation. `wamn.component_name`
//! names the component in the catalog. `wamn.operation` names the node
//! operation. `effect.operation` names the host service method.
//!
//! The PostgreSQL plugin reads `wamn.run_id` from the bound invocation scope.
//! It records `wamn.requirement` as empty. [`record_run`] leaves both fields
//! unset without a run.
//!
//! [`EffectOutcomeGuard`] records `effect.outcome` as an [`EffectOutcome`] label.
//! PostgreSQL adds `db.system` and `db.operation`. Other host interfaces add
//! `effect.operation`.

use std::time::Duration;

use crate::EffectOutcome;

/// Host-resolved identity of the component performing one effect.
#[derive(Clone, Copy, Debug)]
pub struct EffectIdentity<'a> {
    pub project_env_key: Option<&'a wamn_registry::ProjectEnvKey>,
    pub project: &'a str,
    pub component: &'a str,
}

/// The graph position, package, component, and node operation for an effect.
///
/// The host reads these fields from the bound invocation. The package ID
/// distinguishes graphs with the same ID in different packages. The occurrence
/// distinguishes repeated visits to the same node.
#[derive(Clone, Copy, Debug)]
pub struct EffectGraph<'a> {
    pub package_id: &'a wamn_package::PackageName,
    pub graph_id: &'a str,
    pub graph_version: u32,
    pub node_id: &'a str,
    pub occurrence: u32,
    pub component_digest: Option<&'a wamn_digest::Digest>,
    pub component_name: &'a str,
    pub operation: &'a str,
}

/// Trace labels for the run and connection requirement of an effect.
///
/// [`EffectGraph`] holds the node ID and occurrence.
#[derive(Clone, Copy, Debug)]
pub struct EffectRun<'a> {
    pub run_id: &'a str,
    pub requirement: &'a str,
}

/// The span field one outcome is recorded under, beside [`EFFECT_OPERATION`].
pub const EFFECT_OUTCOME: &str = "effect.outcome";

/// Put one outcome on one effect span, whatever ends the effect.
///
/// A guard and not a plain call, because a dropped future records nothing. An
/// effect abandoned before it settles leaves through `Drop`, and `Drop` is the
/// only code that runs then. The guard therefore starts at
/// [`EffectOutcome::Cancelled`] and the call site settles it once the effect
/// returns. An effect span carries an outcome on every path out.
///
/// The guard holds its OWN clone of the span. `Instrument` drops the span it was
/// given as soon as the effect ends, and this clone keeps the span open until
/// the outcome is on it. So the guard has to outlive the instrumented future,
/// which the call sites arrange by declaring it first.
#[derive(Debug)]
pub struct EffectOutcomeGuard {
    span: tracing::Span,
    outcome: EffectOutcome,
}

impl EffectOutcomeGuard {
    pub fn new(span: &tracing::Span) -> Self {
        Self {
            span: span.clone(),
            outcome: EffectOutcome::Cancelled,
        }
    }

    /// Set the outcome to record when the guard drops.
    pub fn settle(&mut self, outcome: EffectOutcome) {
        self.outcome = outcome;
    }
}

impl Drop for EffectOutcomeGuard {
    fn drop(&mut self) {
        self.span.record(EFFECT_OUTCOME, self.outcome.label());
    }
}

/// Define a duration histogram with a metric name for one host interface.
macro_rules! effect_histogram {
    ($ident:ident, $meter:literal, $instrument:expr, $description:literal) => {
        pub static $ident: std::sync::LazyLock<opentelemetry::metrics::Histogram<f64>> =
            std::sync::LazyLock::new(|| {
                opentelemetry::global::meter($meter)
                    .f64_histogram($instrument)
                    .with_description($description)
                    .build()
            });
    };
}

effect_histogram!(
    HTTP_EFFECT_DURATION_MS,
    "wamn-connection-http",
    "wamn.http_effect.duration_ms",
    "trusted HTTP connection effect latency in ms, by effect.operation"
);
effect_histogram!(
    BLOBSTORE_DURATION_MS,
    "wamn-blobstore",
    "wamn.blobstore.duration_ms",
    "wasmcloud:blobstore effect latency in ms, by effect.operation"
);

/// The `effect.operation` label the non-postgres surfaces record their duration
/// under.
///
/// `wamn:postgres` keeps `db.operation` instead: it is the OTel DB semantic
/// convention AND a frozen published label — see [`record_effect_ms`].
pub const EFFECT_OPERATION: &str = "effect.operation";

/// Fill the run-coordinate fields [`effect_span`] declared `Empty`.
///
/// Called from the macro's expansion, so it must be reachable from every plugin
/// module rather than private to this one.
pub fn record_run(span: &tracing::Span, run: Option<EffectRun<'_>>) {
    if let Some(run) = run {
        span.record("wamn.run_id", run.run_id);
        span.record("wamn.requirement", run.requirement);
    }
}

/// Record the graph fields that [`effect_span`] declares.
///
/// The caller supplies the bound invocation. If the invocation is absent,
/// record empty strings and zeros.
pub fn record_graph(span: &tracing::Span, graph: Option<EffectGraph<'_>>) {
    span.record(
        "wamn.package_id",
        graph.map_or("", |graph| graph.package_id.as_str()),
    );
    span.record("wamn.graph_id", graph.map_or("", |graph| graph.graph_id));
    span.record(
        "wamn.graph_version",
        graph.map_or(0, |graph| graph.graph_version),
    );
    span.record("wamn.node_id", graph.map_or("", |graph| graph.node_id));
    span.record("wamn.occurrence", graph.map_or(0, |graph| graph.occurrence));
    span.record(
        "wamn.component_digest",
        graph
            .and_then(|graph| graph.component_digest)
            .map_or_default(std::string::ToString::to_string),
    );
    span.record(
        "wamn.component_name",
        graph.map_or("", |graph| graph.component_name),
    );
    span.record("wamn.operation", graph.map_or("", |graph| graph.operation));
}

/// Open an effect span with the interface fields first and shared fields after them.
///
/// ```text
/// effect_span!(
///     "wamn.postgres",
///     EffectIdentity { project_env_key: Some(&project_env_key), project: &project, component: component_id },
///     None,
///     db.system = "postgresql",
///     db.operation = op,      // <- the trailing comma is required
/// )
/// ```
///
/// The surface's own fields come FIRST in the emitted span, so `wamn:postgres`
/// keeps the exact field order it published. They are spliced as raw tokens, so
/// the last one must carry a trailing comma.
///
/// A surface that can source its graph position calls [`record_graph`] on the
/// returned span; the macro declares those fields but never fills them, because
/// only the call site knows whether it holds an invocation. `effect.outcome` is
/// declared the same way and filled by an [`EffectOutcomeGuard`] the call site
/// builds from the span before it runs the effect.
///
/// The caller instruments the awaited effect with the returned span
/// (`future.instrument(span).await`); entering it around a synchronous prelude
/// would not cover the await that is the effect.
///
/// The process tracing subscriber exports the span through OpenTelemetry when
/// configured. The span inherits the current span as its parent.
#[macro_export]
macro_rules! effect_span {
    (
        $name:literal,
        $identity:expr,
        $run:expr,
        $($surface_field:tt)*
    ) => {{
        // Named and typed so the macro cannot lie about what it accepts
        // (M-MACROS-DONT-LIE): a wrong second argument fails here rather than
        // inside an inscrutable `tracing` expansion.
        let identity: $crate::effect_span::EffectIdentity<'_> = $identity;
        let span = tracing::info_span!(
            $name,
            $($surface_field)*
            wamn.project_env_key = identity.project_env_key.map(|key| key.as_str()).unwrap_or(""),
            wamn.project = %identity.project,
            wamn.component = %identity.component,
            wamn.package_id = tracing::field::Empty,
            wamn.graph_id = tracing::field::Empty,
            wamn.graph_version = tracing::field::Empty,
            wamn.node_id = tracing::field::Empty,
            wamn.occurrence = tracing::field::Empty,
            wamn.component_digest = tracing::field::Empty,
            wamn.component_name = tracing::field::Empty,
            wamn.operation = tracing::field::Empty,
            wamn.run_id = tracing::field::Empty,
            wamn.requirement = tracing::field::Empty,
            effect.outcome = tracing::field::Empty,
        );
        $crate::effect_span::record_run(&span, $run);
        span
    }};
}

pub use crate::effect_span;

/// Record one effect's elapsed time in milliseconds on the caller's histogram.
/// The caller supplies the operation label key, and this function adds `wamn.project`.
pub fn record_effect_ms(
    duration_ms: &opentelemetry::metrics::Histogram<f64>,
    operation_key: &'static str,
    operation: &'static str,
    project: &str,
    elapsed: Duration,
) {
    duration_ms.record(
        elapsed.as_secs_f64() * 1000.0,
        &[
            opentelemetry::KeyValue::new(operation_key, operation),
            opentelemetry::KeyValue::new("wamn.project", project.to_string()),
        ],
    );
}

/// Span-shape test support for the surfaces that fill this vocabulary.
///
/// It lives beside the vocabulary and not beside one surface. Every surface
/// freezes the WHOLE span value as a literal, so a second copy of the reader
/// could disagree with the first about what a trace reader receives.
#[cfg(test)]
mod span_tests {
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};

    /// The spans one call exported, read back through an in-memory exporter, so
    /// an assertion names what a trace reader RECEIVES rather than what the call
    /// site wrote.
    ///
    /// The layer's own bookkeeping attributes — tracing target, source location,
    /// thread, and busy/idle timings — are switched off, so the exported set is
    /// exactly the span's declared fields and a field the enrichment should not
    /// carry cannot hide among them.
    #[derive(Debug)]
    pub struct SpanCapture {
        exporter: InMemorySpanExporter,
        provider: SdkTracerProvider,
        _guard: tracing::subscriber::DefaultGuard,
    }

    impl SpanCapture {
        pub fn install(tracer: &'static str) -> Self {
            use opentelemetry::trace::TracerProvider as _;
            use tracing_subscriber::layer::SubscriberExt as _;

            let exporter = InMemorySpanExporter::default();
            let provider = SdkTracerProvider::builder()
                .with_simple_exporter(exporter.clone())
                .build();
            let layer = tracing_opentelemetry::layer()
                .with_tracer(provider.tracer(tracer))
                .with_target(false)
                .with_location(false)
                .with_threads(false)
                .with_tracked_inactivity(false);
            let guard =
                tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
            Self {
                exporter,
                provider,
                _guard: guard,
            }
        }

        /// Every span of one name, in the order the exporter finished them, each
        /// as its sorted attribute set.
        ///
        /// A test that opens two spans reads both. Two calls that record the
        /// same attributes are one repeated value here, which is what makes
        /// "these two calls are indistinguishable" a failing assertion.
        pub fn every_span(&self, name: &str) -> Vec<Vec<(String, String)>> {
            self.provider.force_flush().expect("test spans must flush");
            self.exporter
                .get_finished_spans()
                .expect("test span exporter must remain readable")
                .iter()
                .filter(|span| span.name == name)
                .map(|span| {
                    let mut attributes: Vec<(String, String)> = span
                        .attributes
                        .iter()
                        .map(|attr| (attr.key.to_string(), attr.value.to_string()))
                        .collect();
                    attributes.sort();
                    attributes
                })
                .collect()
        }

        /// The one span of that name, for a test that opened exactly one.
        pub fn attributes(&self, name: &str) -> Vec<(String, String)> {
            let mut spans = self.every_span(name);
            assert_eq!(spans.len(), 1, "exactly one {name} span must be exported");
            spans.pop().expect("the one exported span")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One effect span, opened and settled the way a surface settles it, read
    /// back as the value `effect.outcome` carries.
    fn observed_outcome(tracer: &'static str, settled: Option<EffectOutcome>) -> String {
        let capture = span_tests::SpanCapture::install(tracer);
        {
            let span = effect_span!(
                "wamn.outcome_test",
                EffectIdentity {
                    project_env_key: Some(
                        &"org-a--dev--project".parse().expect("fixture coordinate")
                    ),
                    project: "project-a",
                    component: "component-a",
                },
                None,
                effect.operation = "probe",
            );
            let mut guard = EffectOutcomeGuard::new(&span);
            if let Some(outcome) = settled {
                guard.settle(outcome);
            }
        }
        capture
            .attributes("wamn.outcome_test")
            .into_iter()
            .find(|(key, _)| key.as_str() == EFFECT_OUTCOME)
            .expect("every effect span carries an outcome")
            .1
    }

    #[test]
    fn every_effect_outcome_reaches_the_exported_span() {
        for (settled, expected) in [
            (
                Some(EffectOutcome::RefusedBeforeDispatch),
                "refused-before-dispatch",
            ),
            (Some(EffectOutcome::Responded), "responded"),
            (Some(EffectOutcome::Timeout), "timeout"),
            (None, "cancelled"),
            (Some(EffectOutcome::EffectUncertain), "effect-uncertain"),
            (Some(EffectOutcome::ResponseLost), "response-lost"),
        ] {
            assert_eq!(observed_outcome("outcome-table-test", settled), expected);
        }
    }
}
