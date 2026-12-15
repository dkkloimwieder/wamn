//! Connection validation shared by the runtime and control.

use std::fmt;

use serde_json::Value;

/// A refused configuration write, or its database failure.
#[derive(Debug)]
pub struct ConnectionError {
    pub code: &'static str,
    pub field: &'static str,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.field)?;
        if let Some(reason) = self.reason() {
            write!(f, ": {reason}")?;
        }
        Ok(())
    }
}

impl ConnectionError {
    /// Explain a connection refusal that the caller can resolve.
    pub fn reason(&self) -> Option<&'static str> {
        match self.code {
            "ipv6_authority_not_supported" => Some(
                "the operator CRD's allowedHosts pattern has no bracketed IPv6 form; give a hostname that resolves to the device",
            ),
            "local_only_connection_requires_local_target" => {
                Some("local_only connections belong to local targets")
            }
            _ => None,
        }
    }
}
impl std::error::Error for ConnectionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}
impl ConnectionError {
    /// Attach an infrastructure failure to the existing administration error.
    pub fn with_source(code: &'static str, field: &'static str, source: anyhow::Error) -> Self {
        Self {
            code,
            field,
            source: Some(source.into_boxed_dyn_error()),
        }
    }
}

/// Build a refusal using the field named in the control response.
pub fn refuse(code: &'static str, field: &'static str) -> ConnectionError {
    ConnectionError {
        code,
        field,
        source: None,
    }
}

/// Validate that each field required by the schema is present.
pub fn validate_required_fields(parameters: &Value, schema: &Value) -> Result<(), ConnectionError> {
    if schema["required"].as_array().is_some_and(|fields| {
        fields.iter().any(|field| {
            field
                .as_str()
                .is_none_or(|field| parameters.get(field).is_none())
        })
    }) {
        return Err(refuse("invalid_input", "parameters"));
    }
    Ok(())
}

/// Validate the JSON schema vocabulary used by integration and auth parameters.
pub fn validates(value: &Value, schema: &Value) -> bool {
    if let Some(expected) = schema["type"].as_str() {
        let matches = match expected {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "number" => value.is_number(),
            "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
            "null" => value.is_null(),
            _ => false,
        };
        if !matches {
            return false;
        }
    }
    if schema["enum"]
        .as_array()
        .is_some_and(|values| !values.contains(value))
    {
        return false;
    }
    if let Some(text) = value.as_str() {
        let length = text.chars().count() as u64;
        if schema["minLength"].as_u64().is_some_and(|min| length < min)
            || schema["maxLength"].as_u64().is_some_and(|max| length > max)
        {
            return false;
        }
    }
    if let Some(number) = value.as_f64()
        && (schema["minimum"].as_f64().is_some_and(|min| number < min)
            || schema["maximum"].as_f64().is_some_and(|max| number > max))
    {
        return false;
    }
    if let Some(values) = value.as_array()
        && let Some(items) = schema.get("items")
        && !values.iter().all(|value| validates(value, items))
    {
        return false;
    }
    if let Some(values) = value.as_object() {
        if validate_required_fields(value, schema).is_err() {
            return false;
        }
        for (field, value) in values {
            if let Some(definition) = schema["properties"].get(field) {
                if !validates(value, definition) {
                    return false;
                }
            } else if schema["additionalProperties"] == false {
                return false;
            }
        }
    }
    true
}
