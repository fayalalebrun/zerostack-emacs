//! Hindsight long-term memory, shared with the other coding agents.
//!
//! The integration speaks the Hindsight HTTP API directly and reads the one
//! configuration file every coding agent on the machine uses
//! (`~/.hindsight/coding-agent.json`). zerostack has no memory settings of
//! its own:
//!
//! - the bank is derived from the repository, so every agent shares it;
//! - the first prompt of a session gets one synthesized `reflect` memory
//!   injected as a versioned context section (a compaction counts as a new
//!   session start);
//! - the conversation is written back when a turn ends, through the sessions
//!   API when the server has it, so the next session remembers it;
//! - a server without the sessions API gets one retain per turn.
//!
//! `btw` chats, `task` subagents and `--no-session` runs are left alone.

pub mod bank;
pub mod client;
pub mod config;
pub mod inject;
pub mod timing;

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::agent::world_state::Section;
pub use config::{AutoInject, Settings};

/// The most pending write-back messages kept before the oldest are dropped.
const MAX_PENDING_MESSAGES: usize = 200;

/// How many failed injections end a session's attempts.
const MAX_FAILED_ATTEMPTS: u32 = 2;
/// How many queries that matched nothing run before a session stops asking.
const MAX_EMPTY_ATTEMPTS: u32 = 5;

/// One message captured for session write-back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryMessage {
    /// Stable per-session message id; the server keeps the first message
    /// with a given id, so a retried append stores nothing twice.
    pub id: String,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// Per-session memory state, stored on the session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryState {
    /// Body of the `<hindsight_memory>` section last applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// The first injection is settled: a body arrived or the attempts ran out.
    #[serde(default)]
    pub attempted: bool,
    #[serde(default)]
    pub attempts: u32,
    /// Turns since the section was last refreshed.
    #[serde(default)]
    pub since_inject: u32,
    /// Messages waiting for a successful write-back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<MemoryMessage>,
    #[serde(default)]
    pub next_id: u64,
    /// The server answered `404`/`405` on a session append.
    #[serde(default)]
    pub sessions_unsupported: bool,
    /// Hindsight operations the transcript shows, in the order they ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub traces: Vec<MemoryTrace>,
}

/// One Hindsight operation as the transcript shows it: a tool-style row whose
/// details are the exact text that went over the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTrace {
    /// The message the row is drawn before; `messages.len()` draws it at the end.
    pub message_index: usize,
    /// What the row says after the operation name, e.g. `reflect → 3.4 KB in context`.
    pub summary: String,
    /// How long the request took.
    pub ms: u64,
    /// The detail file the row opens.
    pub artifact: TraceArtifact,
}

/// Where a trace's detail text lives. It is written under the data directory,
/// not the daemon's runtime directory, so a session read back later still
/// opens it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceArtifact {
    pub path: String,
    pub bytes: usize,
    pub preview: String,
}

/// What one fetch produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
    /// Memory text, already framed for injection.
    Body(String),
    /// The source ran and matched nothing.
    Empty,
    /// The request failed (unreachable, timed out, rejected).
    Failed(String),
}

impl MemoryState {
    /// Capture one message for the write-back. Empty content is ignored.
    pub fn record(&mut self, role: &str, content: &str) {
        if content.trim().is_empty() {
            return;
        }
        self.next_id = self.next_id.saturating_add(1);
        self.pending.push(MemoryMessage {
            id: format!("zs-{}", self.next_id),
            role: role.to_string(),
            content: content.to_string(),
            timestamp: Some(chrono::Utc::now().to_rfc3339()),
        });
        if self.pending.len() > MAX_PENDING_MESSAGES {
            let drop = self.pending.len() - MAX_PENDING_MESSAGES;
            self.pending.drain(..drop);
        }
    }

    /// Compaction re-asks memory for the new context.
    pub fn on_compaction(&mut self) {
        self.body = None;
        self.attempted = false;
        self.attempts = 0;
        self.since_inject = 0;
    }

