//! Opt-in Codex prefix diagnostics. Compare serialized components, not token
//! estimates. Only sizes, change categories and actual provider counts leave RAM.
use rig::agent::{MultiTurnStreamItem, StreamingResult};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::task::Poll;

#[derive(Debug, Clone, Default)]
pub(super) struct History(Arc<Mutex<Option<(Snapshot, Option<u64>)>>>);

#[derive(Debug, PartialEq)]
struct Part {
    kind: &'static str,
    bytes: usize,
    digest: [u8; 32],
}

impl Part {
    fn new(kind: &'static str, value: &impl serde::Serialize) -> Self {
        let bytes = serde_json::to_vec(value).unwrap_or_default();
        Self {
            kind,
            bytes: bytes.len(),
            digest: Sha256::digest(&bytes).into(),
        }
    }
}

#[derive(Debug)]
struct Snapshot {
    parts: Vec<Part>,
    tool_count: usize,
}

impl Snapshot {
    fn capture(body: &serde_json::Map<String, Value>) -> Self {
        let options: std::collections::BTreeMap<_, _> = body
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "input" | "tools" | "instructions"))
            .collect();
        let mut parts = vec![
            Part::new("options", &options),
            Part::new("tools", &body.get("tools")),
            Part::new("instructions", &body.get("instructions")),
        ];
        if let Some(items) = body.get("input").and_then(Value::as_array) {
            for item in items {
                let kind = match (item["type"].as_str(), item["role"].as_str()) {
                    (Some("function_call_output"), _) => "tool_result",
                    (Some("function_call"), _) => "tool_call",
                    (Some("reasoning"), _) => "reasoning",
                    (_, Some("developer")) => "developer",
                    (_, Some("user")) => "user",
                    (_, Some("assistant")) => "assistant",
                    _ => "other",
                };
                parts.push(Part::new(kind, item));
            }
        } else {
            parts.push(Part::new("input", &body.get("input")));
        }
        Self {
            parts,
            tool_count: body
                .get("tools")
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
        }
    }

    fn report(&self, previous: Option<&(Snapshot, Option<u64>)>) -> Value {
        let mut same = 0;
        let change = if let Some((old, _)) = previous {
            same = old
                .parts
                .iter()
                .zip(&self.parts)
                .take_while(|(a, b)| a == b)
                .count();
            match (old.parts.get(same), self.parts.get(same)) {
                (None, None) => "identical",
                (None, Some(_)) => "append",
                (Some(_), None) => "shorter",
                (Some(p), _) => p.kind,
            }
        } else {
            "first"
        };
        json!({"change":change,"same_input_items":same.saturating_sub(3),
            "previous_input_tokens":previous.and_then(|(_,tokens)|*tokens),
            "input_items":self.parts.len()-3,"tool_count":self.tool_count,
            "tools_bytes":self.parts[1].bytes,"instructions_bytes":self.parts[2].bytes,
            "same_input_bytes":self.parts.iter().take(same).skip(3).map(|p|p.bytes).sum::<usize>(),
            "input_bytes":self.parts[3..].iter().map(|p|p.bytes).sum::<usize>()})
    }
}

struct Pending {
    history: History,
    snapshot: Snapshot,
    session: Option<uuid::Uuid>,
}
type Slot = Arc<Mutex<Option<Pending>>>;
tokio::task_local! {static CURRENT:Slot;}

pub(super) fn capture(history: &History, body: &serde_json::Map<String, Value>) {
    let _ = CURRENT.try_with(|slot| {
        let session = body
            .get("prompt_cache_key")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok());
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending {
            history: history.clone(),
            snapshot: Snapshot::capture(body),
            session,
        });
    });
}

// Scope each poll, not the process: concurrent runs and cancelled streams
// cannot attach one request's usage to another. Rig supplies the decoded usage.
pub(crate) fn traced(mut stream: StreamingResult) -> StreamingResult {
    if std::env::var_os("ZEROSTACK_CACHE_TRACE").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return stream;
    }
    let slot = Slot::default();
    Box::pin(futures::stream::poll_fn(move |cx| {
        let result = CURRENT.sync_scope(slot.clone(), || stream.as_mut().poll_next(cx));
        if let Poll::Ready(Some(Ok(MultiTurnStreamItem::CompletionCall(call)))) = &result
            && let Some(pending) = slot.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            let mut last = pending.history.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut row = pending.snapshot.report(last.as_ref());
            *last = Some((pending.snapshot, call.usage.input_tokens));
            drop(last);
            row["at"] = json!(chrono::Utc::now().to_rfc3339());
            row["session"] = json!(pending.session);
            row["call_index"] = json!(call.call_index);
            row["input_tokens"] = json!(call.usage.input_tokens);
            row["cached_tokens"] = json!(call.usage.cached_input_tokens);
            row["output_tokens"] = json!(call.usage.output_tokens);
            if let Err(error) = append(&row) {
                tracing::warn!(%error,"cannot write Codex cache trace");
            }
        }
        result
    }))
}

fn append(row: &Value) -> std::io::Result<()> {
    let dir = crate::session::storage::data_dir();
    std::fs::create_dir_all(&dir)?;
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options
        .create(true)
        .append(true)
        .open(dir.join("codex-cache.jsonl"))?;
    f.write_all(format!("{row}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_prefix_edits_without_logging_values() {
        let mut req = json!({"instructions":"secret","model":"secret","tools":[{"name":"secret"}],"input":[{"role":"user","content":"secret"},{"type":"function_call_output","output":"secret"}]});
        let snapshot = |v: &Value| Snapshot::capture(v.as_object().unwrap());
        let old = (snapshot(&req), Some(100));
        let report = |v: &Value| snapshot(v).report(Some(&old));
        assert_eq!(report(&req)["change"], "identical");
        req["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"assistant"}));
        assert_eq!(report(&req)["change"], "append");
        req["input"][1]["output"] = json!("changed");
        let row = report(&req);
        assert_eq!(row["change"], "tool_result");
        assert_eq!(row["same_input_items"], 1);
        assert_eq!(row["previous_input_tokens"], 100);
        assert!(!row.to_string().contains("secret"));
        req["tools"] = json!([]);
        assert_eq!(report(&req)["change"], "tools");
    }
}
