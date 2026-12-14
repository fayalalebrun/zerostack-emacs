pub(crate) mod audio;
pub mod chat_history;
pub mod fork;
pub mod storage;
pub mod timing;

use std::path::{Path, PathBuf};

use compact_str::CompactString;
use rig::completion::message::{AssistantContent, Reasoning, Text};
use serde::{Deserialize, Serialize};

use crate::agent::tools::goal::GoalState;
use uuid::Uuid;

pub const TOOL_RESULT_SAVE_THRESHOLD: usize = 12_000;
pub const TOOL_RESULT_HEAD_CHARS: usize = 2_000;
pub const TOOL_RESULT_TAIL_CHARS: usize = 8_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
    System,
    ToolCall,
    ToolResult,
    SubagentToolCall,
}

/// What an attachment costs the model. The provider bills images and audio far
/// above their byte size, so each kind carries its own token estimate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    Audio,
    Document,
    #[default]
    Other,
}

impl AttachmentKind {
    pub fn of_mime(mime: &str) -> Self {
        if mime.starts_with("image/") {
            Self::Image
        } else if mime.starts_with("audio/") {
            Self::Audio
        } else if mime.starts_with("text/")
            || mime.contains("json")
            || mime.contains("pdf")
            || mime.contains("xml")
            || mime.contains("csv")
        {
            Self::Document
        } else {
            Self::Other
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAttachment {
    pub filename: CompactString,
    pub stored_name: CompactString,
    pub mime: CompactString,
    pub size_bytes: u64,
    /// Media class, so compaction and accounting treat it precisely.
    #[serde(default)]
    pub kind: AttachmentKind,
    /// Tokens this attachment adds to every request that carries it.
    #[serde(default)]
    pub token_estimate: u64,
    /// Measured audio duration, when the container exposes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audio_evicted: bool,
}
impl SessionAttachment {
    /// Build an attachment record with its model cost already resolved.
    ///
    /// `data` is the payload being stored, so audio duration and image size are
    /// measured once instead of being guessed at every request.
    pub fn new(
        filename: impl Into<CompactString>,
        stored_name: impl Into<CompactString>,
        mime: impl Into<CompactString>,
        data: &[u8],
        image_size: Option<(u32, u32)>,
    ) -> Self {
        use crate::extras::truncate::{
            estimate_audio_tokens, estimate_document_tokens, estimate_image_tokens, wav_duration_ms,
        };
        let mime = mime.into();
        let kind = AttachmentKind::of_mime(&mime);
        let duration_ms = if kind == AttachmentKind::Audio {
            wav_duration_ms(data)
        } else {
            None
        };
        let token_estimate = match kind {
            AttachmentKind::Image => match image_size {
                Some((width, height)) => estimate_image_tokens(width, height),
                None => estimate_document_tokens(data.len()),
            },
            AttachmentKind::Audio => estimate_audio_tokens(duration_ms, data.len()),
            AttachmentKind::Document | AttachmentKind::Other => {
                estimate_document_tokens(data.len())
            }
        };
        Self {
            filename: filename.into(),
            stored_name: stored_name.into(),
            mime,
            size_bytes: data.len() as u64,
            kind,
            token_estimate,
            audio_evicted: false,
            duration_ms,
        }
    }

    /// Rebuild a record from stored metadata when the payload is not at hand.
    pub fn from_stored(
        filename: impl Into<CompactString>,
        stored_name: impl Into<CompactString>,
        mime: impl Into<CompactString>,
        size_bytes: u64,
    ) -> Self {
        use crate::extras::truncate::{estimate_audio_tokens, estimate_document_tokens};
        let mime = mime.into();
        let kind = AttachmentKind::of_mime(&mime);
        let token_estimate = match kind {
            AttachmentKind::Audio => estimate_audio_tokens(None, size_bytes as usize),
            AttachmentKind::Image | AttachmentKind::Document | AttachmentKind::Other => {
                estimate_document_tokens(size_bytes as usize)
            }
        };
        Self {
            filename: filename.into(),
            stored_name: stored_name.into(),
            mime,
            size_bytes,
            kind,
            token_estimate,
            audio_evicted: false,
            duration_ms: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMessage {
    pub role: MessageRole,
    pub content: CompactString,
    pub estimated_tokens: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<SessionAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_reasoning: Vec<ProviderReasoning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_usage: Option<SessionTokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<SessionToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<SessionToolResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionToolCall {
    pub id: CompactString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<CompactString>,
    pub name: CompactString,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCallPurpose {
    #[default]
    Agent,
    Compaction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionProviderCall {
    pub message_index: usize,
    pub call_index: usize,
    pub provider: CompactString,
    pub model: CompactString,
    #[serde(default)]
    pub purpose: ProviderCallPurpose,
    pub usage: SessionTokenUsage,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolResultStatus {
    Complete,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionToolResult {
    pub id: CompactString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolResultStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<CompactString>,
    pub name: CompactString,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<SessionAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loaded_context: Vec<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_path: Option<CompactString>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub duration_ms: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
}

impl SessionTokenUsage {
    pub fn context_tokens(self) -> u64 {
        if self.total_tokens > 0 {
            return self.total_tokens;
        }
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cached_input_tokens)
            .saturating_add(self.cache_creation_input_tokens)
    }
}

impl From<crate::event::TokenUsage> for SessionTokenUsage {
    fn from(usage: crate::event::TokenUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
            cached_input_tokens: usage.cached_input_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            reasoning_tokens: usage.reasoning_tokens,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "content", rename_all = "snake_case")]
pub enum ProviderReasoningContent {
    Text {
        text: String,
        signature: Option<String>,
    },
    Summary(String),
    Encrypted(String),
    Redacted(String),
    Native(serde_json::Value),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderReasoning {
    pub id: String,
    pub content: Vec<ProviderReasoningContent>,
}

impl ProviderReasoning {
    pub fn from_message(message: &rig::message::AssistantMessage) -> Self {
        Self {
            id: String::new(),
            content: vec![ProviderReasoningContent::Native(
                serde_json::json!({"message":message}),
            )],
        }
    }

    pub fn native_message(&self) -> Option<rig::message::AssistantMessage> {
        self.content.iter().find_map(|item| match item {
            ProviderReasoningContent::Native(value) => {
                serde_json::from_value(value.get("message")?.clone()).ok()
            }
            _ => None,
        })
    }

    pub fn display_text(&self) -> String {
        let mut text = Vec::new();
        for item in &self.content {
            match item {
                ProviderReasoningContent::Text { text: item, .. }
                | ProviderReasoningContent::Summary(item) => {
                    if !item.is_empty() {
                        text.push(item.clone());
                    }
                }
                ProviderReasoningContent::Native(value) => {
                    if let Ok(reasoning) =
                        serde_json::from_value::<Reasoning>(value["reasoning"].clone())
                        && !reasoning.text.is_empty()
                    {
                        text.push(reasoning.text);
                    } else if let Ok(message) = serde_json::from_value::<
                        rig::message::AssistantMessage,
                    >(value["message"].clone())
                    {
                        text.extend(message.content.into_iter().filter_map(|content| {
                            if let AssistantContent::Reasoning(reasoning) = content
                                && !reasoning.text.is_empty()
                            {
                                Some(reasoning.text)
                            } else {
                                None
                            }
                        }));
                    }
                }
                ProviderReasoningContent::Encrypted(_) | ProviderReasoningContent::Redacted(_) => {}
            }
        }
        text.join("\n")
    }

    pub fn from_rig(reasoning: &Reasoning) -> Option<Self> {
        if reasoning.text.is_empty() && reasoning.native.is_none() && !reasoning.redacted {
            return None;
        }
        Some(Self {
            id: reasoning
                .native
                .as_ref()
                .and_then(|n| n.item.get("id"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            content: vec![ProviderReasoningContent::Native(
                serde_json::json!({"reasoning": reasoning}),
            )],
        })
    }

    fn to_rig(&self) -> Reasoning {
        for item in &self.content {
            if let ProviderReasoningContent::Native(value) = item
                && let Ok(reasoning) = serde_json::from_value(value["reasoning"].clone())
            {
                return reasoning;
            }
        }
        let mut reasoning = Reasoning::new(
            self.content
                .iter()
                .filter_map(|item| match item {
                    ProviderReasoningContent::Text { text, .. }
                    | ProviderReasoningContent::Summary(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let item = if let Some(data) = self.content.iter().find_map(|c| match c {
            ProviderReasoningContent::Encrypted(data) => Some(data),
            _ => None,
        }) {
            Some(
                serde_json::json!({"type":"reasoning", "id":self.id, "summary":[], "encrypted_content":data}),
            )
        } else if let Some(signature) = self.content.iter().find_map(|c| match c {
            ProviderReasoningContent::Text {
                signature: Some(signature),
                ..
            } => Some(signature),
            _ => None,
        }) {
            Some(
                serde_json::json!({"type":"thinking", "thinking":reasoning.text, "signature":signature}),
            )
        } else if let Some(data) = self.content.iter().find_map(|c| match c {
            ProviderReasoningContent::Redacted(data) => Some(data),
            _ => None,
        }) {
            reasoning.redacted = true;
            Some(serde_json::json!({"type":"redacted_thinking", "data":data}))
        } else {
            None
        };
        if let Some(item) = item {
            // `blob_slot` names where the item keeps the provider-opaque blob
            // only that provider can read (a thinking signature, redacted data,
            // or an encrypted reasoning payload). rig fills it from the wire's
            // replay target when it decodes a live stream; a session rebuilt
            // from legacy text/signature fields must name it here, or replay
            // drops the blob and the provider refuses the turn.
            let blob_slot: Option<std::borrow::Cow<'static, str>> =
                match item.get("type").and_then(serde_json::Value::as_str) {
                    Some("thinking") => Some("/signature".into()),
                    Some("redacted_thinking") => Some("/data".into()),
                    Some("reasoning") => Some("/encrypted_content".into()),
                    _ => None,
                };
            reasoning.native = Some(rig::message::Native {
                item,
                fingerprint: rig::message::Fingerprint::of(&reasoning),
                // Built here from a stored transcript, not edited from a
                // provider projection, so there is neither a baseline nor a
                // detected edit.
                baseline: None,
                edited: false,
                blob_slot,
            });
        }
        reasoning
    }
}

pub fn assistant_message_with_reasoning(
    content: &str,
    reasoning: &[ProviderReasoning],
) -> rig::completion::Message {
    if let Some(mut message) = reasoning.iter().find_map(ProviderReasoning::native_message) {
        message
            .content
            .retain(|content| !matches!(content, AssistantContent::ToolCall(_)));
        return rig::completion::Message::Assistant(message);
    }
    if reasoning.is_empty() {
        return rig::completion::Message::assistant(content.to_string());
    }

    let mut items = reasoning
        .iter()
        .map(|item| AssistantContent::Reasoning(item.to_rig()))
        .collect::<Vec<_>>();
    if !content.is_empty() {
        items.push(AssistantContent::Text(Text::new(content.to_string())));
    }

    rig::completion::Message::Assistant(rig::message::AssistantMessage::new(items))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Compaction {
    pub summary: CompactString,
    pub first_kept_index: usize,
    pub summarized_count: usize,
    pub token_savings: u64,
    pub created_at: CompactString,
}

#[derive(Debug, Clone)]
pub struct RewindUndo {
    messages: Vec<SessionMessage>,
    provider_calls: Vec<SessionProviderCall>,
    total_estimated_tokens: u64,
    calibrated_tokens: u64,
    calibrated_msg_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionAllowEntry {
    pub tool: CompactString,
    pub pattern: CompactString,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: CompactString,
    pub name: CompactString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_source: Option<fork::ForkSource>,
    pub messages: Vec<SessionMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_calls: Vec<SessionProviderCall>,
    pub compactions: Vec<Compaction>,
    #[serde(skip)]
    pub rewind_undo: Option<RewindUndo>,
    /// Retain the TUI turn clock across compaction and audio retries only.
    #[serde(skip)]
    pub persistent_turn: Option<crate::agent::persistent::Turn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalState>,
    pub created_at: CompactString,
    pub updated_at: CompactString,
    #[serde(default)]
    pub total_input_tokens: u64,
    #[serde(default)]
    pub total_cached_input_tokens: u64,
    #[serde(default)]
    pub total_output_tokens: u64,
    #[serde(default)]
    pub total_reasoning_tokens: u64,
    pub total_cost: f64,
    pub total_estimated_tokens: u64,
    #[serde(default)]
    pub calibrated_tokens: u64,
    #[serde(default)]
    pub calibrated_msg_count: usize,
    #[serde(default)]
    pub input_token_cost: f64,
    #[serde(default)]
    pub output_token_cost: f64,
    pub context_window: u64,
    pub model: CompactString,
    pub provider: CompactString,
    pub working_dir: CompactString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_access: Option<CompactString>,
    #[serde(default)]
    pub permission_allowlist: Vec<PermissionAllowEntry>,
    #[cfg(feature = "multimodal")]
    #[serde(skip)]
    pub pending_media: Vec<crate::extras::multimodal::MediaAttachment>,
    /// Display preference (set from config at startup, not persisted): show the
    /// session cost in the status bar even when it is $0.0000.
    #[serde(skip)]
    pub show_cost_always: bool,
    /// Current git branch of `working_dir`, for the status bar. Refreshed at
    /// runtime, not persisted.
    #[serde(skip)]
    pub git_branch: Option<CompactString>,
    /// Working-tree change counts and upstream sync, for the status bar.
    /// Computed only when the statusline uses a git change/status item. Not persisted.
    #[serde(skip)]
    pub git_status: Option<GitStatus>,
    /// Whether reasoning/thinking is enabled for this session.
    #[serde(default = "default_true")]
    pub reasoning_enabled: bool,
    #[cfg(feature = "subagents")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents_enabled: Option<bool>,
    /// Fingerprints of the context sections the model has already been given.
    /// Ids map to content hashes; see `agent::world_state`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub world_state: std::collections::BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<CompactString>,
    /// Requested Codex processing tier. Other providers ignore this preference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<crate::config::ServiceTier>,
    /// Estimated tokens for the fixed request overhead that never lives in
    /// `messages` — system prompt, tool-use preamble, context files, memory.
    /// Used only before the first real calibration (see
    /// [`effective_context_tokens`](Self::effective_context_tokens)); once the
    /// provider reports real usage, the calibration anchor already includes this
    /// overhead, so it must not be added again. Recomputed at runtime, not
    /// persisted.
    #[serde(skip)]
    pub overhead_tokens: u64,
}

/// Working-tree summary parsed from `git status --porcelain=v2 --branch`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    pub staged: u32,
    pub modified: u32,
    pub deleted: u32,
    pub untracked: u32,
    pub ahead: u32,
    pub behind: u32,
}

impl GitStatus {
    pub fn is_dirty(&self) -> bool {
        self.staged + self.modified + self.deleted + self.untracked > 0
    }
}

fn encode_url(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

impl Session {
    /// Apply startup precedence once. Later interactive changes override the CLI.
    pub fn initialize_service_tier(&mut self, cli: &crate::cli::Cli, cfg: &crate::config::Config) {
        self.service_tier = if cli.subagent_parent_session.is_some() {
            Some(crate::config::ServiceTier::Standard)
        } else {
            cli.service_tier.or(self.service_tier).or(cfg.service_tier)
        };
    }

    pub fn fast_mode_available(&self) -> bool {
        matches!(self.provider.as_str(), "codex" | "openai-codex")
    }

    /// This reports the requested mode, not a tier confirmed by the backend.
    pub fn fast_mode_requested(&self, cfg: &crate::config::Config) -> bool {
        use crate::config::ServiceTier;
        match self.service_tier.or(cfg.service_tier) {
            Some(tier) => tier == ServiceTier::Fast,
            None => crate::config::resolve_extra_body(cfg, &self.model)
                .and_then(|body| {
                    body.get("service_tier")
                        .and_then(|tier| tier.as_str())
                        .map(str::to_owned)
                })
                .is_some_and(|tier| matches!(tier.as_str(), "priority" | "fast")),
        }
    }

    /// Return true for a setting change, or false for a read-only status query.
    pub fn update_fast_mode(
        &mut self,
        action: &str,
        cfg: &crate::config::Config,
    ) -> anyhow::Result<bool> {
        use crate::config::ServiceTier;
        anyhow::ensure!(
            self.fast_mode_available(),
            "Fast mode is only available with the Codex subscription provider"
        );
        let enabled = match action {
            "status" => return Ok(false),
            "on" => true,
            "off" => false,
            "toggle" => !self.fast_mode_requested(cfg),
            _ => anyhow::bail!("usage: /fast [on|off|status]"),
        };
        self.service_tier = Some(if enabled {
            ServiceTier::Fast
        } else {
            ServiceTier::Standard
        });
        Ok(true)
    }

    pub fn fast_mode_message(&self, cfg: &crate::config::Config) -> &'static str {
        if self.fast_mode_requested(cfg) {
            "Fast mode: on (requested; higher subscription credit use)"
        } else {
            "Fast mode: off"
        }
    }

    pub fn estimate_tokens(text: &str) -> u64 {
        let mut wide: u64 = 0;
        let mut narrow: u64 = 0;
        for ch in text.chars() {
            if Self::is_wide_char(ch) {
                wide += 1;
            } else {
                narrow += 1;
            }
        }
        // wide * 0.9 + narrow / 4, min 1
        ((wide * 9 / 10) + narrow / 4).max(1)
    }

    fn is_wide_char(ch: char) -> bool {
        matches!(ch as u32,
            0x1100..=0x11FF |   // Hangul Jamo
            0x2E80..=0x9FFF |   // CJK radicals/Kangxi/punctuation/kana/Unified+ExtA
            0xA000..=0xA4CF |   // Yi
            0xAC00..=0xD7A3 |   // Hangul Syllables
            0xF900..=0xFAFF |   // CJK Compatibility Ideographs
            0xFF00..=0xFFEF |   // Halfwidth/Fullwidth Forms
            0x20000..=0x3FFFF   // Supplementary Ideographic Plane (Ext B–F)
        )
    }

    pub fn new(provider: &str, model: &str, context_window: u64) -> Self {
        Self::with_name(provider, model, context_window, "")
    }

    /// New session carrying a user-visible name. The name is a label only: it
    /// is stored in the session file, shown in listings, and accepted as a
    /// `--session`/`/sessions` selector, but identity stays the UUID.
    pub fn with_name(provider: &str, model: &str, context_window: u64, name: &str) -> Self {
        let now = CompactString::new(chrono::Utc::now().to_rfc3339());
        Session {
            id: CompactString::new(Uuid::new_v4().to_string()),
            name: CompactString::new(name),
            fork_source: None,
            messages: Vec::new(),
            provider_calls: Vec::new(),
            compactions: Vec::new(),
            rewind_undo: None,
            persistent_turn: None,
            goal: None,
            created_at: now.clone(),
            updated_at: now,
            total_input_tokens: 0,
            total_cached_input_tokens: 0,
            total_output_tokens: 0,
            total_reasoning_tokens: 0,
            total_cost: 0.0,
            total_estimated_tokens: 0,
            calibrated_tokens: 0,
            calibrated_msg_count: 0,
            input_token_cost: 0.0,
            output_token_cost: 0.0,
            context_window,
            model: CompactString::new(model),
            provider: CompactString::new(provider),
            working_dir: std::env::current_dir()
                .map(|p| CompactString::new(p.to_string_lossy()))
                .unwrap_or_default(),
            parent_session_id: None,
            subagent_access: None,
            permission_allowlist: Vec::new(),
            #[cfg(feature = "multimodal")]
            pending_media: Vec::new(),
            show_cost_always: false,
            git_branch: None,
            git_status: None,
            reasoning_enabled: true,
            #[cfg(feature = "subagents")]
            subagents_enabled: None,
            world_state: std::collections::BTreeMap::new(),
            reasoning_effort: None,
            service_tier: None,
            overhead_tokens: 0,
        }
    }

    #[cfg(feature = "subagents")]
    pub fn resolve_subagents_enabled(&self, _cfg: &crate::config::Config) -> bool {
        self.subagents_enabled.unwrap_or(true)
    }

    /// Read the current git branch for `dir`, or `None` outside a repo / on a
    /// detached HEAD (then a short commit hash is returned instead). Reads
    /// `.git/HEAD` directly (cheap) rather than spawning git, and follows the
    /// `.git` file pointer used by worktrees and submodules.
    pub fn detect_git_branch(dir: &str) -> Option<CompactString> {
        use std::path::{Path, PathBuf};
        let dir_path = Path::new(dir);
        let dot_git = dir_path.join(".git");
        let gitdir = if dot_git.is_dir() {
            dot_git
        } else if dot_git.is_file() {
            let content = std::fs::read_to_string(&dot_git).ok()?;
            let rel = content.strip_prefix("gitdir:")?.trim();
            let p = PathBuf::from(rel);
            if p.is_absolute() { p } else { dir_path.join(p) }
        } else {
            return None;
        };
        let head = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
        let head = head.trim();
        if let Some(rest) = head.strip_prefix("ref:") {
            let r = rest.trim();
            Some(CompactString::new(
                r.strip_prefix("refs/heads/").unwrap_or(r),
            ))
        } else if !head.is_empty() {
            // Detached HEAD: show a short commit hash.
            Some(CompactString::new(&head[..head.len().min(8)]))
        } else {
            None
        }
    }

    /// Refresh [`git_branch`](Self::git_branch) from the current `working_dir`.
    pub fn refresh_git_branch(&mut self) {
        self.git_branch = Self::detect_git_branch(&self.working_dir);
    }

    /// Refresh [`git_status`](Self::git_status) by running `git status` in
    /// `working_dir`. Only call this when the statusline actually shows a git
    /// change/status item: it spawns a subprocess (throttled by the caller).
    pub fn refresh_git_status(&mut self) {
        self.git_status = Self::detect_git_status(&self.working_dir);
    }

    fn detect_git_status(dir: &str) -> Option<GitStatus> {
        let out = std::process::Command::new("git")
            .args(["status", "--porcelain=v2", "--branch"])
            .current_dir(dir)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(Self::parse_porcelain(&String::from_utf8_lossy(&out.stdout)))
    }

    /// Parse `git status --porcelain=v2 --branch` output into a [`GitStatus`].
    pub fn parse_porcelain(text: &str) -> GitStatus {
        let mut s = GitStatus::default();
        for line in text.lines() {
            if let Some(ab) = line.strip_prefix("# branch.ab ") {
                // Format: "+<ahead> -<behind>"
                for tok in ab.split_whitespace() {
                    if let Some(n) = tok.strip_prefix('+') {
                        s.ahead = n.parse().unwrap_or(0);
                    } else if let Some(n) = tok.strip_prefix('-') {
                        s.behind = n.parse().unwrap_or(0);
                    }
                }
            } else if let Some(rest) = line.strip_prefix("1 ").or_else(|| line.strip_prefix("2 ")) {
                // Changed/renamed entry. The XY field is the first token: index
                // status (staged) then worktree status.
                if let Some(xy) = rest.split_whitespace().next() {
                    let mut chars = xy.chars();
                    let x = chars.next().unwrap_or('.');
                    let y = chars.next().unwrap_or('.');
                    if x != '.' {
                        s.staged += 1;
                    }
                    match y {
                        'M' => s.modified += 1,
                        'D' => s.deleted += 1,
                        _ => {}
                    }
                }
            } else if line.starts_with("u ") {
                // Unmerged paths count as a working-tree modification.
                s.modified += 1;
            } else if line.starts_with("? ") {
                s.untracked += 1;
            }
        }
        s
    }

    pub fn add_message(&mut self, role: MessageRole, content: &str) {
        self.add_message_with_reasoning(role, content, Vec::new());
    }

    pub fn add_provider_call(
        &mut self,
        call_index: usize,
        usage: crate::event::TokenUsage,
        duration_ms: u64,
    ) {
        self.add_provider_call_with_purpose(
            call_index,
            usage,
            duration_ms,
            ProviderCallPurpose::Agent,
        );
    }

    pub fn add_compaction_provider_call(
        &mut self,
        call_index: usize,
        usage: crate::event::TokenUsage,
        duration_ms: u64,
    ) {
        self.add_provider_call_with_purpose(
            call_index,
            usage,
            duration_ms,
            ProviderCallPurpose::Compaction,
        );
    }

    fn add_provider_call_with_purpose(
        &mut self,
        call_index: usize,
        usage: crate::event::TokenUsage,
        duration_ms: u64,
        purpose: ProviderCallPurpose,
    ) {
        let message_index = self
            .messages
            .iter()
            .rposition(|message| message.role == MessageRole::User)
            .unwrap_or(0);
        // Publish the provider's real figures before they are moved into the
        // record, so `get_context_remaining` answers with billed tokens.
        self.sync_context_usage(Some(usage));
        self.provider_calls.push(SessionProviderCall {
            message_index,
            call_index,
            provider: self.provider.clone(),
            model: self.model.clone(),
            purpose,
            usage: usage.into(),
            duration_ms,
        });
        self.updated_at = CompactString::new(chrono::Utc::now().to_rfc3339());
    }

    /// Publish current context pressure for the `get_context_remaining` tool.
    /// `used` is the provider's reported figure when one is available; otherwise
    /// the local estimate, which excludes tool schemas but is the best guess.
    pub fn sync_context_usage(&self, used: Option<crate::event::TokenUsage>) {
        if self.context_window == 0 {
            crate::agent::tools::context_remaining::clear_context_usage();
            return;
        }
        let used = used
            .map(crate::session::SessionTokenUsage::from)
            .map(|usage| usage.context_tokens())
            .filter(|tokens| *tokens > 0)
            .unwrap_or_else(|| self.effective_context_tokens());
        crate::agent::tools::context_remaining::set_context_usage(
            crate::agent::tools::context_remaining::ContextUsage {
                window: self.context_window,
                used,
                reserve: 0,
            },
        );
    }

    pub fn add_message_with_reasoning(
        &mut self,
        role: MessageRole,
        content: &str,
        provider_reasoning: Vec<ProviderReasoning>,
    ) {
        self.add_message_with_reasoning_and_usage(role, content, provider_reasoning, None);
    }

    pub fn add_partial_assistant_output(
        &mut self,
        content: &str,
        provider_reasoning: Vec<ProviderReasoning>,
    ) -> bool {
        if content.is_empty() && provider_reasoning.is_empty() {
            return false;
        }

        self.add_message_with_reasoning(MessageRole::Assistant, content, provider_reasoning);
        true
    }

    pub fn add_message_with_reasoning_and_usage(
        &mut self,
        role: MessageRole,
        content: &str,
        provider_reasoning: Vec<ProviderReasoning>,
        provider_usage: Option<SessionTokenUsage>,
    ) {
        self.rewind_undo = None;
        let tokens = Self::estimate_tokens(content);
        self.messages.push(SessionMessage {
            role,
            content: CompactString::new(content),
            estimated_tokens: tokens,
            attachments: Vec::new(),
            provider_reasoning,
            provider_usage,
            tool_call: None,
            tool_result: None,
        });
        self.total_estimated_tokens = self.total_estimated_tokens.saturating_add(tokens);
        self.updated_at = CompactString::new(chrono::Utc::now().to_rfc3339());
    }

    #[allow(dead_code)]
    pub fn add_tool_call(&mut self, name: &str, args: &serde_json::Value) {
        let id = format!("session-tool-{}", self.messages.len());
        self.add_tool_call_structured(name, args, &id, None);
    }

    pub fn add_tool_call_structured(
        &mut self,
        name: &str,
        args: &serde_json::Value,
        id: &str,
        call_id: Option<&str>,
    ) {
        let content = crate::ui::utils::format_tool_call_summary(name, args);
        let tokens = Self::estimate_tokens(&content);
        self.messages.push(SessionMessage {
            role: MessageRole::ToolCall,
            content: CompactString::new(content),
            estimated_tokens: tokens,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: Some(SessionToolCall {
                id: CompactString::new(id),
                call_id: call_id.map(CompactString::new),
                name: CompactString::new(name),
                arguments: args.clone(),
            }),
            tool_result: None,
        });
        self.total_estimated_tokens = self.total_estimated_tokens.saturating_add(tokens);
        self.updated_at = CompactString::new(chrono::Utc::now().to_rfc3339());
    }

    #[allow(dead_code)]
    pub fn add_tool_result(&mut self, name: &str, output: &str) -> String {
        let (id, call_id) = self
            .messages
            .iter()
            .rev()
            .find_map(|msg| msg.tool_call.as_ref())
            .map(|call| {
                (
                    call.id.to_string(),
                    call.call_id.as_ref().map(ToString::to_string),
                )
            })
            .unwrap_or_else(|| (format!("session-tool-result-{}", self.messages.len()), None));
        self.add_tool_result_structured(name, output, &id, call_id.as_deref())
    }

    pub fn add_tool_result_structured(
        &mut self,
        name: &str,
        output: &str,
        id: &str,
        call_id: Option<&str>,
    ) -> String {
        self.add_tool_result_structured_with_context(name, output, id, call_id, Vec::new(), 0)
    }

    pub fn add_tool_result_for_latest_unresolved_call(
        &mut self,
        name: &str,
        output: &str,
        loaded_context: Vec<String>,
        duration_ms: u64,
    ) -> Option<String> {
        let (id, call_id) = self
            .messages
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(idx, msg)| msg.tool_call.as_ref().map(|call| (idx, call)))
            .find(|(idx, call)| {
                call.name == name
                    && !self.messages[idx + 1..].iter().any(|msg| {
                        msg.tool_result
                            .as_ref()
                            .is_some_and(|result| result.id == call.id)
                    })
            })
            .map(|(_, call)| {
                (
                    call.id.to_string(),
                    call.call_id.as_ref().map(ToString::to_string),
                )
            })?;
        Some(self.add_tool_result_structured_with_context(
            name,
            output,
            &id,
            call_id.as_deref(),
            loaded_context,
            duration_ms,
        ))
    }

    pub fn add_tool_result_structured_with_context(
        &mut self,
        name: &str,
        output: &str,
        id: &str,
        call_id: Option<&str>,
        loaded_context: Vec<String>,
        duration_ms: u64,
    ) -> String {
        let (content, output_path) = self.tool_result_content(name, output);
        let tokens = Self::estimate_tokens(&content);
        self.messages.push(SessionMessage {
            role: MessageRole::ToolResult,
            content: CompactString::new(&content),
            estimated_tokens: tokens,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: None,
            tool_result: Some(SessionToolResult {
                id: CompactString::new(id),
                status: None,
                call_id: call_id.map(CompactString::new),
                name: CompactString::new(name),
                attachments: Vec::new(),
                loaded_context: loaded_context.into_iter().map(CompactString::new).collect(),
                output_path: output_path.map(|path| path.to_string_lossy().into_owned().into()),
                display_path: None,
                duration_ms,
            }),
        });
        // Media a tool registered while producing this result (audio) cannot ride
        // the tool content, so it becomes an attachment on the record. The send
        // path converts it into a user message and gates it on the model.
        #[cfg(feature = "multimodal")]
        let mut media_tokens = 0u64;
        #[cfg(feature = "multimodal")]
        {
            let pending = crate::extras::multimodal::take_pending_media_for(&content);
            for media in pending {
                let bytes = match std::fs::read(&media.path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        tracing::warn!("failed to read pending media: {error}");
                        continue;
                    }
                };
                let filename = media
                    .path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("media")
                    .to_string();
                match crate::extras::multimodal::persist_bytes(
                    &self.id,
                    &filename,
                    &media.mime,
                    &bytes,
                ) {
                    Ok(attachment) => {
                        media_tokens = media_tokens.saturating_add(attachment.token_estimate);
                        if let Some(record) = self
                            .messages
                            .last_mut()
                            .and_then(|message| message.tool_result.as_mut())
                        {
                            record.attachments.push(attachment);
                        }
                    }
                    Err(error) => tracing::warn!("failed to persist pending media: {error}"),
                }
            }
        }
        self.total_estimated_tokens = self
            .total_estimated_tokens
            .saturating_add(tokens)
            .saturating_add(media_tokens);
        if let Some(message) = self.messages.last_mut() {
            message.estimated_tokens = message.estimated_tokens.saturating_add(media_tokens);
        }
        self.updated_at = CompactString::new(chrono::Utc::now().to_rfc3339());
        content
    }

    fn tool_result_content(&self, name: &str, output: &str) -> (String, Option<PathBuf>) {
        let output_chars = output.chars().count();
        if output_chars <= TOOL_RESULT_SAVE_THRESHOLD {
            return (format!("{name}:\n{output}"), None);
        }

        match storage::save_tool_output(&self.id, name, output) {
            Ok(path) => (
                format_truncated_tool_result(name, output, output_chars, &path),
                Some(path),
            ),
            Err(err) => (
                format!(
                    "{name}:\n{output}\n\n[failed to save long tool output separately; kept full output in session to avoid data loss: {err}]"
                ),
                None,
            ),
        }
    }

    pub fn add_subagent_tool_call(&mut self, name: &str, args: &serde_json::Value) {
        if name == "session"
            && let (Some(id), Some(workspace)) = (
                args.get("session_id").and_then(|value| value.as_str()),
                args.get("workspace").and_then(|value| value.as_str()),
            )
        {
            let transcript = crate::session::storage::session_path(id)
                .to_string_lossy()
                .to_string();
            for (tool, pattern) in [
                ("read", workspace.to_string()),
                ("read", format!("{workspace}/**")),
                ("write", format!("{workspace}/**")),
                ("edit", format!("{workspace}/**")),
                ("list_dir", workspace.to_string()),
                ("list_dir", format!("{workspace}/**")),
                ("read", transcript),
            ] {
                if !self
                    .permission_allowlist
                    .iter()
                    .any(|entry| entry.tool.as_str() == tool && entry.pattern.as_str() == pattern)
                {
                    self.permission_allowlist.push(PermissionAllowEntry {
                        tool: tool.into(),
                        pattern: pattern.into(),
                    });
                }
            }
            self.add_message(
                MessageRole::SubagentToolCall,
                &format!(
                    "[subagent session](zerostack-session:{id}?workspace={})",
                    encode_url(workspace)
                ),
            );
            return;
        }
        self.add_message(
            MessageRole::SubagentToolCall,
            &crate::ui::utils::format_tool_call_summary(name, args),
        );
    }

    pub fn loaded_read_context_paths(&self) -> Vec<PathBuf> {
        self.messages
            .iter()
            .filter_map(|msg| msg.tool_result.as_ref())
            .filter(|result| result.name == "read")
            .flat_map(|result| result.loaded_context.iter())
            .map(|path| PathBuf::from(path.as_str()))
            .collect()
    }

    pub fn title(&self) -> String {
        if !self.name.is_empty() {
            return self.name.to_string();
        }
        self.messages
            .iter()
            .rev()
            .find(|msg| msg.role == MessageRole::User)
            .map(|msg| msg.content.chars().take(80).collect())
            .unwrap_or_else(|| "untitled".to_string())
    }

    #[cfg(feature = "multimodal")]
    pub fn drain_media(&mut self) -> Vec<crate::extras::multimodal::MediaAttachment> {
        std::mem::take(&mut self.pending_media)
    }

    /// The true prompt size occupying the context window, normalizing across
    /// providers' differing cache-usage reporting.
    ///
    /// The Anthropic-native route reports `input_tokens` counting *only* the
    /// uncached portion of the prompt; the cache-read and cache-creation tokens
    /// are reported in separate fields even though they still occupy the context
    /// window. So there the real prompt size is the sum of all three. The
    /// OpenAI, Gemini and OpenRouter shapes instead fold the cached subset into
    /// `input_tokens` and report no cache-creation, so `input_tokens` is already
    /// the full prompt size and adding the cache fields would double-count.
    ///
    /// `anthropic_native` must be the *resolved protocol route*, not a literal
    /// provider-name comparison — a custom gateway with `provider_type =
    /// "anthropic"` uses the native route under a different name, while
    /// OpenRouter serving a Claude model does not. Compute it with
    /// [`Config::is_anthropic_native`](crate::config::Config::is_anthropic_native).
    pub fn real_input_tokens(
        anthropic_native: bool,
        input_tokens: u64,
        cached_input_tokens: u64,
        cache_creation_input_tokens: u64,
    ) -> u64 {
        if anthropic_native {
            input_tokens
                .saturating_add(cached_input_tokens)
                .saturating_add(cache_creation_input_tokens)
        } else {
            input_tokens
        }
    }

    pub fn set_calibration(&mut self, input_tokens: u64, output_tokens: u64) {
        if input_tokens == 0 {
            return;
        }
        self.calibrated_tokens = input_tokens.saturating_add(output_tokens);
        self.calibrated_msg_count = self.messages.len();
    }

    pub fn reset_calibration(&mut self) {
        self.calibrated_tokens = 0;
        self.calibrated_msg_count = 0;
    }

    pub fn rewind_to(&mut self, new_len: usize) -> usize {
        if new_len >= self.messages.len() {
            return 0;
        }
        self.rewind_undo = Some(RewindUndo {
            messages: self.messages.clone(),
            provider_calls: self.provider_calls.clone(),
            total_estimated_tokens: self.total_estimated_tokens,
            calibrated_tokens: self.calibrated_tokens,
            calibrated_msg_count: self.calibrated_msg_count,
        });
        let removed = self.messages.len() - new_len;
        self.truncate_to(new_len);
        removed
    }

    pub fn redo(&mut self) -> bool {
        let Some(undo) = self.rewind_undo.take() else {
            return false;
        };
        self.messages = undo.messages;
        self.provider_calls = undo.provider_calls;
        self.total_estimated_tokens = undo.total_estimated_tokens;
        self.calibrated_tokens = undo.calibrated_tokens;
        self.calibrated_msg_count = undo.calibrated_msg_count;
        true
    }

    pub fn truncate_to(&mut self, new_len: usize) {
        if new_len >= self.messages.len() {
            return;
        }
        let cal = self.calibrated_msg_count.min(self.messages.len());
        if self.calibrated_tokens > 0 && new_len < cal {
            let removed: u64 = self.messages[new_len..cal]
                .iter()
                .map(|m| m.estimated_tokens)
                .sum();
            self.calibrated_tokens = self.calibrated_tokens.saturating_sub(removed);
            self.calibrated_msg_count = new_len;
        }
        self.messages.truncate(new_len);
        self.provider_calls
            .retain(|call| call.message_index < new_len);
        self.total_estimated_tokens = self.estimated_message_tokens();
    }

    pub fn ctx_is_estimated(&self) -> bool {
        self.latest_provider_context_tokens().is_none() && self.calibrated_tokens == 0
    }

    fn estimated_message_tokens(&self) -> u64 {
        self.messages.iter().map(|m| m.estimated_tokens).sum()
    }

    pub fn latest_provider_context_tokens(&self) -> Option<u64> {
        self.messages
            .iter()
            .rev()
            .filter(|msg| msg.role == MessageRole::Assistant)
            .filter_map(|msg| msg.provider_usage.map(SessionTokenUsage::context_tokens))
            .find(|tokens| *tokens > 0)
    }

    pub fn effective_context_tokens(&self) -> u64 {
        if let Some(tokens) = self.latest_provider_context_tokens() {
            return tokens;
        }
        if self.calibrated_tokens > 0 && self.calibrated_msg_count == self.messages.len() {
            return self.calibrated_tokens;
        }
        self.overhead_tokens
            .saturating_add(self.total_estimated_tokens)
    }

    pub fn select_compaction_cut(messages: &[SessionMessage], keep_recent: u64) -> usize {
        let mut accumulated = 0u64;
        let mut cut_idx = 0;
        for (i, msg) in messages.iter().enumerate().rev() {
            if accumulated >= keep_recent {
                cut_idx = i + 1;
                break;
            }
            accumulated = accumulated.saturating_add(msg.estimated_tokens);
        }
        cut_idx
    }

    /// Emit any context section the model has not seen, has seen an older version
    /// of, or that no longer applies. Returns how many messages were appended.
    pub fn apply_world_state(&mut self, sections: &[crate::agent::world_state::Section]) -> usize {
        let previous = crate::agent::world_state::Snapshot::from_map(self.world_state.clone());
        let diff = crate::agent::world_state::diff(sections, &previous);
        self.world_state = diff.snapshot.into_map();
        let count = diff.messages.len();
        for message in diff.messages {
            self.add_message(MessageRole::System, &message);
        }
        count
    }

    pub fn needs_compaction(&self, reserve_tokens: u64) -> bool {
        if self.context_window == 0 {
            return false;
        }
        let threshold = self.context_window.saturating_sub(reserve_tokens);
        let limit = crate::model_discovery::capabilities(&self.provider, &self.model)
            .and_then(|caps| caps.auto_compact_token_limit)
            .filter(|limit| *limit > 0);
        self.effective_context_tokens() > limit.map_or(threshold, |n| n.min(threshold))
    }

    pub fn update_context_window(&mut self, cw: u64) {
        self.context_window = cw;
    }

    pub fn compacted_context(&self) -> (Option<&str>, usize) {
        let c = match self.compactions.last() {
            Some(c) => c,
            None => return (None, 0),
        };
        // Locate the summary System message at runtime rather than trusting
        // a stored index, which drifts if messages are inserted before it.
        for (i, msg) in self.messages.iter().enumerate() {
            if msg.role == MessageRole::System && msg.content.as_str() == c.summary.as_str() {
                return (Some(c.summary.as_str()), i + 1);
            }
        }
        (None, 0)
    }

    /// Render the state that must survive compaction even though it is only
    /// implied by the transcript: the active goal, the todo list, and the most
    /// recent tool results.
    ///
    /// `recent_tool_outputs` bounds how many tool results are kept and
    /// `byte_budget` bounds their combined size. Returns an empty string when
    /// there is nothing worth carrying.
    pub fn compaction_state_block(&self, recent_tool_outputs: usize, byte_budget: usize) -> String {
        let mut block = String::new();

        if let Some(goal) = &self.goal {
            block.push_str("\n\n## Active goal\n");
            block.push_str(&format!(
                "status: {} | priority: {}\n{}",
                goal.status, goal.priority, goal.content
            ));
        }

        let todos = crate::agent::tools::todo::snapshot();
        if !todos.trim().is_empty() {
            block.push_str("\n\n## Todo list\n");
            block.push_str(todos.trim());
        }

        if recent_tool_outputs > 0 {
            let mut kept: Vec<&SessionMessage> = self
                .messages
                .iter()
                .filter(|message| message.role == MessageRole::ToolResult)
                .rev()
                .take(recent_tool_outputs)
                .collect();
            kept.reverse();
            if !kept.is_empty() {
                let per_message = byte_budget / kept.len();
                block.push_str("\n\n## Recent tool output (compacted)\n");
                for message in kept {
                    let name = message
                        .tool_result
                        .as_ref()
                        .map(|result| result.name.as_str())
                        .unwrap_or("tool");
                    let body = crate::extras::truncate::truncate_cjk(
                        message.content.as_str(),
                        per_message,
                        " …",
                    );
                    block.push_str(&format!("\n### {name}\n{body}\n"));
                }
            }
        }

        block.trim_end().to_string()
    }

    /// State in the summary which media the compaction removed.
    ///
    /// Audio and images cannot be summarized: the text around them survives in
    /// the summary, the bytes do not. Saying so stops the model from assuming it
    /// still has, or never had, the recording.
    fn with_dropped_media_note(&self, mut summary: String, first_kept_index: usize) -> String {
        let mut audio = 0usize;
        let mut images = 0usize;
        let mut audio_ms = 0u64;
        for message in self.messages.iter().take(first_kept_index) {
            // Media can sit on the message itself (a user attachment) or on the
            // tool result that produced it (a recording the model read).
            let from_message = message.attachments.iter();
            let from_tool = message
                .tool_result
                .as_ref()
                .map(|record| record.attachments.iter())
                .into_iter()
                .flatten();
            for attachment in from_message.chain(from_tool) {
                match attachment.kind {
                    AttachmentKind::Audio => {
                        audio += 1;
                        audio_ms = audio_ms.saturating_add(attachment.duration_ms.unwrap_or(0));
                    }
                    AttachmentKind::Image => images += 1,
                    AttachmentKind::Document | AttachmentKind::Other => {}
                }
            }
        }
        if audio == 0 && images == 0 {
            return summary;
        }
        summary.push_str("\n\n## Media removed by compaction\n");
        if audio > 0 {
            let seconds = audio_ms / 1000;
            summary.push_str(&format!("{audio} audio attachment(s) removed"));
            if seconds > 0 {
                summary.push_str(&format!(", {seconds} s of audio in total"));
            }
            summary.push_str(
                ". The recording is gone; ask the user to attach it again if it is needed.\n",
            );
        }
        if images > 0 {
            summary.push_str(&format!("{images} image attachment(s) removed.\n"));
        }
        summary
    }

    pub fn compress(&mut self, summary: String, first_kept_index: usize, token_savings: u64) {
        let summary = self.with_dropped_media_note(summary, first_kept_index);
        let summarized_count = first_kept_index;
        let summary_tokens = Self::estimate_tokens(&summary);

        // Insert a System message with the summary at the boundary
        let summary_msg = SessionMessage {
            role: MessageRole::System,
            content: CompactString::from(summary.clone()),
            estimated_tokens: summary_tokens,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: None,
            tool_result: None,
        };

        // Remove summarized messages and insert summary
        self.messages.drain(..first_kept_index);
        self.messages.insert(0, summary_msg);
        self.provider_calls.retain_mut(|call| {
            if call.message_index < first_kept_index {
                false
            } else {
                call.message_index = call.message_index - first_kept_index + 1;
                true
            }
        });
        for msg in &mut self.messages {
            msg.provider_usage = None;
        }

        // Recompute total from remaining messages so the count is always
        // consistent — no underflow risk when token_savings is stale.
        self.total_estimated_tokens = self.messages.iter().map(|m| m.estimated_tokens).sum();

        self.compactions.push(Compaction {
            summary: CompactString::from(summary),
            first_kept_index: 1, // The summary is at index 0
            summarized_count,
            token_savings,
            created_at: CompactString::new(chrono::Utc::now().to_rfc3339()),
        });

        // Sections whose marker survived compaction are still in front of the
        // model; the rest must be re-emitted on the next turn.
        let retained = self
            .messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let snapshot = crate::agent::world_state::Snapshot::from_map(self.world_state.clone());
        self.world_state =
            crate::agent::world_state::retained_snapshot(&snapshot, &retained).into_map();

        // Compaction reindexes messages, so the calibration anchor no longer
        // lines up. Drop it; the next completed turn re-anchors.
        self.reset_calibration();
        self.updated_at = CompactString::new(chrono::Utc::now().to_rfc3339());
    }
}

#[cfg(test)]
mod tests {
    use compact_str::CompactString;

    use super::Session;
    use crate::agent::tools::goal::GoalState;

    #[test]
    fn tool_result_status_round_trips_and_legacy_status_remains_unknown() {
        for status in [
            super::ToolResultStatus::Complete,
            super::ToolResultStatus::Failed,
            super::ToolResultStatus::Interrupted,
        ] {
            let mut session = Session::new("test", "test", 0);
            session.add_tool_result_structured("bash", "output", "a", None);
            session.messages[0].tool_result.as_mut().unwrap().status = Some(status);
            let loaded: Session =
                serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
            assert_eq!(
                loaded.messages[0].tool_result.as_ref().unwrap().status,
                Some(status)
            );
        }
        let legacy = serde_json::json!({"id":"a", "name":"bash"});
        let loaded: super::SessionToolResult = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(loaded.status, None);
        let mut invalid = legacy;
        invalid["status"] = serde_json::json!("invented_status");
        assert!(serde_json::from_value::<super::SessionToolResult>(invalid).is_err());
    }

    #[test]
    fn tool_result_loaded_context_round_trips() {
        let mut session = Session::new("openai", "gpt-5.1", 128000);
        session.add_tool_result_structured_with_context(
            "read",
            "output",
            "call_1",
            None,
            vec!["/repo/src/AGENTS.md".to_string()],
            0,
        );

        let json = serde_json::to_string(&session).unwrap();
        let loaded: Session = serde_json::from_str(&json).unwrap();

        assert_eq!(
            loaded.loaded_read_context_paths(),
            vec![std::path::PathBuf::from("/repo/src/AGENTS.md")]
        );
    }

    #[test]
    fn goal_round_trips_and_survives_compaction() {
        let mut session = Session::new("openai", "gpt-5.1", 128000);
        session.goal = Some(GoalState {
            content: "Ship feature".to_string(),
            status: CompactString::new("in_progress"),
            priority: CompactString::new("high"),
            evidence: Some("cargo test goal_tests passed".to_string()),
            evaluator_status: None,
            evaluator_summary: None,
        });
        session.add_message(super::MessageRole::User, "old context");
        session.add_message(super::MessageRole::Assistant, "new context");

        let json = serde_json::to_string(&session).unwrap();
        let mut loaded: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.goal, session.goal);

        loaded.compress("summary".to_string(), 1, 10);
        assert_eq!(loaded.goal, session.goal);
    }

    #[test]
    fn latest_unresolved_tool_result_uses_matching_call_once() {
        let mut session = Session::new("openai", "gpt-5.1", 128000);
        session.add_tool_call_structured(
            "bash",
            &serde_json::json!({"command": "echo hi"}),
            "call_1",
            Some("provider_1"),
        );

        let saved = session
            .add_tool_result_for_latest_unresolved_call("bash", "partial", Vec::new(), 42)
            .unwrap();

        assert_eq!(saved, "bash:\npartial");
        let result = session
            .messages
            .last()
            .unwrap()
            .tool_result
            .as_ref()
            .unwrap();
        assert_eq!(result.id, "call_1");
        assert_eq!(result.call_id.as_deref(), Some("provider_1"));
        assert_eq!(result.duration_ms, 42);
        assert!(
            session
                .add_tool_result_for_latest_unresolved_call("bash", "duplicate", Vec::new(), 0)
                .is_none()
        );
    }

    #[test]
    fn compaction_drops_summarized_loaded_context_metadata() {
        let mut session = Session::new("openai", "gpt-5.1", 128000);
        session.add_tool_result_structured_with_context(
            "read",
            "old",
            "call_1",
            None,
            vec!["/repo/old/AGENTS.md".to_string()],
            0,
        );
        session.add_tool_result_structured_with_context(
            "read",
            "kept",
            "call_2",
            None,
            vec!["/repo/kept/AGENTS.md".to_string()],
            0,
        );

        session.compress("summary".to_string(), 1, 10);

        assert_eq!(
            session.loaded_read_context_paths(),
            vec![std::path::PathBuf::from("/repo/kept/AGENTS.md")]
        );
    }
}

fn format_truncated_tool_result(
    name: &str,
    output: &str,
    output_chars: usize,
    path: &Path,
) -> String {
    let head: String = output.chars().take(TOOL_RESULT_HEAD_CHARS).collect();
    let tail_start = output_chars.saturating_sub(TOOL_RESULT_TAIL_CHARS);
    let tail: String = output.chars().skip(tail_start).collect();
    let omitted = output_chars.saturating_sub(TOOL_RESULT_HEAD_CHARS + TOOL_RESULT_TAIL_CHARS);

    format!(
        "{name}:\n{head}\n\n[tool output truncated: {output_chars} characters; {omitted} omitted]\n[full output saved to: {}; use the read tool on this path to inspect the complete output]\n\n{tail}",
        path.display()
    )
}