    /// Keep the traces whose row still has a message to sit before, and move
    /// the rest to where compaction put their message.
    pub fn reindex(&mut self, first_kept_index: usize) {
        self.traces.retain_mut(|trace| {
            if trace.message_index < first_kept_index {
                false
            } else {
                trace.message_index = trace.message_index - first_kept_index + 1;
                true
            }
        });
    }

    /// Drop the messages a successful write-back delivered.
    pub fn clear_delivered(&mut self, delivered: &[String]) {
        self.pending
            .retain(|message| !delivered.iter().any(|id| id == &message.id));
    }
}

/// Which source runs for this prompt, advancing the refresh cadence.
pub fn take_turn(
    state: &mut MemoryState,
    mode: AutoInject,
    every_turns: u32,
) -> Option<AutoInject> {
    if mode == AutoInject::None {
        state.attempted = true;
        return None;
    }
    let due = if !state.attempted {
        true
    } else {
        every_turns > 0 && state.since_inject >= every_turns
    };
    if due {
        return Some(mode);
    }
    state.since_inject = state.since_inject.saturating_add(1);
    None
}

/// Record a fetch outcome and return the body the section should carry now.
pub fn record_fetch(
    state: &mut MemoryState,
    source: AutoInject,
    outcome: FetchOutcome,
) -> Option<String> {
    state.since_inject = 0;
    match outcome {
        FetchOutcome::Body(body) => {
            state.body = Some(body.clone());
            state.attempted = true;
            state.attempts = 0;
            Some(body)
        }
        FetchOutcome::Empty => {
            if source == AutoInject::Reflect {
                // A successful synthesis that found nothing is an answer.
                state.attempted = true;
                state.attempts = 0;
            } else {
                state.attempts = state.attempts.saturating_add(1);
                if state.attempts >= MAX_EMPTY_ATTEMPTS {
                    state.attempted = true;
                }
            }
            state.body.clone()
        }
        FetchOutcome::Failed(_) => {
            state.attempts = state.attempts.saturating_add(1);
            if state.attempts >= MAX_FAILED_ATTEMPTS {
                state.attempted = true;
            }
            state.body.clone()
        }
    }
}

/// Why memory will not run in a directory whose shared config exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    Disabled,
    InvalidConfig(String),
    CloudTokenMissing,
    NotOptedIn,
    RequiresGitRepo,
    GitProbeFailed(String),
    NoBank,
    NothingEnabled,
}

impl Unavailable {
    /// One visible line telling the user why configured memory is not in use.
    pub fn notice(&self) -> String {
        match self {
            Self::Disabled => "Hindsight memory is configured but off: `disabled` is set in the shared Hindsight config; continuing without memory.".to_string(),
            Self::InvalidConfig(detail) => {
                format!("Hindsight memory config ignored: {detail}; continuing without memory.")
            }
            Self::CloudTokenMissing => "Hindsight memory is configured for Hindsight Cloud without an apiToken; continuing without memory. Set apiToken (or HINDSIGHT_API_TOKEN) or point apiUrl at a server in ~/.hindsight/coding-agent.json.".to_string(),
            Self::NotOptedIn => "Hindsight memory is configured but this directory is not opted in (`optInOnly`/`optInPaths`); continuing without memory.".to_string(),
            Self::RequiresGitRepo => "Hindsight memory is configured with `requireGitRepo` and this directory is not a git repository; continuing without memory.".to_string(),
            Self::GitProbeFailed(reason) => {
                format!("Hindsight memory is configured but the git probe failed ({reason}); continuing without memory.")
            }
            Self::NoBank => "Hindsight memory is configured but no bank id could be derived for this directory; continuing without memory.".to_string(),
            Self::NothingEnabled => "Hindsight memory is configured but both `autoInject` and `retainSessions` are off; continuing without memory.".to_string(),
        }
    }
}

/// Whether memory can run for a directory, and if not, whether the user
/// should hear about it.
#[derive(Debug)]
pub enum Availability {
    Active(Memory),
    /// No shared config exists: memory was never set up, stay silent.
    NotConfigured,
    /// A shared config exists but memory will not run here.
    Unavailable(Unavailable),
}

/// A visible one-line notice for a failed memory request.
pub fn failure_notice(error: &str) -> String {
    let error: String = error.chars().take(160).collect();
    format!(
        "Hindsight memory is configured but a request failed ({error}); continuing without memory."
    )
}

