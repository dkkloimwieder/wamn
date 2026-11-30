//! Build event condition inputs and read the row project.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::{Envelope, UnavailableColumn};
use serde::Serialize;
use serde_json::{Map, Value};
use wamn_package::RowOperation as Op;
use wamn_package::canonical_name::CanonicalName;

/// Project deployment identity carried by one CDC image.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowProject {
    /// The image is present and has no `project_id`; database residency governs.
    Absent,
    /// The image carries a string project identity.
    Project(wamn_registry::ProjectEnvKey),
    /// The image is absent or carries a non-string project identity.
    Unscopable,
}

/// Borrow row images for the condition. Column values remain strings or null.
/// A missing column and a SQL NULL both evaluate to null.
#[derive(Serialize)]
struct EventContext<'a> {
    new: Option<&'a Map<String, Value>>,
    old: Option<&'a Map<String, Value>>,
    op: &'static str,
}

/// The row-level project carried by an event image. [`RowProject::Absent`] means
/// the package row relies on its separately verified database-residency target:
///
/// - a DELETE under REPLICA IDENTITY DEFAULT — the old image carries the key
///   column (`id`) ONLY, not `project_id` (the .17 design contract); or
/// - a package application table with no `project_id` column.
///
/// The caller can accept `Absent` only after the catalog credential confirms
/// that the package resides in the project database. A present string
/// remains an additional equality guard; any other carrier is unscopable.
fn row_project(envelope: &Envelope) -> RowProject {
    let image: &Map<String, Value> = match envelope.op {
        Op::Insert | Op::Update => match envelope.new.as_ref() {
            Some(image) => image,
            None => return RowProject::Unscopable,
        },
        // A DELETE's only image is the old key columns; under DEFAULT that is
        // never project-bearing, but read it anyway — if the entity later runs
        // REPLICA IDENTITY FULL (l5i9.31) the old image carries project_id and
        // deletes become scopable with zero change here.
        Op::Delete => match envelope.old.as_ref() {
            Some(image) => image,
            None => return RowProject::Unscopable,
        },
    };
    match image.get("project_id") {
        None => RowProject::Absent,
        Some(Value::String(project)) => project
            .parse()
            .map_or(RowProject::Unscopable, RowProject::Project),
        Some(_) => RowProject::Unscopable,
    }
}

#[derive(Serialize)]
struct EventInput<'a> {
    event: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    new: Option<&'a Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    old: Option<&'a Map<String, Value>>,
    #[serde(skip_serializing_if = "<[UnavailableColumn]>::is_empty")]
    unavailable: &'a [UnavailableColumn],
}

/// Project one wire envelope into the component-facing event document.
pub fn event_input(envelope: &Envelope) -> Value {
    serde_json::to_value(EventInput {
        event: envelope.op.as_str(),
        new: envelope.new.as_ref(),
        old: envelope.old.as_ref(),
        unavailable: &envelope.unavailable,
    })
    .expect("event input serializes")
}

/// Refusal while matching a data-change workflow.
#[derive(Debug)]
pub struct MatchError {
    operation: &'static str,
    failure: MatchFailure,
}

#[derive(Debug)]
enum MatchFailure {
    Contract(&'static str),
    Condition(Box<jmespath::JmespathError>),
}

impl MatchError {
    /// The operation that refused the event.
    pub fn operation(&self) -> &'static str {
        self.operation
    }

    fn contract(detail: &'static str) -> Self {
        Self {
            operation: "match data-change workflow",
            failure: MatchFailure::Contract(detail),
        }
    }

    fn condition(operation: &'static str, source: jmespath::JmespathError) -> Self {
        Self {
            operation,
            failure: MatchFailure::Condition(Box::new(source)),
        }
    }
}

impl std::fmt::Display for MatchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.failure {
            MatchFailure::Condition(source) => source.fmt(formatter),
            MatchFailure::Contract(detail) => formatter.write_str(detail),
        }
    }
}

impl std::error::Error for MatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.failure {
            MatchFailure::Condition(source) => Some(source.as_ref()),
            MatchFailure::Contract(_) => None,
        }
    }
}

/// Validate the syntax accepted by data-change matching.
///
/// # Errors
/// Returns the condition parser's error when the expression is invalid.
pub fn validate_condition(condition: &str) -> Result<(), MatchError> {
    compile(condition).map(drop)
}

fn compile(condition: &str) -> Result<jmespath::Expression<'static>, MatchError> {
    jmespath::compile(condition)
        .map_err(|error| MatchError::condition("compile data-change condition", error))
}

struct CompiledCondition {
    version: i32,
    expression: Arc<jmespath::Expression<'static>>,
}

/// Reuse parsed conditions for a workload. Admission still reads the current enabled row.
#[derive(Default)]
pub struct Conditions(Mutex<HashMap<Box<str>, CompiledCondition>>);

impl std::fmt::Debug for Conditions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Conditions").finish_non_exhaustive()
    }
}

impl Conditions {
    /// Drop parsed conditions for workflows absent from the enabled consumer list.
    pub fn retain_enabled(&self, workflows: &[CanonicalName]) {
        let enabled: HashSet<_> = workflows.iter().map(CanonicalName::as_str).collect();
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|workflow, _| enabled.contains(workflow.as_ref()));
    }

    /// Check the project, lineage depth and condition from the current delivery row.
    pub fn matches(
        &self,
        envelope: &Envelope,
        project: &wamn_registry::ProjectEnvKey,
        workflow: &str,
        condition: Option<(i32, &str)>,
    ) -> Result<bool, MatchError> {
        if envelope
            .causation
            .as_ref()
            .is_some_and(|parent| parent.depth >= 16)
        {
            return Err(MatchError::contract("event lineage is too deep"));
        }
        match row_project(envelope) {
            RowProject::Project(other) if other != *project => return Ok(false),
            RowProject::Unscopable => {
                return Err(MatchError::contract("invalid event project"));
            }
            _ => {}
        }
        let Some((version, source)) = condition else {
            return Ok(true);
        };
        let condition = self.expression(workflow, version, source)?;
        if envelope.old.is_none() && super::oldref::references_old(condition.as_ast()) {
            return Err(MatchError::contract("old image is missing"));
        }
        condition
            .search(EventContext {
                new: envelope.new.as_ref(),
                old: envelope.old.as_ref(),
                op: envelope.op.as_str(),
            })
            .map(|value| value.is_truthy())
            .map_err(|error| MatchError::condition("evaluate data-change condition", error))
    }

    fn expression(
        &self,
        workflow: &str,
        version: i32,
        source: &str,
    ) -> Result<Arc<jmespath::Expression<'static>>, MatchError> {
        let matches = |compiled: &&CompiledCondition| {
            compiled.version == version && compiled.expression.as_str() == source
        };
        if let Some(compiled) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(workflow)
            .filter(matches)
        {
            return Ok(Arc::clone(&compiled.expression));
        }
        let expression = Arc::new(compile(source)?);
        let mut expressions = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(compiled) = expressions.get(workflow).filter(matches) {
            return Ok(Arc::clone(&compiled.expression));
        }
        expressions.insert(
            workflow.into(),
            CompiledCondition {
                version,
                expression: Arc::clone(&expression),
            },
        );
        Ok(expression)
    }
}
