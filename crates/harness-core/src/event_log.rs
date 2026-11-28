//! Append-only JSONL log with monotonic sequence numbers. A crash leaves a
//! readable prefix; every line is a complete `LoggedEvent`.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::clock::{Clock, SystemClock};
use crate::event::{Event, LoggedEvent, Seq};

pub struct EventLog {
    path: PathBuf,
    file: File,
    clock: Arc<dyn Clock>,
    next_seq: Seq,
}

impl EventLog {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        Self::open_with_clock(path, Arc::new(SystemClock))
    }

    pub fn open_with_clock(path: &Path, clock: Arc<dyn Clock>) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let next_seq = if path.exists() {
            read_events(path)?
                .iter()
                .map(|event| event.seq)
                .max()
                .map(|seq| seq + 1)
                .unwrap_or(1)
        } else {
            1
        };
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            clock,
            next_seq,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&mut self, event: Event) -> std::io::Result<Seq> {
        let seq = self.next_seq;
        let logged = LoggedEvent {
            seq,
            at: self.clock.now_ms(),
            event,
        };
        let line = serde_json::to_string(&logged)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        writeln!(self.file, "{line}")?;
        self.file.flush()?;
        self.next_seq += 1;
        Ok(seq)
    }

    pub fn read_all(&self) -> std::io::Result<Vec<LoggedEvent>> {
        read_events(&self.path)
    }
}

fn read_events(path: &Path) -> std::io::Result<Vec<LoggedEvent>> {
    let file = File::open(path)?;
    let mut events = Vec::new();
    for (index, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let event: LoggedEvent = serde_json::from_str(&line).map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{}:{}: {error}", path.display(), index + 1),
            )
        })?;
        events.push(event);
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FixedClock;

    #[test]
    fn appends_monotonic_sequences_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("log-{}-{}", std::process::id(), now_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let clock = FixedClock::new(42);
        {
            let mut log = EventLog::open_with_clock(&path, Arc::new(clock)).unwrap();
            assert_eq!(log.append(Event::User { text: "a".into() }).unwrap(), 1);
            assert_eq!(
                log.append(Event::Assistant { text: "b".into() }).unwrap(),
                2
            );
            assert_eq!(log.append(Event::User { text: "c".into() }).unwrap(), 3);
        }
        let reopened = EventLog::open(&path).unwrap();
        let events = reopened.read_all().unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[1].seq, 2);
        assert_eq!(events[1].at, 42);
        assert_eq!(events[1].event.kind(), "assistant");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn now_nanos() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }
}
