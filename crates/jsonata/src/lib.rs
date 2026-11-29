//! JSONata evaluation for the palette guest.

use jsonata_core::evaluator::{Context, Evaluator, EvaluatorOptions};
use jsonata_core::parser;
use jsonata_core::value::JValue;

/// Why an evaluation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvaluationErrorType {
    /// The expression does not parse.
    Expression,
    /// The expression parsed and failed on this input.
    Evaluation,
}

/// A failed evaluation, with the engine's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluationError {
    type_: EvaluationErrorType,
    message: String,
}

impl std::fmt::Display for EvaluationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for EvaluationError {}

impl EvaluationError {
    pub fn error_type(&self) -> EvaluationErrorType {
        self.type_
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

/// Evaluate `expression` on `input` and return the result as JSON text.
pub fn evaluate(expression: &str, input: &serde_json::Value) -> Result<String, EvaluationError> {
    evaluate_with_parameters(expression, input, &serde_json::Value::Null)
}

/// Evaluate with the node's optional parameters bound to `$parameters`.
pub fn evaluate_with_parameters(
    expression: &str,
    input: &serde_json::Value,
    parameters: &serde_json::Value,
) -> Result<String, EvaluationError> {
    let ast = parser::parse(expression).map_err(|error| EvaluationError {
        type_: EvaluationErrorType::Expression,
        message: error.to_string(),
    })?;
    let data = JValue::from(input.clone());
    let mut context = Context::new();
    if !parameters.is_null() {
        context.bind("parameters".to_owned(), JValue::from(parameters.clone()));
    }
    let result = Evaluator::with_options(context, EvaluatorOptions::default())
        .evaluate(&ast, &data)
        .map_err(|error| EvaluationError {
            type_: EvaluationErrorType::Evaluation,
            message: error.message().to_owned(),
        })?;
    result.to_json_string().map_err(|error| EvaluationError {
        type_: EvaluationErrorType::Evaluation,
        message: format!("the result is not JSON: {error}"),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{EvaluationErrorType, evaluate, evaluate_with_parameters};

    #[test]
    fn parameters_are_bound_without_changing_the_input() {
        let output = evaluate_with_parameters(
            r#"{"key": key, "type": $parameters.record_type}"#,
            &json!({"key": "1"}),
            &json!({"record_type": "customer"}),
        )
        .unwrap();
        let observed: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(observed["key"], "1");
        assert_eq!(observed["type"], "customer");
    }

    #[test]
    fn a_path_that_matches_nothing_emits_null() {
        let output = evaluate("absent.field", &json!({"new": {}})).unwrap();
        let observed: Value = serde_json::from_str(&output).unwrap();
        assert!(observed.is_null());
    }

    #[test]
    fn an_expression_that_does_not_parse_is_an_expression_fault() {
        let error = evaluate("new.[", &json!({})).unwrap_err();
        assert_eq!(error.error_type(), EvaluationErrorType::Expression);
    }

    #[test]
    fn a_failure_on_the_input_is_an_evaluation_fault() {
        let error = evaluate("new.id + 1", &json!({"new": {"id": "m-1"}})).unwrap_err();
        assert_eq!(error.error_type(), EvaluationErrorType::Evaluation);
    }
}