enum NotActive {
    NotConfigured,
    Unavailable(Unavailable),
}

fn unavailable(reason: Unavailable) -> NotActive {
    NotActive::Unavailable(reason)
}

struct Resolved {
    settings: Settings,
    bank: String,
    project: bank::Project,
}

fn resolve(cwd: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<Resolved, NotActive> {
    let doc = match config::load_document(env) {
        config::Document::Parsed(value) => value,
        config::Document::Invalid(detail) => {
            return Err(unavailable(Unavailable::InvalidConfig(detail)));
        }
        config::Document::Missing => {
            if !config::env_configured(env) {
                return Err(NotActive::NotConfigured);
            }
            serde_json::Value::Object(Default::default())
        }
    };
    let base_value = config::base_value(&doc, env);
    let base = config::parse(&base_value);
    if base.disabled {
        return Err(unavailable(Unavailable::Disabled));
    }
    let home = config::home_dir(env);
    let cwd_path = config::normalize(Path::new(cwd));
    let probe = bank::probe(&cwd_path);
    let mapped = bank::map_lookup(&base, &cwd_path, &home, &probe).is_some();
    if !bank::opted_in(&base, &cwd_path, &home, &probe, mapped) {
        return Err(unavailable(Unavailable::NotOptedIn));
    }
    if !bank::meets_git_requirement(&base, &probe, mapped) {
        return Err(unavailable(Unavailable::RequiresGitRepo));
    }
    let resolution = match bank::resolve_bank(&base, &cwd_path, &home, &probe, env) {
        Ok(resolution) => resolution,
        Err(()) => {
            return Err(unavailable(match &probe {
                bank::GitProbe::Failed(reason) => Unavailable::GitProbeFailed(reason.clone()),
                _ => Unavailable::NoBank,
            }));
        }
    };

    // After the bank is resolved: `paths.<prefix>` then `banks.<bank id>`.
    let mut value = base_value;
    let dirs = bank::lookup_dirs(&cwd_path, &probe, base.resolve_worktrees);
    if let Some(section) = config::path_section(&doc, &dirs, &home) {
        config::merge_layer(&mut value, &section, env);
    }
    if let Some(section) = config::bank_section(&doc, &resolution.bank) {
        config::merge_layer(&mut value, &section, env);
    }
    let settings = config::parse(&value);
    if settings.disabled {
        return Err(unavailable(Unavailable::Disabled));
    }
    // Hindsight Cloud refuses every request without a key; stay off instead.
    if settings.api_token.is_none() && settings.api_url == config::CLOUD_URL {
        return Err(unavailable(Unavailable::CloudTokenMissing));
    }
    if settings.auto_inject == AutoInject::None && !settings.retain_sessions {
        return Err(unavailable(Unavailable::NothingEnabled));
    }
    Ok(Resolved {
        settings,
        bank: resolution.bank,
        project: resolution.project,
    })
}

fn build_memory(
    mut resolved: Resolved,
    env: &dyn Fn(&str) -> Option<String>,
    http: Option<reqwest::Client>,
) -> Memory {
    let channel = env("HINDSIGHT_CHANNEL_ID")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "default".to_string());
    let user = env("HINDSIGHT_USER_ID")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "anonymous".to_string());
    if !resolved.settings.recall_tags.is_empty() {
        resolved.settings.recall_tags = bank::resolve_placeholder_tags(
            &resolved.settings.recall_tags,
            &resolved.project,
            &resolved.bank,
            "",
            &channel,
            &user,
        );
    }
    let client = match http {
        Some(http) => client::Client::with_http(&resolved.settings, &resolved.bank, http),
        None => client::Client::new(&resolved.settings, &resolved.bank),
    };
    Memory {
        settings: resolved.settings,
        bank: resolved.bank,
        project: resolved.project,
        channel,
        user,
        client,
    }
}

/// A resolved Hindsight client for one session's working directory.
#[derive(Debug)]
pub struct Memory {
    pub settings: Settings,
    pub bank: String,
    project: bank::Project,
    channel: String,
    user: String,
    client: client::Client,
}

