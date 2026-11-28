//! Schema <-> fixture <-> Rust type conformance.
//!
//! Valid fixtures must validate, deserialize into their DTO, re-serialize, and
//! validate again. Invalid fixtures must fail with exactly the intended
//! keyword: a set comparison, not a "contains" check.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use harness_schema::*;
use serde_json::Value;

const CASES: &[(&str, &str)] = &[
    ("provenance.json", "common/provenance.schema.json"),
    ("budget.json", "common/budget.schema.json"),
    ("hmp-frame-request.json", "hmp/frame.schema.json"),
    ("hmp-frame-notification.json", "hmp/frame.schema.json"),
    ("hmp-frame-response.json", "hmp/frame.schema.json"),
    ("hmp-frame-error.json", "hmp/frame.schema.json"),
    ("hmp-error.json", "hmp/error.schema.json"),
    ("content-block-text.json", "hmp/content-block.schema.json"),
    ("content-block-json.json", "hmp/content-block.schema.json"),
    (
        "initialize-request.json",
        "hmp/initialize-request.schema.json",
    ),
    (
        "initialize-result.json",
        "hmp/initialize-result.schema.json",
    ),
    (
        "tools-list-result.json",
        "hmp/tools-list-result.schema.json",
    ),
    (
        "tool-descriptor.json",
        "harness/tool-descriptor.schema.json",
    ),
    ("tool-call-params.json", "hmp/tool-call-params.schema.json"),
    ("tool-call-result.json", "hmp/tool-call-result.schema.json"),
    ("run-manifest.json", "harness/run-manifest.schema.json"),
    ("trace.jsonl", "harness/trace-record.schema.json"),
    ("context-plan.json", "harness/context-plan.schema.json"),
    ("eval-case.json", "harness/eval-case.schema.json"),
    ("eval-report.json", "harness/eval-report.schema.json"),
    ("harness-bundle.json", "harness/harness-bundle.schema.json"),
    ("edit-manifest.json", "harness/edit-manifest.schema.json"),
    ("sim-record.json", "harness/sim-record.schema.json"),
];

/// fixture path under `fixtures/v1/invalid`, schema path (schema/v1 unless it
/// points into the fixtures tree), intended keyword.
const INVALID: &[(&str, &str, &str)] = &[
    (
        "type/run-manifest-task.json",
        "harness/run-manifest.schema.json",
        "type",
    ),
    (
        "required/run-manifest-no-task.json",
        "harness/run-manifest.schema.json",
        "required",
    ),
    (
        "additionalProperties/run-manifest-extra.json",
        "harness/run-manifest.schema.json",
        "additionalProperties",
    ),
    (
        "items/eval-case-tag.json",
        "harness/eval-case.schema.json",
        "items",
    ),
    (
        "enum/run-manifest-split.json",
        "harness/run-manifest.schema.json",
        "enum",
    ),
    (
        "const/run-manifest-version.json",
        "harness/run-manifest.schema.json",
        "const",
    ),
    (
        "pattern/run-manifest-runid.json",
        "harness/run-manifest.schema.json",
        "pattern",
    ),
    (
        "minimum/budget-max-turns.json",
        "common/budget.schema.json",
        "minimum",
    ),
    (
        "maximum/tool-descriptor-timeout.json",
        "harness/tool-descriptor.schema.json",
        "maximum",
    ),
    (
        "minItems/eval-case-checks.json",
        "harness/eval-case.schema.json",
        "minItems",
    ),
    (
        "maxItems/eval-case-tags.json",
        "harness/eval-case.schema.json",
        "maxItems",
    ),
    (
        "oneOf/frame-incomplete.json",
        "hmp/frame.schema.json",
        "oneOf",
    ),
    ("anyOf/error-detail.json", "hmp/error.schema.json", "anyOf"),
    (
        "ref/dangling.json",
        "fixtures/v1/invalid/ref/dangling.schema.json",
        "$ref",
    ),
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn schema_value(path: &str) -> Value {
    if path.starts_with("fixtures/") {
        serde_json::from_str(&read(path)).expect("fixture schema is JSON")
    } else {
        let raw = schema_document::schema_for(path)
            .unwrap_or_else(|| panic!("embedded schema `{path}` is missing"));
        serde_json::from_str(raw).expect("embedded schema is JSON")
    }
}

fn roundtrip(fixture: &str, value: &Value) -> Value {
    macro_rules! check {
        ($ty:ty) => {{
            let typed: $ty = serde_json::from_value(value.clone())
                .unwrap_or_else(|error| panic!("{fixture} -> {}: {error}", stringify!($ty)));
            serde_json::to_value(&typed).expect("serializes")
        }};
    }
    match fixture {
        "provenance.json" => check!(Provenance),
        "budget.json" => check!(Budget),
        "hmp-frame-request.json"
        | "hmp-frame-notification.json"
        | "hmp-frame-response.json"
        | "hmp-frame-error.json" => check!(HmpFrame),
        "hmp-error.json" => check!(ErrorObject),
        "content-block-text.json" | "content-block-json.json" => check!(ContentBlock),
        "initialize-request.json" => check!(InitializeRequest),
        "initialize-result.json" => check!(InitializeResult),
        "tools-list-result.json" => check!(ToolsListResult),
        "tool-descriptor.json" => check!(ToolDescriptor),
        "tool-call-params.json" => check!(ToolCallParams),
        "tool-call-result.json" => check!(ToolCallResult),
        "run-manifest.json" => check!(RunManifest),
        "context-plan.json" => check!(ContextPlan),
        "eval-case.json" => check!(EvalCase),
        "eval-report.json" => check!(EvalReport),
        "harness-bundle.json" => check!(HarnessBundle),
        "edit-manifest.json" => check!(EditManifest),
        "sim-record.json" => check!(SimRecord),
        other => panic!("no DTO mapped for fixture `{other}`"),
    }
}

#[test]
fn valid_fixtures_validate_and_roundtrip() {
    for (fixture, schema_path) in CASES {
        let schema = schema_value(schema_path);
        let raw = read(&format!("fixtures/v1/valid/{fixture}"));
        if fixture.ends_with(".jsonl") {
            let records: Vec<Value> = raw
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| {
                    serde_json::from_str(line).unwrap_or_else(|error| panic!("{fixture}: {error}"))
                })
                .collect();
            assert_eq!(records.len(), 13, "{fixture} must cover all record types");
            for record in records {
                validate(&schema, &record)
                    .unwrap_or_else(|errors| panic!("{fixture}: {errors:?}\n{record}"));
                let typed: TraceRecord = serde_json::from_value(record.clone())
                    .unwrap_or_else(|error| panic!("{fixture} -> TraceRecord: {error}"));
                let encoded = serde_json::to_value(&typed).expect("serializes");
                validate(&schema, &encoded)
                    .unwrap_or_else(|errors| panic!("{fixture} roundtrip: {errors:?}"));
            }
            continue;
        }

        let value: Value = serde_json::from_str(&raw).expect("fixture is JSON");
        validate(&schema, &value).unwrap_or_else(|errors| panic!("{fixture} invalid: {errors:?}"));
        let encoded = roundtrip(fixture, &value);
        validate(&schema, &encoded)
            .unwrap_or_else(|errors| panic!("{fixture} roundtrip invalid: {errors:?}\n{encoded}"));
    }
}

