//! The one JSON-Schema validator in the tree.
//!
//! Supported keywords are a closed set: an unknown keyword is an error, not
//! something to ignore, because ignoring it would let a schema claim a
//! constraint it never enforces. `$ref` resolves inside the document and
//! across embedded files; depth is capped at 32.

use std::collections::BTreeSet;

use regex::Regex;
use serde_json::Value;

use crate::schema_document;

const MAX_DEPTH: usize = 32;

const SUPPORTED: &[&str] = &[
    "$schema",
    "$id",
    "$defs",
    "definitions",
    "title",
    "description",
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "const",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "pattern",
    "oneOf",
    "anyOf",
    "$ref",
    "format",
];

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ValidationError {
    /// JSON pointer into the instance (`""` is the root).
    pub pointer: String,
    pub keyword: String,
    pub message: String,
}

impl ValidationError {
    fn new(pointer: &str, keyword: &str, message: impl Into<String>) -> Self {
        Self {
            pointer: pointer.to_string(),
            keyword: keyword.to_string(),
            message: message.into(),
        }
    }
}

/// Validate `instance` against `schema`. The schema document is also the base
/// for local `$ref`s; cross-file refs load from the embedded table.
pub fn validate(schema: &Value, instance: &Value) -> Result<(), Vec<ValidationError>> {
    if let Some(error) = scan_keywords(schema, "", &mut BTreeSet::new()) {
        return Err(vec![error]);
    }
    let mut errors = Vec::new();
    validate_node(schema, instance, schema, "", &mut errors, 0);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Walk every schema node (not instance data) and reject unknown keywords.
fn scan_keywords(
    schema: &Value,
    path: &str,
    seen: &mut BTreeSet<*const Value>,
) -> Option<ValidationError> {
    let object = schema.as_object()?;
    let ptr = schema as *const Value;
    if !seen.insert(ptr) {
        return None;
    }
    for key in object.keys() {
        if !SUPPORTED.contains(&key.as_str()) {
            return Some(ValidationError::new(
                "",
                "unsupported",
                format!("schema keyword `{key}` at {path}{key} is not supported"),
            ));
        }
    }
    for key in ["properties", "$defs", "definitions"] {
        if let Some(map) = object.get(key).and_then(Value::as_object) {
            for (name, child) in map {
                if let Some(error) = scan_keywords(child, &format!("{path}{key}/{name}/"), seen) {
                    return Some(error);
                }
            }
        }
    }
    for key in ["items", "additionalProperties"] {
        if let Some(child) = object.get(key) {
            if child.is_object() {
                if let Some(error) = scan_keywords(child, &format!("{path}{key}/"), seen) {
                    return Some(error);
                }
            }
        }
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(items) = object.get(key).and_then(Value::as_array) {
            for (index, child) in items.iter().enumerate() {
                if let Some(error) = scan_keywords(child, &format!("{path}{key}/{index}/"), seen) {
                    return Some(error);
                }
            }
        }
    }
    None
}

fn validate_node(
    schema: &Value,
    instance: &Value,
    root: &Value,
    pointer: &str,
    errors: &mut Vec<ValidationError>,
    depth: usize,
) {
    let Some(object) = schema.as_object() else {
        // Boolean schemas are not in the supported subset; `true`/`false` only
        // appear as additionalProperties, handled by the caller.
        return;
    };

    if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
        if depth >= MAX_DEPTH {
            errors.push(ValidationError::new(
                pointer,
                "$ref",
                format!("$ref depth limit {MAX_DEPTH} reached at `{reference}`"),
            ));
            return;
        }
        match resolve(reference, root) {
            Ok((target, target_root)) => {
                validate_node(&target, instance, &target_root, pointer, errors, depth + 1);
            }
            Err(message) => {
                errors.push(ValidationError::new(pointer, "$ref", message));
            }
        }
        return;
    }

    if let Some(kind) = object.get("type") {
        if !type_matches(kind, instance) {
            errors.push(ValidationError::new(
                pointer,
                "type",
                format!("expected {}, got {}", type_label(kind), json_type(instance)),
            ));
            return;
        }
    }

    if let Some(expected) = object.get("const") {
        if expected != instance {
            errors.push(ValidationError::new(
                pointer,
                "const",
                format!("expected constant {expected}, got {instance}"),
            ));
        }
    }

    if let Some(options) = object.get("enum").and_then(Value::as_array) {
        if !options.iter().any(|option| option == instance) {
            errors.push(ValidationError::new(
                pointer,
                "enum",
                format!("{instance} is not one of the declared values"),
            ));
        }
    }

    if let Some(number) = instance.as_f64() {
        if let Some(minimum) = object.get("minimum").and_then(Value::as_f64) {
            if number < minimum {
                errors.push(ValidationError::new(
                    pointer,
                    "minimum",
                    format!("{number} is below minimum {minimum}"),
                ));
            }
        }
        if let Some(maximum) = object.get("maximum").and_then(Value::as_f64) {
            if number > maximum {
                errors.push(ValidationError::new(
                    pointer,
                    "maximum",
                    format!("{number} is above maximum {maximum}"),
                ));
            }
        }
    }

    if let Some(text) = instance.as_str() {
        if let Some(pattern) = object.get("pattern").and_then(Value::as_str) {
            match Regex::new(pattern) {
                Ok(regex) if !regex.is_match(text) => {
                    errors.push(ValidationError::new(
                        pointer,
                        "pattern",
                        format!("`{text}` does not match `{pattern}`"),
                    ));
                }
                Ok(_) => {}
                Err(error) => {
                    errors.push(ValidationError::new(
                        pointer,
                        "pattern",
                        format!("invalid pattern `{pattern}`: {error}"),
                    ));
                }
            }
        }
    }

    if let Some(items) = instance.as_array() {
        if let Some(min) = object.get("minItems").and_then(Value::as_u64) {
            if (items.len() as u64) < min {
                errors.push(ValidationError::new(
                    pointer,
                    "minItems",
                    format!("{} item(s), minimum {min}", items.len()),
                ));
            }
        }
        if let Some(max) = object.get("maxItems").and_then(Value::as_u64) {
            if items.len() as u64 > max {
                errors.push(ValidationError::new(
                    pointer,
                    "maxItems",
                    format!("{} item(s), maximum {max}", items.len()),
                ));
            }
        }
        if let Some(item_schema) = object.get("items") {
            for (index, item) in items.iter().enumerate() {
                let item_pointer = join(pointer, &index.to_string());
                let mut item_errors = Vec::new();
                validate_node(
                    item_schema,
                    item,
                    root,
                    &item_pointer,
                    &mut item_errors,
                    depth,
                );
                if let Some(first) = item_errors.into_iter().next() {
                    errors.push(ValidationError::new(
                        &item_pointer,
                        "items",
                        format!("item does not match: {} ({})", first.message, first.keyword),
                    ));
                }
            }
        }
    }

    if let Some(object_value) = instance.as_object() {
        if let Some(required) = object.get("required").and_then(Value::as_array) {
            for key in required.iter().filter_map(Value::as_str) {
                if !object_value.contains_key(key) {
                    errors.push(ValidationError::new(
                        &join(pointer, key),
                        "required",
                        format!("missing required property `{key}`"),
                    ));
                }
            }
        }
        if let Some(properties) = object.get("properties").and_then(Value::as_object) {
            for (key, child) in properties {
                if let Some(value) = object_value.get(key) {
                    validate_node(child, value, root, &join(pointer, key), errors, depth);
                }
            }
        }
        if let Some(additional) = object.get("additionalProperties") {
            let known: BTreeSet<&str> = object
                .get("properties")
                .and_then(Value::as_object)
                .map(|map| map.keys().map(String::as_str).collect())
                .unwrap_or_default();
            for (key, value) in object_value {
                if known.contains(key.as_str()) {
                    continue;
                }
                match additional {
                    Value::Bool(false) => errors.push(ValidationError::new(
                        &join(pointer, key),
                        "additionalProperties",
                        format!("property `{key}` is not allowed"),
                    )),
                    Value::Bool(true) => {}
                    schema_value => validate_node(
                        schema_value,
                        value,
                        root,
                        &join(pointer, key),
                        errors,
                        depth,
                    ),
                }
            }
        }
    }

    if let Some(branches) = object.get("oneOf").and_then(Value::as_array) {
        let matches = branches
            .iter()
            .filter(|branch| is_valid(branch, instance, root, depth + 1))
            .count();
        if matches != 1 {
            errors.push(ValidationError::new(
                pointer,
                "oneOf",
                format!(
                    "matched {matches} of {} branches, expected exactly 1",
                    branches.len()
                ),
            ));
        }
    }

    if let Some(branches) = object.get("anyOf").and_then(Value::as_array) {
        if !branches
            .iter()
            .any(|branch| is_valid(branch, instance, root, depth + 1))
        {
            errors.push(ValidationError::new(
                pointer,
                "anyOf",
                format!("matched 0 of {} branches", branches.len()),
            ));
        }
    }
}

