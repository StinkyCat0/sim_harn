//! Append-only record of operator decisions.
//!
//! The ledger is a JSONL file under `.sim_harn/`; the last decision for a
//! step wins. Malformed lines are skipped so a partial write can never make
//! the whole ledger unreadable.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use harness_schema::StepId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Granted,
    Denied,
}

#[derive(Clone, Debug)]
pub struct ApprovalLedger {
    path: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LedgerLine {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    step_id: Option<StepId>,
    decision: Decision,
    at: i64,
    /// The session/grant scope this decision applies to, when it is not tied
    /// to a single step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl ApprovalLedger {
    /// Open (creating if needed) `<root>/.sim_harn/approvals.jsonl`.
    pub fn open(root: &Path) -> io::Result<Self> {
        let state = root.join(".sim_harn");
        fs::create_dir_all(&state)?;
        let path = state.join("approvals.jsonl");
        OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append a decision and flush it to disk before returning.
    pub fn record(&mut self, step_id: &StepId, decision: Decision) -> io::Result<()> {
        let line = LedgerLine {
            step_id: Some(step_id.clone()),
            decision,
            at: now_ms(),
            scope: None,
        };
        self.write_line(&line)
    }

    /// Record an operator grant for a whole session scope: a tool name or a
    /// command prefix the guard should accept without asking again.
    pub fn grant(&mut self, prefix: &str) -> io::Result<()> {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "approval prefix must not be empty",
            ));
        }
        if prefix.chars().count() > 200 || prefix.contains(['\n', '\r']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "approval prefix is too long or contains a newline",
            ));
        }
        let line = LedgerLine {
            step_id: None,
            decision: Decision::Granted,
            at: now_ms(),
            scope: Some(prefix.to_string()),
        };
        self.write_line(&line)
    }

    fn write_line(&self, line: &LedgerLine) -> io::Result<()> {
        let mut encoded = serde_json::to_vec(line).map_err(io::Error::other)?;
        encoded.push(b'\n');

        let mut file = OpenOptions::new().append(true).open(&self.path)?;
        file.write_all(&encoded)?;
        file.sync_all()
    }

    /// The last recorded decision for `step_id`, if any.
    pub fn lookup(&self, step_id: &StepId) -> Option<Decision> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => return None,
        };
        let mut found = None;
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<LedgerLine>(line) {
                if entry.step_id.as_ref() == Some(step_id) {
                    found = Some(entry.decision);
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("harness-guard-{tag}-{nanos}"));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn records_and_looks_up_the_last_decision() {
        let root = scratch_root("ledger");
        let step = StepId::parse("run-1700000000000-a1b2c3:t1:s2").unwrap();
        let other = StepId::parse("run-1700000000000-a1b2c3:t1:s3").unwrap();

        let mut ledger = ApprovalLedger::open(&root).unwrap();
        assert_eq!(ledger.lookup(&step), None);
        ledger.record(&step, Decision::Denied).unwrap();
        assert_eq!(ledger.lookup(&step), Some(Decision::Denied));
        ledger.record(&step, Decision::Granted).unwrap();
        ledger.record(&other, Decision::Denied).unwrap();
        assert_eq!(ledger.lookup(&step), Some(Decision::Granted));
        assert_eq!(ledger.lookup(&other), Some(Decision::Denied));

        let raw = fs::read_to_string(ledger.path()).unwrap();
        let line: serde_json::Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
        assert_eq!(line["stepId"], "run-1700000000000-a1b2c3:t1:s2");
        assert_eq!(line["decision"], "denied");
        assert!(line["at"].is_i64());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn grants_are_scoped_and_do_not_resolve_step_lookups() {
        let root = scratch_root("grant");
        let step = StepId::parse("run-1700000000000-a1b2c3:t1:s1").unwrap();
        let mut ledger = ApprovalLedger::open(&root).unwrap();
        ledger.grant("git push").unwrap();
        assert!(ledger.grant("   ").is_err());

        let raw = fs::read_to_string(ledger.path()).unwrap();
        let line: serde_json::Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
        assert_eq!(line["decision"], "granted");
        assert_eq!(line["scope"], "git push");
        assert!(
            line["stepId"].is_null(),
            "grant is not tied to a step: {line}"
        );
        assert_eq!(ledger.lookup(&step), None);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let root = scratch_root("malformed");
        let step = StepId::parse("run-1700000000000-a1b2c3:t1:s1").unwrap();
        let ledger = ApprovalLedger::open(&root).unwrap();
        let mut ledger = ledger;
        ledger.record(&step, Decision::Granted).unwrap();
        {
            let mut file = OpenOptions::new().append(true).open(ledger.path()).unwrap();
            file.write_all(b"not json\n{\"stepId\":\"nope\"}\n")
                .unwrap();
        }
        assert_eq!(ledger.lookup(&step), Some(Decision::Granted));
        fs::remove_dir_all(&root).unwrap();
    }
}
