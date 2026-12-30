//! HTTP client for the Hindsight API the other coding agents share.
//!
//! Every call speaks the API directly: the automatic path does not go through
//! MCP and never depends on the model choosing a tool. Endpoints:
//!
//! - `POST /v1/default/banks/{bank}/memories/recall` — raw memories
//! - `POST /v1/default/banks/{bank}/reflect` — synthesized answer
//! - `POST /v1/default/banks/{bank}/sessions/{id}` — session write-back
//! - `POST /v1/default/banks/{bank}/memories` — per-turn retain fallback

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::MemoryMessage;
use super::config::Settings;
use super::timing::{self, Record};

/// The timeout a session append or retain gets in the background.
pub(crate) const WRITEBACK_TIMEOUT_MS: u64 = 15_000;

#[derive(Debug)]
pub(crate) struct Client {
    api_url: String,
    bank: String,
    token: Option<String>,
    headers: BTreeMap<String, String>,
    http: reqwest::Client,
}

/// The document a session's conversation is saved into, shared with the
/// coding-agents plugin's convention so a bank reads the same whichever
/// agent wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Document {
    pub id: String,
    pub tags: Vec<String>,
    pub metadata: BTreeMap<String, String>,
    pub context: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppendOutcome {
    Ok,
    /// The server predates the sessions API (`404`, or `405` where the path
    /// exists for other methods).
    Unsupported,
}

fn http() -> &'static reqwest::Client {
    static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(concat!("zerostack/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Percent-encode one URL path segment (`encodeURIComponent` rules, so a bank
/// id like `coding-agent::repo` matches the plugin's requests byte for byte).
pub(crate) fn encode_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn truncate(text: &str) -> String {
    let mut out: String = text.chars().take(300).collect();
    if out.len() < text.len() {
        out.push('…');
    }
    out
}

fn local_timestamp() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

impl Client {
    pub(crate) fn new(settings: &Settings, bank: &str) -> Self {
        Self::with_http(settings, bank, http().clone())
    }

    pub(crate) fn with_http(settings: &Settings, bank: &str, http: reqwest::Client) -> Self {
        Self {
            api_url: settings.api_url.trim_end_matches('/').to_string(),
            bank: bank.to_string(),
            token: settings.api_token.clone(),
            headers: settings.api_headers.clone(),
            http,
        }
    }

    pub(crate) fn bank_url(&self, suffix: &str) -> String {
        format!(
            "{}/v1/default/banks/{}{}",
            self.api_url,
            encode_component(&self.bank),
            suffix
        )
    }

    /// One timed request. Every call is recorded in the timing log, whether it
    /// answered, timed out or failed, so the report shows real durations next
    /// to the ceiling that bounded them.
    async fn post(
        &self,
        op: timing::Op,
        url: &str,
        body: &Value,
        timeout_ms: u64,
    ) -> Result<(u16, String), String> {
        let mut request = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .timeout(Duration::from_millis(timeout_ms.max(1)))
            .body(body.to_string());
        if let Some(token) = self.token.as_deref().filter(|token| !token.is_empty()) {
            request = request.bearer_auth(token);
        }
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        let started = std::time::Instant::now();
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                let outcome = if error.is_timeout() {
                    timing::Outcome::Timeout
                } else {
                    timing::Outcome::Error
                };
                timing::record(&Record::timed(op, outcome, started, timeout_ms));
                return Err(format!("{error}"));
            }
        };
        let status = response.status().as_u16();
        let text = match response.text().await {
            Ok(text) => text,
            Err(error) => {
                let outcome = if error.is_timeout() {
                    timing::Outcome::Timeout
                } else {
                    timing::Outcome::Error
                };
                timing::record(&Record::timed(op, outcome, started, timeout_ms));
                return Err(format!("{error}"));
            }
        };
        let outcome = if (200..300).contains(&status) {
            timing::Outcome::Ok
        } else {
            timing::Outcome::Http { status }
        };
        timing::record(&Record::timed(op, outcome, started, timeout_ms));
        Ok((status, text))
    }

    /// Raw recall. A bank that does not exist yet answers `404`: no memories.
    pub(crate) async fn recall(
        &self,
        settings: &Settings,
        query: &str,
        timeout_ms: u64,
    ) -> Result<Vec<String>, String> {
        let body = Value::Object(recall_body(settings, query, &local_timestamp()));
        let (status, text) = self
            .post(
                timing::Op::Recall,
                &self.bank_url("/memories/recall"),
                &body,
                timeout_ms,
            )
            .await?;
        if status == 404 {
            return Ok(Vec::new());
        }
        if !(200..300).contains(&status) {
            return Err(format!("recall {status}: {}", truncate(&text)));
        }
        let value: Value =
            serde_json::from_str(&text).map_err(|error| format!("recall response: {error}"))?;
        Ok(parse_recall_results(&value))
    }

    /// Synthesized answer over the whole bank. Slow; the caller bounds it.
    pub(crate) async fn reflect(
        &self,
        settings: &Settings,
        query: &str,
        timeout_ms: u64,
    ) -> Result<String, String> {
        let body = json!({"query": query, "budget": settings.reflect_budget});
        let (status, text) = self
            .post(
                timing::Op::Reflect,
                &self.bank_url("/reflect"),
                &body,
                timeout_ms,
            )
            .await?;
        if !(200..300).contains(&status) {
            return Err(format!("reflect {status}: {}", truncate(&text)));
        }
        let value: Value =
            serde_json::from_str(&text).map_err(|error| format!("reflect response: {error}"))?;
        Ok(value
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string())
    }

    /// Append the turn's messages to the Hindsight session.
    pub(crate) async fn append_session(
        &self,
        session_id: &str,
        document: &Document,
        messages: &[MemoryMessage],
        turn_end: bool,
        timeout_ms: u64,
    ) -> Result<AppendOutcome, String> {
        let body = session_append_body(document, messages, turn_end);
        let (status, text) = self
            .post(
                timing::Op::SessionAppend,
                &self.bank_url(&format!("/sessions/{}", encode_component(session_id))),
                &body,
                timeout_ms,
            )
            .await?;
        if status == 404 || status == 405 {
            return Ok(AppendOutcome::Unsupported);
        }
        if !(200..300).contains(&status) {
            return Err(format!("session append {status}: {}", truncate(&text)));
        }
        Ok(AppendOutcome::Ok)
    }

    /// Per-turn retain, for a server without the sessions API.
    pub(crate) async fn retain(
        &self,
        session_id: &str,
        document: &Document,
        messages: &[MemoryMessage],
        timeout_ms: u64,
    ) -> Result<(), String> {
        let content = transcript_jsonl(messages);
        if content.is_empty() {
            return Ok(());
        }
        let first_id = messages
            .first()
            .map(|message| message.id.as_str())
            .unwrap_or("");
        let mut item = json!({
            "content": content,
            "document_id": document.id,
            "update_mode": "append",
            "tags": document.tags,
            "metadata": document.metadata,
        });
        if let Some(context) = &document.context {
            item["context"] = json!(context);
        }
        let body = json!({
            "items": [item],
            "async": true,
            "operation_id": operation_id(session_id, first_id),
        });
        let (status, text) = self
            .post(
                timing::Op::Retain,
                &self.bank_url("/memories"),
                &body,
                timeout_ms,
            )
            .await?;
        if !(200..300).contains(&status) {
            return Err(format!("retain {status}: {}", truncate(&text)));
        }
        Ok(())
    }
}