fn is_valid(schema: &Value, instance: &Value, root: &Value, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let mut errors = Vec::new();
    validate_node(schema, instance, root, "", &mut errors, depth);
    errors.is_empty()
}

/// Resolve a `$ref`, returning the target and the document it lives in (so a
/// nested local ref inside a cross-file target resolves in that file).
fn resolve(reference: &str, root: &Value) -> Result<(Value, Value), String> {
    let (file, fragment) = match reference.split_once('#') {
        Some((file, fragment)) => (file, fragment),
        None => (reference, ""),
    };

    let (document, doc_root) = if file.is_empty() {
        (root.clone(), root.clone())
    } else {
        let raw = schema_document::schema_for(file)
            .ok_or_else(|| format!("unresolved $ref `{reference}`: no embedded schema `{file}`"))?;
        let parsed: Value = serde_json::from_str(raw)
            .map_err(|error| format!("embedded schema `{file}` is not JSON: {error}"))?;
        (parsed.clone(), parsed)
    };

    let target = if fragment.is_empty() {
        document
    } else {
        let pointer = fragment
            .strip_prefix('/')
            .ok_or_else(|| format!("unsupported $ref fragment `{fragment}`"))?;
        let mut current = document;
        for token in pointer.split('/') {
            let token = token.replace("~1", "/").replace("~0", "~");
            current = match current {
                Value::Object(map) => map
                    .get(&token)
                    .cloned()
                    .ok_or_else(|| format!("unresolved $ref `{reference}`: `{token}` is absent"))?,
                Value::Array(items) => {
                    let index: usize = token.parse().map_err(|_| {
                        format!("unresolved $ref `{reference}`: `{token}` is not an index")
                    })?;
                    items.get(index).cloned().ok_or_else(|| {
                        format!("unresolved $ref `{reference}`: index {index} is out of range")
                    })?
                }
                _ => {
                    return Err(format!(
                        "unresolved $ref `{reference}`: cannot descend into {}",
                        json_type(&current)
                    ))
                }
            };
        }
        current
    };

    Ok((target, doc_root))
}

