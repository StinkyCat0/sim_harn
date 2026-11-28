//! Embedded schema table. Nothing here touches the filesystem at runtime: the
//! schema that ships is the schema in the binary, so a stale `schema/` copy
//! cannot drift from the validator.

pub const FILES: &[(&str, &str)] = &[
    (
        "common/identifiers.schema.json",
        include_str!("../../../schema/v1/common/identifiers.schema.json"),
    ),
    (
        "common/provenance.schema.json",
        include_str!("../../../schema/v1/common/provenance.schema.json"),
    ),
    (
        "common/budget.schema.json",
        include_str!("../../../schema/v1/common/budget.schema.json"),
    ),
    (
        "hmp/frame.schema.json",
        include_str!("../../../schema/v1/hmp/frame.schema.json"),
    ),
    (
        "hmp/error.schema.json",
        include_str!("../../../schema/v1/hmp/error.schema.json"),
    ),
    (
        "hmp/content-block.schema.json",
        include_str!("../../../schema/v1/hmp/content-block.schema.json"),
    ),
    (
        "hmp/initialize-request.schema.json",
        include_str!("../../../schema/v1/hmp/initialize-request.schema.json"),
    ),
    (
        "hmp/initialize-result.schema.json",
        include_str!("../../../schema/v1/hmp/initialize-result.schema.json"),
    ),
    (
        "hmp/tools-list-result.schema.json",
        include_str!("../../../schema/v1/hmp/tools-list-result.schema.json"),
    ),
    (
        "hmp/tool-call-params.schema.json",
        include_str!("../../../schema/v1/hmp/tool-call-params.schema.json"),
    ),
    (
        "hmp/tool-call-result.schema.json",
        include_str!("../../../schema/v1/hmp/tool-call-result.schema.json"),
    ),
    (
        "harness/tool-descriptor.schema.json",
        include_str!("../../../schema/v1/harness/tool-descriptor.schema.json"),
    ),
    (
        "harness/run-manifest.schema.json",
        include_str!("../../../schema/v1/harness/run-manifest.schema.json"),
    ),
    (
        "harness/trace-record.schema.json",
        include_str!("../../../schema/v1/harness/trace-record.schema.json"),
    ),
    (
        "harness/context-plan.schema.json",
        include_str!("../../../schema/v1/harness/context-plan.schema.json"),
    ),
    (
        "harness/eval-case.schema.json",
        include_str!("../../../schema/v1/harness/eval-case.schema.json"),
    ),
    (
        "harness/eval-report.schema.json",
        include_str!("../../../schema/v1/harness/eval-report.schema.json"),
    ),
    (
        "harness/harness-bundle.schema.json",
        include_str!("../../../schema/v1/harness/harness-bundle.schema.json"),
    ),
    (
        "harness/edit-manifest.schema.json",
        include_str!("../../../schema/v1/harness/edit-manifest.schema.json"),
    ),
    (
        "harness/sim-record.schema.json",
        include_str!("../../../schema/v1/harness/sim-record.schema.json"),
    ),
];

/// Raw schema text by path relative to `schema/v1/`.
pub fn schema_for(path: &str) -> Option<&'static str> {
    FILES
        .iter()
        .find(|(name, _)| *name == path)
        .map(|(_, text)| *text)
}

/// Parsed embedded schema. Panics only on a schema that is not valid JSON,
/// which the conformance test catches first.
pub fn document(path: &str) -> Option<serde_json::Value> {
    let raw = schema_for(path)?;
    Some(serde_json::from_str(raw).expect("embedded schema is valid JSON"))
}