#[test]
fn invalid_fixtures_fail_with_exactly_the_intended_keyword() {
    for (fixture, schema_path, expected) in INVALID {
        let schema = schema_value(schema_path);
        let raw = read(&format!("fixtures/v1/invalid/{fixture}"));
        let value: Value = serde_json::from_str(&raw).expect("fixture is JSON");
        let errors = validate(&schema, &value)
            .err()
            .unwrap_or_else(|| panic!("{fixture} unexpectedly validated"));
        let keywords: BTreeSet<&str> = errors.iter().map(|error| error.keyword.as_str()).collect();
        assert_eq!(
            keywords,
            BTreeSet::from([*expected]),
            "{fixture}: {errors:?}"
        );
        assert!(
            errors.iter().all(|error| !error.pointer.is_empty()
                || *expected == "oneOf"
                || *expected == "$ref"),
            "{fixture}: expected a pointer for `{expected}`: {errors:?}"
        );
    }
}

#[test]
fn every_embedded_schema_parses_and_uses_only_supported_keywords() {
    for (path, _) in schema_document::FILES {
        let schema = schema_value(path);
        match validate(&schema, &Value::Null) {
            Ok(()) => {}
            Err(errors) => assert!(
                !errors.iter().any(|error| error.keyword == "unsupported"),
                "{path}: {errors:?}"
            ),
        }
    }
}

#[test]
fn identifier_definitions_resolve_across_files() {
    let samples = [
        ("runId", "run-1700000000000-a1b2c3"),
        ("turnId", "run-1700000000000-a1b2c3:t3"),
        ("stepId", "run-1700000000000-a1b2c3:t3:s2"),
        ("problemId", "P5"),
        ("attemptId", "P5:a2"),
        (
            "harnessDigest",
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        ("caseId", "edit_and_verify"),
        ("bundleId", "coding-default"),
    ];
    for (kind, sample) in samples {
        let schema = serde_json::json!({
            "$ref": format!("common/identifiers.schema.json#/$defs/{kind}")
        });
        validate(&schema, &Value::String(sample.to_string()))
            .unwrap_or_else(|errors| panic!("{kind}: {errors:?}"));
    }
    let refusing = serde_json::json!({
        "$ref": "common/identifiers.schema.json#/$defs/runId"
    });
    let errors = validate(&refusing, &Value::String("run-1".into())).unwrap_err();
    assert_eq!(errors[0].keyword, "pattern");
    assert_eq!(errors[0].pointer, "");
}

#[test]
fn unresolved_ref_is_an_error() {
    let schema = serde_json::json!({
        "$ref": "common/identifiers.schema.json#/$defs/nope"
    });
    let errors = validate(&schema, &Value::Null).unwrap_err();
    assert_eq!(errors[0].keyword, "$ref");
    assert!(errors[0].message.contains("nope"));
}