/// The recall request body: caller options first, then the tag filter, then
/// the query itself, which nothing in the options may replace.
pub(crate) fn recall_body(settings: &Settings, query: &str, now: &str) -> Map<String, Value> {
    let mut body = settings.recall_options.clone();
    body.entry("query_timestamp".to_string())
        .or_insert_with(|| json!(now));
    if !settings.recall_tags.is_empty() {
        body.insert("tags".to_string(), json!(settings.recall_tags));
        body.insert("tags_match".to_string(), json!(settings.recall_tags_match));
    }
    body.insert("query".to_string(), json!(query));
    body
}

pub(crate) fn parse_recall_results(value: &Value) -> Vec<String> {
    let Some(results) = value.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };
    results
        .iter()
        .filter_map(|item| {
            let text = item.get("text").and_then(Value::as_str)?.trim();
            if text.is_empty() {
                return None;
            }
            match item
                .get("proof_count")
                .and_then(Value::as_u64)
                .filter(|count| *count > 0)
            {
                Some(count) => Some(format!("{text} (sources: {count})")),
                None => Some(text.to_string()),
            }
        })
        .collect()
}

pub(crate) fn session_append_body(
    document: &Document,
    messages: &[MemoryMessage],
    turn_end: bool,
) -> Value {
    let messages: Vec<Value> = messages
        .iter()
        .map(|message| {
            let mut item = json!({
                "id": message.id,
                "role": message.role,
                "content": message.content,
            });
            if let Some(timestamp) = &message.timestamp {
                item["timestamp"] = json!(timestamp);
            }
            item
        })
        .collect();
    let mut session = json!({
        "document_id": document.id,
        "document": true,
        "thoughts": false,
        "tags": document.tags,
        "metadata": document.metadata,
    });
    if let Some(context) = &document.context {
        session["context"] = json!(context);
    }
    json!({
        "messages": messages,
        "turn_end": turn_end,
        "acked_thought": 0,
        "session": session,
    })
}

/// The conversation as JSON lines, the shape Hindsight saves sessions in.
pub(crate) fn transcript_jsonl(messages: &[MemoryMessage]) -> String {
    messages
        .iter()
        .map(|message| {
            let mut line = json!({
                "role": message.role,
                "content": message.content,
            });
            if let Some(timestamp) = &message.timestamp {
                line["timestamp"] = json!(timestamp);
            }
            line.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A stable operation id for one write-back batch, so a retried retain is
/// answered by the original operation instead of storing the batch twice.
pub(crate) fn operation_id(session_id: &str, first_message_id: &str) -> String {
    let digest = Sha256::digest(format!("zerostack:{session_id}:{first_message_id}"));
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}
