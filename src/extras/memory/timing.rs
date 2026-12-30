//! How long the Hindsight requests take.
//!
//! Nothing else records them: a `reflect` that outlives `reflectTimeoutMs`
//! silently falls back to a recall, and the timeouts are ceilings, not
//! measurements. Every request the client sends appends one JSON line to
//! `hindsight-timings.jsonl` under the data directory, so a report can say
//! what the calls actually cost on this host.
//!
//! Recording is instrumentation: a failure to write is dropped rather than
//! failing the turn.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// File under the data directory holding the records.
const FILE_NAME: &str = "hindsight-timings.jsonl";
/// Records kept once the file passes the byte cap; the oldest go first.
const MAX_RECORDS: usize = 4_000;
/// Size that triggers a trim.
const MAX_BYTES: u64 = 512 * 1024;

/// The request a record describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Op {
    Reflect,
    Recall,
    SessionAppend,
    Retain,
}

impl Op {
    /// Stable name used in records and reports.
    pub fn name(self) -> &'static str {
        match self {
            Op::Reflect => "reflect",
            Op::Recall => "recall",
            Op::SessionAppend => "session-append",
            Op::Retain => "retain",
        }
    }
}

/// How the request ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// The server answered a 2xx.
    Ok,
    /// The client's timeout expired before the server answered.
    Timeout,
    /// The server answered a non-2xx.
    Http { status: u16 },
    /// The request produced no response at all (refused, reset, bad DNS).
    Error,
}

impl Outcome {
    pub fn label(&self) -> String {
        match self {
            Outcome::Ok => "ok".to_string(),
            Outcome::Timeout => "timeout".to_string(),
            Outcome::Http { status } => format!("http {status}"),
            Outcome::Error => "error".to_string(),
        }
    }
}

/// One request, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// When the request finished, RFC 3339.
    pub at: String,
    pub op: Op,
    pub outcome: Outcome,
    /// Wall time the request took.
    pub ms: u64,
    /// The ceiling the client applied to it.
    pub timeout_ms: u64,
}

impl Record {
    pub fn new(op: Op, outcome: Outcome, elapsed: Duration, timeout_ms: u64) -> Self {
        Self {
            at: chrono::Utc::now().to_rfc3339(),
            op,
            outcome,
            ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            timeout_ms,
        }
    }

    /// A record for a request that started at `started`.
    pub fn timed(op: Op, outcome: Outcome, started: std::time::Instant, timeout_ms: u64) -> Self {
        Self::new(op, outcome, started.elapsed(), timeout_ms)
    }
}

pub fn path() -> PathBuf {
    crate::session::storage::data_dir().join(FILE_NAME)
}

/// Append one record. Instrumentation never fails a turn, so every error here
/// is dropped.
pub fn record(record: &Record) {
    tracing::debug!(
        "hindsight {} {} in {} ms (limit {} ms)",
        record.op.name(),
        record.outcome.label(),
        record.ms,
        record.timeout_ms
    );
    let path = path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(line) = serde_json::to_string(record) else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    let _ = writeln!(file, "{line}");
    drop(file);
    trim_if_large(&path);
}

/// Keep the file bounded: past the byte cap the oldest records go.
fn trim_if_large(path: &Path) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    if metadata.len() <= MAX_BYTES {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(MAX_RECORDS);
    let mut kept = lines[start..].join("\n");
    kept.push('\n');
    let _ = crate::session::storage::atomic_write(path, kept.as_bytes());
}

/// Every recorded request, oldest first. A damaged line is skipped so it
/// cannot hide the records around it.
pub fn read() -> Vec<Record> {
    let Ok(text) = std::fs::read_to_string(path()) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<Record>(line).ok())
        .collect()
}

/// What the records say about one request kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub op: Op,
    pub count: usize,
    pub ok: usize,
    pub timeout: usize,
    pub other: usize,
    pub p50_ms: u64,
    pub p90_ms: u64,
    pub max_ms: u64,
    /// The ceiling the most recent call of this op carried.
    pub timeout_ms: u64,
}

/// Per-op statistics over RECORDS, one entry per op seen, ordered by op.
pub fn summarize(records: &[Record]) -> Vec<Summary> {
    let mut by_op: BTreeMap<Op, Vec<&Record>> = BTreeMap::new();
    for record in records {
        by_op.entry(record.op).or_default().push(record);
    }
    by_op
        .into_iter()
        .map(|(op, records)| {
            let mut times: Vec<u64> = records.iter().map(|record| record.ms).collect();
            times.sort_unstable();
            let count = records.len();
            Summary {
                op,
                count,
                ok: records
                    .iter()
                    .filter(|record| record.outcome == Outcome::Ok)
                    .count(),
                timeout: records
                    .iter()
                    .filter(|record| record.outcome == Outcome::Timeout)
                    .count(),
                other: count
                    - records
                        .iter()
                        .filter(|record| matches!(record.outcome, Outcome::Ok | Outcome::Timeout))
                        .count(),
                p50_ms: percentile(&times, 0.5),
                p90_ms: percentile(&times, 0.9),
                max_ms: times.last().copied().unwrap_or(0),
                timeout_ms: records.last().map(|record| record.timeout_ms).unwrap_or(0),
            }
        })
        .collect()
}

/// Nearest-rank percentile over sorted TIMES.
fn percentile(sorted: &[u64], fraction: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (fraction * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

/// The text `zerostack memory timings` prints: per-op statistics, then the
/// newest `recent` records, newest last.
pub fn report(records: &[Record], recent: usize) -> String {
    if records.is_empty() {
        return format!(
            "no Hindsight requests recorded yet ({} holds none)\n",
            path().display()
        );
    }
    let mut out = String::new();
    let first = records
        .first()
        .map(|record| record.at.as_str())
        .unwrap_or("");
    let last = records
        .last()
        .map(|record| record.at.as_str())
        .unwrap_or("");
    let _ = writeln!(
        out,
        "{} requests recorded, {} .. {}",
        records.len(),
        first,
        last
    );
    let _ = writeln!(
        out,
        "\n{:<15} {:>5} {:>5} {:>8} {:>5} {:>8} {:>8} {:>8} {:>8}",
        "op", "n", "ok", "timeout", "other", "p50ms", "p90ms", "maxms", "limit"
    );
    for summary in summarize(records) {
        let _ = writeln!(
            out,
            "{:<15} {:>5} {:>5} {:>8} {:>5} {:>8} {:>8} {:>8} {:>8}",
            summary.op.name(),
            summary.count,
            summary.ok,
            summary.timeout,
            summary.other,
            summary.p50_ms,
            summary.p90_ms,
            summary.max_ms,
            summary.timeout_ms
        );
    }
    if recent > 0 {
        let _ = writeln!(out, "\nlast {recent}:");
        let start = records.len().saturating_sub(recent);
        for record in &records[start..] {
            let _ = writeln!(
                out,
                "{} {:<15} {:<9} {:>7} ms / {} ms",
                record.at,
                record.op.name(),
                record.outcome.label(),
                record.ms,
                record.timeout_ms
            );
        }
    }
    out
}

/// Print what `zerostack memory timings` shows. With `json`, the records
/// themselves, one object per line as they are stored.
pub fn print_report(recent: usize, json: bool) -> anyhow::Result<()> {
    let records = read();
    if json {
        for record in &records {
            println!("{}", serde_json::to_string(record)?);
        }
        return Ok(());
    }
    print!("{}", report(&records, recent));
    Ok(())
}