impl Memory {
    /// Resolve and say why when a configured memory cannot be used.
    pub fn availability(cwd: &str) -> Availability {
        Self::availability_with(cwd, &|name| std::env::var(name).ok())
    }

    pub(crate) fn availability_with(
        cwd: &str,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Availability {
        match resolve(cwd, env) {
            Ok(resolved) => Availability::Active(build_memory(resolved, env, None)),
            Err(NotActive::NotConfigured) => Availability::NotConfigured,
            Err(NotActive::Unavailable(reason)) => Availability::Unavailable(reason),
        }
    }

    #[cfg(test)]
    pub fn resolve_with(cwd: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<Self> {
        Self::resolve_with_http(cwd, env, None)
    }

    /// Resolve with an explicit HTTP client (tests use a no-proxy client).
    #[cfg(test)]
    pub(crate) fn resolve_with_http(
        cwd: &str,
        env: &dyn Fn(&str) -> Option<String>,
        http: Option<reqwest::Client>,
    ) -> Option<Self> {
        let resolved = resolve(cwd, env).ok()?;
        Some(build_memory(resolved, env, http))
    }

    pub(crate) fn client(&self) -> &client::Client {
        &self.client
    }

    /// The document this session's conversation is filed under, matching the
    /// coding-agents plugin's convention.
    pub(crate) fn document(&self, session_id: &str) -> client::Document {
        let id = format!("conversation:{session_id}");
        let mut tags = bank::resolve_tags(
            &self.settings.retain_tags,
            &self.project,
            &self.bank,
            session_id,
            &self.channel,
            &self.user,
        );
        for builtin in ["source:chat", "harness:zerostack"] {
            if !tags.iter().any(|tag| tag == builtin) {
                tags.push(builtin.to_string());
            }
        }
        let mut metadata = std::collections::BTreeMap::new();
        metadata.insert("source".to_string(), "chat".to_string());
        metadata.insert("session_id".to_string(), session_id.to_string());
        metadata.insert("ref_id".to_string(), id.clone());
        metadata.insert("harness".to_string(), "zerostack".to_string());
        client::Document {
            id,
            tags,
            metadata,
            context: self.settings.retain_context.clone(),
        }
    }
}

/// Fetch memories for one prompt: the outcome the session records, plus what
/// the transcript can show about the call.
pub async fn fetch(memory: &Memory, prompt: &str, source: AutoInject) -> inject::Fetched {
    inject::fetch(memory, prompt, source).await
}

/// The context section for a memory body.
pub fn section(body: String) -> Section {
    inject::section(body)
}

/// What a write-back delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    pub delivered: Vec<String>,
    pub sessions_unsupported: bool,
}

/// Write one turn's messages back to the bank: the sessions API when the
/// server has it, otherwise one retain of the batch.
pub async fn writeback(
    memory: &Memory,
    session_id: &str,
    pending: &[MemoryMessage],
    sessions_unsupported: bool,
) -> Result<WriteOutcome, String> {
    if pending.is_empty() {
        return Ok(WriteOutcome {
            delivered: Vec::new(),
            sessions_unsupported,
        });
    }
    let document = memory.document(session_id);
    let delivered: Vec<String> = pending.iter().map(|message| message.id.clone()).collect();
    let mut unsupported = sessions_unsupported;
    if memory.settings.sessions_api && !unsupported {
        let turn_end = pending
            .last()
            .is_some_and(|message| message.role == "assistant");
        match memory
            .client()
            .append_session(
                session_id,
                &document,
                pending,
                turn_end,
                client::WRITEBACK_TIMEOUT_MS,
            )
            .await?
        {
            client::AppendOutcome::Ok => {
                return Ok(WriteOutcome {
                    delivered,
                    sessions_unsupported: unsupported,
                });
            }
            client::AppendOutcome::Unsupported => unsupported = true,
        }
    }
    memory
        .client()
        .retain(session_id, &document, pending, client::WRITEBACK_TIMEOUT_MS)
        .await?;
    Ok(WriteOutcome {
        delivered,
        sessions_unsupported: unsupported,
    })
}
