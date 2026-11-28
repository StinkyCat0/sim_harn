//! Argument validation uses the schema engine, never a second hand-rolled
//! checker. A model that invents a field is wrong about intent, so unknown
//! parameters are errors.

use harness_schema::{validate, ToolDescriptor, ValidationError};
use serde_json::{Map, Value};

pub fn validate_arguments(
    descriptor: &ToolDescriptor,
    arguments: &Value,
) -> Result<(), Vec<ValidationError>> {
    validate(&descriptor.input_schema, arguments)
}

/// Read access to already-validated arguments. Defaults are safe because
/// validation rejected missing required values and wrong types.
pub struct Args<'a> {
    values: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    pub fn new(arguments: &'a Value) -> Self {
        static EMPTY: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
        Self {
            values: arguments.as_object().unwrap_or(&EMPTY),
        }
    }

    pub fn str(&self, key: &str) -> &str {
        self.values
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn opt_str(&self, key: &str) -> Option<&str> {
        self.values.get(key).and_then(Value::as_str)
    }

    pub fn int(&self, key: &str) -> Option<u64> {
        self.values.get(key).and_then(Value::as_u64)
    }

    pub fn int_or(&self, key: &str, default: u64) -> u64 {
        self.int(key).unwrap_or(default)
    }

    pub fn flag(&self, key: &str) -> bool {
        self.values
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_catalog::find;
    use serde_json::json;

    #[test]
    fn rejects_unknown_fields_and_wrong_types() {
        let read = find("read_file").unwrap();
        let unknown = validate_arguments(&read, &json!({"path": "a", "verbose": true}));
        assert_eq!(unknown.unwrap_err()[0].keyword, "additionalProperties");
        let wrong = validate_arguments(&read, &json!({"path": 7}));
        assert_eq!(wrong.unwrap_err()[0].keyword, "type");
        validate_arguments(&read, &json!({"path": "a"})).unwrap();
    }
}
