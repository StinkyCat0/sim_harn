//! Reports land under `.sim_harn/evals/reports/<runId>.json`; the index is an
//! append-only JSONL line per report. Both are derived from the report object.

use std::path::{Path, PathBuf};

use harness_schema::{schema_document, validate, EvalReport};

pub fn write(project_root: &Path, report: &EvalReport) -> std::io::Result<PathBuf> {
    let value = serde_json::to_value(report)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let schema = schema_document::document("harness/eval-report.schema.json")
        .expect("eval-report schema is embedded");
    if let Err(errors) = validate(&schema, &value) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "eval report violates schema: {:?}",
                errors
                    .iter()
                    .map(|error| format!("{} at {}", error.keyword, error.pointer))
                    .collect::<Vec<_>>()
            ),
        ));
    }

    let evals = project_root.join(".sim_harn").join("evals");
    let reports = evals.join("reports");
    std::fs::create_dir_all(&reports)?;
    let path = reports.join(format!("{}.json", report.run_id));
    let pretty = serde_json::to_vec_pretty(report)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    std::fs::write(&path, pretty)?;

    let index = evals.join("index.jsonl");
    let line = serde_json::to_string(report)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(index)?;
    writeln!(file, "{line}")?;
    file.flush()?;
    Ok(path)
}