fn type_matches(kind: &Value, instance: &Value) -> bool {
    match kind {
        Value::String(name) => matches_type(name, instance),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| matches_type(name, instance)),
        _ => false,
    }
}

fn matches_type(name: &str, instance: &Value) -> bool {
    match name {
        "object" => instance.is_object(),
        "array" => instance.is_array(),
        "string" => instance.is_string(),
        "boolean" => instance.is_boolean(),
        "null" => instance.is_null(),
        "number" => instance.is_number(),
        "integer" => instance
            .as_f64()
            .map(|number| number.fract() == 0.0)
            .unwrap_or(false),
        _ => false,
    }
}

fn type_label(kind: &Value) -> String {
    match kind {
        Value::String(name) => name.clone(),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("|"),
        _ => "?".into(),
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn join(pointer: &str, token: &str) -> String {
    let token = token.replace('~', "~0").replace('/', "~1");
    format!("{pointer}/{token}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unsupported_keyword_fails_closed() {
        let schema = json!({ "type": "object", "minLength": 1 });
        let errors = validate(&schema, &json!({})).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].keyword, "unsupported");
        assert!(errors[0].message.contains("minLength"));
    }

    #[test]
    fn required_pointer_names_the_property() {
        let schema = json!({
            "type": "object",
            "required": ["a"],
            "properties": { "a": { "type": "integer" } }
        });
        let errors = validate(&schema, &json!({})).unwrap_err();
        assert_eq!(errors[0].keyword, "required");
        assert_eq!(errors[0].pointer, "/a");
    }

    #[test]
    fn one_of_reports_only_the_branch_keyword() {
        let schema = json!({
            "oneOf": [
                { "type": "object", "required": ["a"] },
                { "type": "object", "required": ["b"] }
            ]
        });
        let errors = validate(&schema, &json!({})).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].keyword, "oneOf");
    }
}
