#[cfg(unix)]
mod imp {
    mod btw;
    pub use btw::serve_btw;
    mod commands;
    mod login;
    pub use login::board_login;
    mod telegram;
    mod tracks;
    use std::collections::HashMap;
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Instant;
    pub use tracks::wake_track;

    use anyhow::Context as _;
    use compact_str::CompactString;
    use pulldown_cmark::{
        Alignment as MdAlignment, Event as MdEvent, Options as MdOptions, Parser as MdParser,
        Tag as MdTag, TagEnd as MdTagEnd,
    };
    use serde::{Deserialize, Serialize};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;
    use tokio::process::Command as ProcessCommand;
    use tokio::sync::{Mutex, broadcast, mpsc};
    use tokio::time::{Duration, timeout};

    use crate::agent::runner::convert_history;
    use crate::agent::tools::bash::{LiveToolOutputRequest, set_live_tool_output_sender};
    use crate::agent::tools::{html, shell};
    use crate::cli::Cli;
    use crate::config::{self, Config};
    use crate::context::ContextFiles;
    use crate::event::AgentEvent;
    use crate::extras::status_signals::StatusSignals;
    use crate::permission::ask::{AskReceiver, AskRequest, AskSender, UserDecision};
    use crate::permission::checker::PermCheck;
    use crate::provider::{AnyClient, build_agent};
    use crate::sandbox::Sandbox;
    use crate::session::format::word_wrap;
    use crate::session::format::{display_width, format_tool_call_summary, suggest_pattern};
    use crate::session::format::{format_time, sanitize_output};
    use crate::session::{MessageRole, PermissionAllowEntry, Session};

    const PROTOCOL_VERSION: u32 = 1;
    const DEFAULT_COLS: usize = 100;
    const EVENT_BUFFER: usize = 512;
    /// Hindsight rows a session keeps; the oldest go first.
    const MAX_MEMORY_TRACES: usize = 200;
    const ARTIFACT_PREVIEW_CHARS: usize = 240;
    /// How often a streaming reasoning segment refreshes its activity entry.
    const THINKING_RECORD_INTERVAL: Duration = Duration::from_millis(400);

    const STREAM_RENDER_INTERVAL: Duration = Duration::from_millis(33);
    const SUBAGENT_FINALIZE_PROMPT: &str = "The soft deadline has been reached. Stop all new work now. Use this one tool-free final turn only to summarize the work already completed, what was verified, and what remains. Do not start additional tasks or broad investigations.";

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SessionMeta {
        pub session_id: String,
        pub pid: u32,
        pub cwd: String,
        pub model: String,
        pub provider: String,
        pub created_at: String,
        pub updated_at: String,
        pub title: String,
        // The board can show a live session even before its first save.
        #[serde(default)]
        pub message_count: usize,
        #[serde(default)]
        pub total_cost: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub parent_session_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub subagent_access: Option<String>,
        #[cfg(feature = "subagents")]
        #[serde(skip_serializing_if = "Option::is_none")]
        pub subagents_enabled: Option<bool>,
        pub tokens: u64,
        #[serde(default)]
        pub reasoning_tokens: u64,
        pub context_window: u64,
        pub protocol: u32,
        pub socket: String,
        #[serde(default)]
        pub activity: Option<String>,
        /// Hindsight operations in flight, for the client's status line.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub memory: Vec<String>,
        #[serde(default = "default_thinking_level")]
        pub thinking: String,
        #[serde(default)]
        pub reasoning_effort_supported: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub reasoning_effort: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub reasoning_efforts: Vec<String>,
        #[serde(default)]
        pub fast_mode_available: bool,
        #[serde(default)]
        pub fast_mode: bool,
    }

    fn default_thinking_level() -> String {
        "on".to_string()
    }

    struct Registration {
        dir: PathBuf,
        socket_path: PathBuf,
    }

    struct Server {
        telegram: std::sync::OnceLock<telegram::Channel>,
        html_clients: Mutex<Vec<html::Client>>,
        track_clients: Mutex<Vec<mpsc::Sender<String>>>,
        track_ack: tokio::sync::Notify,
        tool_render_lock: Mutex<()>,
        /// Serializes Hindsight write-back so one turn's append is not repeated
        /// while the previous one is in flight.
        memory_writeback: Mutex<()>,
        /// Hindsight operations in flight, shown in the client's status line.
        memory_ops: std::sync::Mutex<Vec<&'static str>>,
        activity: Mutex<ActivityState>,
        client: Mutex<AnyClient>,
        cli: Cli,
        cfg: Config,
        context: Mutex<ContextFiles>,
        session: Mutex<Session>,
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
        sandbox: Sandbox,
        shell: shell::SharedShell,
        status_signals: Option<StatusSignals>,
        #[cfg(feature = "mcp")]
        mcp_manager: Mutex<Option<crate::extras::mcp::McpClientManager>>,
        events: broadcast::Sender<String>,
        mutable: Mutex<MutableState>,
        read_only: bool,
        btw: bool,
        registry_dir: PathBuf,
        socket_path: PathBuf,
        /// Directory holding `needs_attention.json`.
        attention_root: PathBuf,
    }

    struct ActiveLiveOutput {
        artifact: ArtifactInfo,
        path: PathBuf,
        started_at: Instant,
    }

    struct MutableState {
        // Only ordinary prompts accept follow-ups. Compaction, loops, and
        // subagent finalization have their own drivers and must never queue.
        queue: Option<std::collections::VecDeque<String>>,

        seq: u64,
        cols: usize,
        line_count: usize,
        running: bool,
        reasoning_enabled: bool,
        reasoning_effort: Option<CompactString>,
        abort_handle: Option<tokio::task::AbortHandle>,
        driver_abort_handle: Option<tokio::task::AbortHandle>,
        turn: u64,
        #[cfg(feature = "loop")]
        loop_state: Option<crate::extras::r#loop::LoopState>,
        next_artifact_id: u64,
        next_permission_id: u64,
        pending_permissions: HashMap<u64, AskRequest>,
        permission_wait: Option<crate::extras::status_signals::BlockedScope>,
        last_event_at: Option<String>,
        /// Session title last published to clients, so a change can broadcast it.
        last_title: String,
        active_live_output: HashMap<String, ActiveLiveOutput>,
        active_response: Option<(u64, String)>,
        last_error: Option<String>,
        finalizing: bool,
        /// Last Hindsight notice shown to this session, so it is not repeated.
        hindsight_notice: Option<String>,
    }

    fn session_activity(mutable: &MutableState) -> &'static str {
        if mutable
            .pending_permissions
            .values()
            .any(|req| req.options.is_some() && !req.reply.is_closed())
        {
            return "waiting-input";
        }
        if mutable
            .pending_permissions
            .values()
            .any(|request| !request.reply.is_closed())
        {
            return "waiting-permission";
        }
        #[cfg(feature = "loop")]
        if mutable
            .loop_state
            .as_ref()
            .is_some_and(|state| state.active)
        {
            return "running";
        }
        if mutable.running
            || mutable
                .driver_abort_handle
                .as_ref()
                .is_some_and(|handle| !handle.is_finished())
        {
            "running"
        } else {
            "idle"
        }
    }

    enum SubagentInitialOutcome {
        Done(Option<String>),
        Finalize,
    }

    struct CompactionOutcome {
        compacted: bool,
        messages: usize,
        saved_tokens: u64,
        tokens: u64,
        context_window: u64,
        message: String,
    }

    fn should_auto_compact(session: &Session, cfg: &Config) -> bool {
        if !cfg.resolve_compact_enabled() || session.context_window == 0 {
            return false;
        }
        let qm = crate::config::quick_models_map(cfg);
        let reserve = cfg.resolve_reserve_tokens(&session.model, &qm);
        session.needs_compaction(reserve)
    }

    fn should_recover_context_limit(
        message: &str,
        cfg: &Config,
        no_session: bool,
        awaiting_relief: bool,
    ) -> bool {
        cfg.resolve_compact_enabled()
            && !no_session
            && !awaiting_relief
            && crate::agent::runner::is_context_limit_error(message)
    }

    fn should_mid_turn_compact(
        input_tokens: u64,
        context_window: u64,
        cfg: &Config,
        awaiting_relief: &mut bool,
    ) -> Result<Option<f64>, &'static str> {
        if !cfg.resolve_compact_enabled() || context_window == 0 || input_tokens == 0 {
            return Ok(None);
        }
        let Some(threshold) = cfg.resolve_mid_turn_compact_threshold() else {
            return Ok(None);
        };
        let pressure = input_tokens as f64 / context_window as f64;
        if pressure <= threshold {
            *awaiting_relief = false;
            Ok(None)
        } else if *awaiting_relief {
            Err(
                "context remains above the compaction threshold after compaction; reduce fixed context, keep_recent_tokens, or use a larger context window",
            )
        } else {
            *awaiting_relief = true;
            Ok(Some(pressure))
        }
    }

    /// Prompt size for the session's context calibration anchor. It mirrors what
    /// the provider counted as context, so the cache fields belong in the sum
    /// only on routes that report them outside `input_tokens`; OpenAI-shaped
    /// routes already fold the cached subset into `input_tokens`.
    fn calibration_input_tokens(anthropic_native: bool, usage: &crate::event::TokenUsage) -> u64 {
        Session::real_input_tokens(
            anthropic_native,
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.cache_creation_input_tokens,
        )
    }

    struct AttachmentOutcome {
        kind: &'static str,
        path: PathBuf,
        bytes: u64,
        mime: Option<String>,
        message: String,
    }

    impl AttachmentOutcome {
        fn fields(&self) -> String {
            format!(
                " :kind {} :path {} :bytes {}{} :message {}",
                self.kind,
                sexp_quote(self.path.to_string_lossy().as_ref()),
                self.bytes,
                self.mime
                    .as_deref()
                    .map(|mime| format!(" :mime {}", sexp_quote(mime)))
                    .unwrap_or_default(),
                sexp_quote(&self.message),
            )
        }
    }

    #[derive(Debug, Clone)]
    struct AttachmentItem {
        index: usize,
        kind: &'static str,
        path: PathBuf,
        bytes: u64,
        mime: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ArtifactInfo {
        kind: &'static str,
        path: PathBuf,
        mime: &'static str,
        bytes: usize,
        preview: String,
        ephemeral: bool,
    }

    #[derive(Default)]
    struct ActivityState {
        session_id: String,
        message_count: usize,
        compactions: usize,
        current: Option<String>,
        groups: HashMap<String, ActivityLog>,
        calls: HashMap<String, String>,
        pending_groups: std::collections::HashSet<String>,
        dirty: std::collections::HashSet<String>,
        next_flush: Option<Instant>,
    }

    impl ActivityState {
        /// One group per assistant message, so its calls and its thinking share
        /// one activity log instead of splitting into separate entries.
        #[cfg(test)]
        fn group_for_message(&self, message_index: usize) -> Option<String> {
            self.groups
                .iter()
                .find_map(|(key, log)| (log.message_index == message_index).then(|| key.clone()))
        }

        fn mark_dirty(&mut self, key: String) {
            self.dirty.insert(key);
            self.next_flush
                .get_or_insert_with(|| Instant::now() + Duration::from_millis(100));
        }

        fn sync_session(&mut self, session: &Session) {
            if self.session_id != session.id.as_str()
                || session.messages.len() < self.message_count
                || session.compactions.len() != self.compactions
            {
                *self = Self {
                    session_id: session.id.to_string(),
                    ..Default::default()
                };
            }
            self.message_count = session.messages.len();
            self.compactions = session.compactions.len();
        }
    }

    /// One reasoning segment recorded inside an activity log.
    struct ThinkingEntry {
        id: String,
        bytes: usize,
        /// Present once the segment ended and its text was written.
        artifact: Option<ArtifactInfo>,
    }

    struct ActivityLog {
        artifact: ArtifactInfo,
        message_index: usize,
        calls: usize,
        pending: HashMap<String, String>,
        results: std::collections::HashSet<String>,
        failed: usize,
        unknown: usize,
        interrupted: std::collections::HashSet<String>,
        exceptions: HashMap<String, Vec<WireLine>>,
        /// Reasoning that belongs to this message, kept here so the activity log
        /// holds calls and thinking in one file, in the order they happened.
        thinking: Vec<ThinkingEntry>,
    }

    impl ActivityLog {
        fn thinking_bytes(&self) -> usize {
            self.thinking.iter().map(|entry| entry.bytes).sum()
        }

        fn row(&self) -> WireLine {
            if self.calls == 0 && !self.thinking.is_empty() {
                let bytes = self.thinking_bytes();
                return WireLine::with_artifact(
                    format!("◇ thinking ({})  [activity]", format_bytes(bytes)),
                    "zs-muted",
                    self.artifact.clone(),
                )
                .with_source(self.message_index, MessageRole::ToolCall);
            }
            let thinking = if self.thinking.is_empty() {
                String::new()
            } else {
                format!(" · thinking {}", format_bytes(self.thinking_bytes()))
            };
            let text = if self.pending.len() == 1 {
                format!(
                    "⟳ {} · {} completed",
                    self.pending.values().next().unwrap(),
                    self.calls - 1
                )
            } else if !self.pending.is_empty() {
                format!("◈ {} calls · {} running", self.calls, self.pending.len())
            } else {
                let status = if !self.interrupted.is_empty() {
                    "stopped"
                } else if self.unknown > 0 {
                    "returned · outcomes unknown"
                } else {
                    "complete"
                };
                format!("◈ {} calls · {status}", self.calls)
            };
            let failures = if self.failed > 0 {
                format!(" · {} failed", self.failed)
            } else {
                String::new()
            };
            let interrupted = if !self.interrupted.is_empty() {
                format!(" · {} interrupted", self.interrupted.len())
            } else {
                String::new()
            };
            WireLine::with_artifact(
                format!("{text}{thinking}{failures}{interrupted}  [activity]"),
                if self.failed > 0 || !self.interrupted.is_empty() {
                    "zs-error"
                } else {
                    "zs-muted"
                },
                self.artifact.clone(),
            )
            .with_source(self.message_index, MessageRole::ToolCall)
        }

        async fn add_call(
            &mut self,
            id: &str,
            summary: &str,
            args: &serde_json::Value,
        ) -> anyhow::Result<()> {
            if self.pending.contains_key(id)
                || self.results.contains(id)
                || self.interrupted.contains(id)
            {
                return Ok(());
            }
            self.append_record(format!(
                "(:id {} :summary {} :arguments {})",
                sexp_quote(id),
                sexp_quote(&sanitize_output(summary)),
                sexp_quote(&args.to_string())
            ))
            .await?;
            self.calls += 1;
            let label = match summary.split_whitespace().next() {
                Some("shell" | "bash") => "Running shell".to_string(),
                _ => summary.split_whitespace().collect::<Vec<_>>().join(" "),
            };
            let short: String = label.chars().take(40).collect();
            self.pending.insert(
                id.to_string(),
                if label.chars().count() > 40 {
                    format!("{short}…")
                } else {
                    short
                },
            );
            Ok(())
        }

        async fn add_result(
            &mut self,
            result: &crate::session::SessionToolResult,
            lines: &[WireLine],
        ) -> anyhow::Result<()> {
            if self.results.contains(result.id.as_str()) {
                return Ok(());
            }
            let status = match result.status {
                Some(crate::session::ToolResultStatus::Complete) => "complete",
                Some(crate::session::ToolResultStatus::Failed) => "failed",
                Some(crate::session::ToolResultStatus::Interrupted) => "interrupted",
                None => "unknown",
            };
            self.append_record(format!(
                "(:id {} :status {status} :duration-ms {} :lines {})",
                sexp_quote(&result.id),
                result.duration_ms,
                lines_to_sexp(lines)
            ))
            .await?;
            self.pending.remove(result.id.as_str());
            self.results.insert(result.id.to_string());
            self.failed +=
                usize::from(result.status == Some(crate::session::ToolResultStatus::Failed));
            self.unknown += usize::from(result.status.is_none());
            if result.status == Some(crate::session::ToolResultStatus::Interrupted) {
                self.interrupted.insert(result.id.to_string());
            } else {
                self.interrupted.remove(result.id.as_str());
            }
            Ok(())
        }

        async fn append_record(&mut self, record: String) -> anyhow::Result<()> {
            let record = format!("{record}\n");
            let mut file = tokio::fs::OpenOptions::new()
                .append(true)
                .open(&self.artifact.path)
                .await?;
            file.write_all(record.as_bytes()).await?;
            file.flush().await?;
            self.artifact.bytes += record.len();
            Ok(())
        }
    }

    fn compact_activity_tool(name: &str) -> bool {
        !matches!(name, "task" | "goal_update" | "todo_write")
    }

    struct RenderedToolResult {
        lines: Vec<WireLine>,
        artifact: Option<ArtifactInfo>,
        content: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct LatexInfo {
        id: String,
        source: String,
        display: bool,
        artifact: ArtifactInfo,
        svg_artifact: Option<ArtifactInfo>,
        error: Option<String>,
        line_start: usize,
        col_start: usize,
        line_end: usize,
        col_end: usize,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct WireSpan {
        text: String,
        face: &'static str,
        url: Option<String>,
        image: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct WireLine {
        soft_wrap: bool,
        plan: Option<String>,
        html: Option<Box<(String, Option<String>)>>,
        text: String,
        face: &'static str,
        spans: Vec<WireSpan>,
        artifact: Option<ArtifactInfo>,
        latex: Vec<LatexInfo>,
        message_index: Option<usize>,
        role: Option<MessageRole>,
    }

    impl WireLine {
        fn new(text: impl Into<String>, face: &'static str) -> Self {
            Self {
                soft_wrap: false,
                plan: None,
                html: None,
                text: text.into(),
                face,
                spans: Vec::new(),
                artifact: None,
                latex: Vec::new(),
                message_index: None,
                role: None,
            }
        }

        fn with_artifact(
            text: impl Into<String>,
            face: &'static str,
            artifact: ArtifactInfo,
        ) -> Self {
            Self {
                soft_wrap: false,
                plan: None,
                html: None,
                text: text.into(),
                face,
                spans: Vec::new(),
                artifact: Some(artifact),
                latex: Vec::new(),
                message_index: None,
                role: None,
            }
        }

        fn with_spans(spans: Vec<WireSpan>, face: &'static str) -> Self {
            let text = spans.iter().map(|span| span.text.as_str()).collect();
            Self {
                soft_wrap: false,
                plan: None,
                html: None,
                text,
                face,
                spans,
                artifact: None,
                latex: Vec::new(),
                message_index: None,
                role: None,
            }
        }

        fn push_latex(&mut self, latex: LatexInfo) {
            self.latex.push(latex);
        }

        fn with_source(mut self, message_index: usize, role: MessageRole) -> Self {
            self.message_index = Some(message_index);
            self.role = Some(role);
            self
        }
    }

    struct StreamRenderState {
        rendered: Vec<WireLine>,
        dirty: bool,
        next_flush: Instant,
    }

    impl StreamRenderState {
        fn new(now: Instant) -> Self {
            Self {
                rendered: Vec::new(),
                dirty: false,
                next_flush: now,
            }
        }

        fn mark_dirty(&mut self) {
            self.dirty = true;
        }

        fn flush_due(&self, now: Instant) -> bool {
            self.dirty && now >= self.next_flush
        }

        fn replace(
            &mut self,
            lines: Vec<WireLine>,
            now: Instant,
        ) -> Option<(usize, Vec<WireLine>)> {
            let unchanged = self
                .rendered
                .iter()
                .zip(&lines)
                .take_while(|(old, new)| old == new)
                .count();
            let changed = unchanged != self.rendered.len() || unchanged != lines.len();
            let suffix = changed.then(|| lines[unchanged..].to_vec());
            self.rendered = lines;
            self.dirty = false;
            self.next_flush = now + STREAM_RENDER_INTERVAL;
            suffix.map(|suffix| (unchanged, suffix))
        }

        fn reset(&mut self, now: Instant) {
            self.rendered.clear();
            self.dirty = false;
            self.next_flush = now;
        }
    }

    fn role_atom(role: MessageRole) -> &'static str {
        match role {
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::System => "system",
            MessageRole::ToolCall => "tool-call",
            MessageRole::ToolResult => "tool-result",
            MessageRole::SubagentToolCall => "subagent-tool-call",
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct LocatedLatexSpan {
        source: String,
        display: bool,
        line_start: usize,
        col_start: usize,
        line_end: usize,
        col_end: usize,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RawLatexSpan {
        source: String,
        display: bool,
        byte_start: usize,
        byte_end: usize,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Sexp {
        Atom(String),
        Str(String),
        List(Vec<Sexp>),
    }

    #[derive(Debug)]
    struct Command {
        name: String,
        args: HashMap<String, Sexp>,
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn serve(
        client: AnyClient,
        mut cli: Cli,
        cfg: Config,
        context: ContextFiles,
        session: Session,
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
        ask_rx: Option<AskReceiver>,
        sandbox: Sandbox,
        status_signals: Option<StatusSignals>,
    ) -> anyhow::Result<()> {
        let (_owner, registration, registry_dir) = if session.btw_history.is_some() {
            // No session ownership, listening socket or registry entry. The
            // source daemon owns both the personal lock and scratch cleanup.
            let scratch =
                crate::session::storage::buffer_storage().context("missing side buffer storage")?;
            (None, None, scratch.clone())
        } else {
            let owner = crate::extras::tracks::personal_lock(&session.id, &cfg)?;
            if owner.is_some() {
                cli.agent_role = crate::cli::AgentRole::Personal;
            }
            let (registration, listener) = Registration::create(&session)?;
            let dir = registration.dir.clone();
            (owner, Some((registration, listener)), dir)
        };
        let server = create_server(
            registry_dir,
            client,
            cli,
            cfg,
            context,
            session,
            permission,
            ask_tx,
            sandbox,
            status_signals,
            false,
        );
        if !server.cli.no_session {
            crate::session::storage::save_session(&*server.session.lock().await)?;
        }
        crate::startup_profile::mark("emacs:socket_ready");
        if let Some(permission) = &server.permission {
            let session = server.session.lock().await;
            permission
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .allow_session_tool_outputs(&session.id);
        }

        if let Some(ask_rx) = ask_rx {
            tokio::spawn(permission_pump(server.clone(), ask_rx));
        }
        let (live_output_tx, live_output_rx) = mpsc::channel::<LiveToolOutputRequest>(16);
        set_live_tool_output_sender(Some(live_output_tx));
        tokio::spawn(live_output_pump(server.clone(), live_output_rx));

        let Some((registration, listener)) = registration else {
            return btw::serve_client(server).await;
        };
        eprintln!(
            "zerostack Emacs session {}",
            server.current_session_id().await
        );
        eprintln!("socket {}", registration.socket_path.display());

        if _owner.is_some() {
            telegram::start(&server);
            tokio::spawn(tracks::schedule(server.clone()));
            tokio::spawn(tracks::collect(server.clone()));
        }
        loop {
            let (stream, _) = listener.accept().await?;
            tokio::spawn(handle_client(server.clone(), stream));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn serve_subagent(
        client: AnyClient,
        cli: Cli,
        cfg: Config,
        context: ContextFiles,
        mut session: Session,
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
        ask_rx: Option<AskReceiver>,
        sandbox: Sandbox,
        status_signals: Option<StatusSignals>,
        prompt: String,
    ) -> anyhow::Result<()> {
        session.name = format!("subagent: {}", prompt.chars().take(64).collect::<String>()).into();
        let finalize_after = cli.subagent_finalize_at_unix_ms.map(|deadline| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            Duration::from_millis(deadline.saturating_sub(now.min(u64::MAX as u128) as u64))
        });
        let (registration, listener) = Registration::create(&session)?;
        let server = create_server(
            registration.dir.clone(),
            client,
            cli,
            cfg,
            context,
            session,
            permission,
            ask_tx,
            sandbox,
            status_signals,
            true,
        );
        if let Some(permission) = &server.permission {
            let session = server.session.lock().await;
            permission
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .allow_session_tool_outputs(&session.id);
        }
        if let Some(ask_rx) = ask_rx {
            tokio::spawn(permission_pump(server.clone(), ask_rx));
        }
        let (live_output_tx, live_output_rx) = mpsc::channel::<LiveToolOutputRequest>(16);
        set_live_tool_output_sender(Some(live_output_tx));
        tokio::spawn(live_output_pump(server.clone(), live_output_rx));

        let accept_server = server.clone();
        let accept_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(handle_client(accept_server.clone(), stream));
            }
        });
        {
            let mut mutable = server.mutable.lock().await;
            mutable.running = true;
            mutable.turn = 1;
        }
        let response = run_subagent_prompt(server.clone(), prompt, finalize_after).await?;
        accept_task.abort();
        match response {
            Some(response) => {
                println!("{response}");
                Ok(())
            }
            None => {
                let error = server
                    .mutable
                    .lock()
                    .await
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "subagent agent loop stopped before completion".to_string());
                anyhow::bail!(error)
            }
        }
    }

    async fn run_subagent_prompt(
        server: Arc<Server>,
        prompt: String,
        finalize_after: Option<Duration>,
    ) -> anyhow::Result<Option<String>> {
        let initial = match finalize_after {
            Some(duration) => {
                let initial = run_prompt_once(server.clone(), prompt, 1, false);
                tokio::pin!(initial);
                tokio::select! {
                    result = &mut initial => SubagentInitialOutcome::Done(result.1),
                    _ = tokio::time::sleep(duration) => SubagentInitialOutcome::Finalize,
                }
            }
            None => {
                let (_, response) = run_prompt_once(server.clone(), prompt, 1, false).await;
                SubagentInitialOutcome::Done(response)
            }
        };
        match initial {
            SubagentInitialOutcome::Done(response) => Ok(response),
            SubagentInitialOutcome::Finalize => {
                interrupt_running_prompt(&server, false).await?;
                server
                    .broadcast_event(
                        "subagent-finalizing",
                        format!(
                            " :message {}",
                            sexp_quote("soft deadline reached; starting tool-free final turn")
                        ),
                    )
                    .await;
                {
                    let mut mutable = server.mutable.lock().await;
                    mutable.running = true;
                    mutable.turn = 2;
                    mutable.last_error = None;
                    mutable.finalizing = true;
                }
                let (_, response) =
                    run_prompt_once(server, SUBAGENT_FINALIZE_PROMPT.to_string(), 2, false).await;
                Ok(response)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn create_server(
        registry_dir: PathBuf,
        client: AnyClient,
        cli: Cli,
        cfg: Config,
        context: ContextFiles,
        mut session: Session,
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
        sandbox: Sandbox,
        status_signals: Option<StatusSignals>,
        read_only: bool,
    ) -> Arc<Server> {
        session.initialize_service_tier(&cli, &cfg);
        let initial_reasoning_enabled = session.reasoning_enabled;
        let initial_reasoning_effort = initial_reasoning_effort(&session, &cli);
        session.reasoning_effort = initial_reasoning_effort.clone();
        let last_title = session.title();
        let btw = session.btw_history.is_some();
        let socket_path = if btw {
            PathBuf::new()
        } else {
            registry_dir.join("sock")
        };
        Arc::new(Server {
            telegram: Default::default(),
            html_clients: Mutex::default(),
            track_clients: Mutex::default(),
            track_ack: tokio::sync::Notify::new(),
            tool_render_lock: Mutex::new(()),
            memory_writeback: Mutex::new(()),
            memory_ops: std::sync::Mutex::new(Vec::new()),
            activity: Mutex::new(ActivityState::default()),
            client: Mutex::new(client),
            cli,
            cfg,
            context: Mutex::new(context),
            session: Mutex::new(session),
            permission,
            ask_tx,
            sandbox,
            shell: Default::default(),
            status_signals,
            #[cfg(feature = "mcp")]
            mcp_manager: Mutex::new(None),
            events: broadcast::channel(EVENT_BUFFER).0,
            mutable: Mutex::new(MutableState {
                queue: None,
                seq: 0,
                cols: DEFAULT_COLS,
                line_count: 0,
                running: false,
                reasoning_enabled: initial_reasoning_enabled,
                reasoning_effort: initial_reasoning_effort,
                abort_handle: None,
                driver_abort_handle: None,
                turn: 0,
                #[cfg(feature = "loop")]
                loop_state: None,
                next_artifact_id: 1,
                next_permission_id: 1,
                pending_permissions: HashMap::new(),
                permission_wait: None,
                last_event_at: None,
                last_title,
                active_live_output: HashMap::new(),
                active_response: None,
                last_error: None,
                finalizing: false,
                hindsight_notice: None,
            }),
            read_only,
            btw,
            attention_root: crate::extras::emacs_attention::runtime_root(),
            registry_dir,
            socket_path,
        })
    }

    pub fn session_socket_path(session_id: &str) -> PathBuf {
        sessions_root().join(session_id).join("sock")
    }

    pub async fn cli_request(session: &str, prompt: Option<&str>) -> anyhow::Result<String> {
        uuid::Uuid::parse_str(session).context("session requires a full UUID")?;
        if prompt.is_some_and(|text| text.trim().is_empty()) {
            anyhow::bail!("prompt must not be empty");
        }
        cli_request_at(&session_socket_path(session), prompt).await
    }

    async fn cli_request_at(path: &Path, prompt: Option<&str>) -> anyhow::Result<String> {
        let command = match prompt {
            Some(text) => format!("(prompt :request 1 :text {})\n", sexp_quote(text)),
            None => "(hello :request 1)\n".to_string(),
        };
        request_at(path, command).await
    }

    async fn request_at(path: &Path, command: String) -> anyhow::Result<String> {
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut stream = tokio::net::UnixStream::connect(path).await?;
            stream.write_all(command.as_bytes()).await?;
            let mut lines = BufReader::new(stream).lines();
            while let Some(line) = lines.next_line().await? {
                let response = parse_command(&line)?;
                if usize_arg(&response, "request") != Some(1) {
                    continue;
                }
                if response.name == "error" {
                    anyhow::bail!("{}", string_arg(&response, "message").unwrap_or(line));
                }
                if response.name == "ok" {
                    return Ok(line);
                }
            }
            anyhow::bail!("session disconnected before acknowledging request")
        })
        .await
        .context("session acknowledgement timed out; prompt may have been accepted")?
    }

    #[cfg(test)]
    mod cli_request_tests {
        use super::*;

        #[tokio::test]
        async fn socket_request_quotes_prompt_and_handles_acknowledgements() {
            for reply in [
                "(ok :request 1 :turn 2)",
                "(error :request 1 :message \"busy\")",
            ] {
                let path = std::env::temp_dir().join(format!("zs-{}.sock", uuid::Uuid::new_v4()));
                let listener = UnixListener::bind(&path).unwrap();
                let task = tokio::spawn(async move {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    let command = parse_command(line.trim()).unwrap();
                    assert_eq!(
                        string_arg(&command, "text").as_deref(),
                        Some("quote \" newline\n")
                    );
                    reader
                        .get_mut()
                        .write_all(format!("(event :type ready)\n{reply}\n").as_bytes())
                        .await
                        .unwrap();
                });
                let response = cli_request_at(&path, Some("quote \" newline\n")).await;
                assert_eq!(response.is_ok(), reply.starts_with("(ok"));
                task.await.unwrap();
                std::fs::remove_file(path).unwrap();
            }
            assert!(cli_request("../invalid", Some("prompt")).await.is_err());
            assert!(
                cli_request(&uuid::Uuid::new_v4().to_string(), Some(" "))
                    .await
                    .is_err()
            );
        }
    }

    pub async fn print_archive(path: &std::path::Path, cols: usize) -> anyhow::Result<()> {
        let root = crate::session::storage::session_dir()
            .join("compacted")
            .canonicalize()?;
        let path = path.canonicalize()?;
        anyhow::ensure!(
            path.starts_with(root) && path.extension().is_some_and(|ext| ext == "json"),
            "not a compaction archive"
        );
        let session: Session = serde_json::from_str(&std::fs::read_to_string(path)?)?;
        let lines = render_session_lines_for(
            &session,
            &Cli::default(),
            &Config::default(),
            &crate::context::load(true),
            cols,
            None,
            SessionRenderView::Compact,
        )
        .await;
        println!("{}", lines_to_sexp(&lines));
        Ok(())
    }

    pub fn print_sessions() -> anyhow::Result<()> {
        let sessions = list_registered_sessions()?;
        if sessions.is_empty() {
            println!("no running Emacs sessions");
            return Ok(());
        }

        println!("running Emacs sessions ({}):", sessions.len());
        for meta in sessions {
            let time = format_time(&meta.updated_at);
            println!(
                "  {}  {}  pid:{}  {}  {}  {}",
                short_id(&meta.session_id),
                time,
                meta.pid,
                meta.model,
                meta.cwd,
                meta.socket,
            );
        }
        Ok(())
    }

    impl Registration {
        fn create(session: &Session) -> anyhow::Result<(Self, UnixListener)> {
            anyhow::ensure!(
                session.btw_history.is_none(),
                "cannot register a side buffer"
            );
            let root = sessions_root();
            ensure_private_dir(&runtime_root())?;
            ensure_private_dir(&root)?;

            let dir = root.join(session.id.as_str());
            let socket_path = dir.join("sock");
            if socket_alive(&socket_path) {
                anyhow::bail!(
                    "Emacs session {} is already running at {}",
                    session.id,
                    socket_path.display()
                );
            }
            if dir.exists() {
                let _ = std::fs::remove_dir_all(&dir);
            }
            ensure_private_dir(&dir)?;

            let listener = UnixListener::bind(&socket_path)
                .with_context(|| format!("bind {}", socket_path.display()))?;
            let registration = Registration { dir, socket_path };
            registration.write_pid()?;
            registration.update_meta(session)?;
            Ok((registration, listener))
        }

        fn write_pid(&self) -> anyhow::Result<()> {
            std::fs::write(self.dir.join("pid"), std::process::id().to_string())?;
            Ok(())
        }

        fn update_meta(&self, session: &Session) -> anyhow::Result<()> {
            let meta = SessionMeta::from_session(session, &self.socket_path);
            write_meta_atomic(&self.dir, &meta)
        }
    }

    impl Drop for Registration {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.socket_path);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl SessionMeta {
        fn from_session(session: &Session, socket_path: &Path) -> Self {
            SessionMeta {
                session_id: session.id.to_string(),
                pid: std::process::id(),
                cwd: session.working_dir.to_string(),
                model: session.model.to_string(),
                provider: session.provider.to_string(),
                created_at: session.created_at.to_string(),
                updated_at: session.updated_at.to_string(),
                title: session.title(),
                message_count: session.messages.len(),
                total_cost: session.total_cost,
                parent_session_id: session.parent_session_id.as_deref().map(str::to_owned),
                subagent_access: session.subagent_access.as_deref().map(str::to_owned),
                #[cfg(feature = "subagents")]
                subagents_enabled: session.subagents_enabled,
                tokens: session.effective_context_tokens(),
                reasoning_tokens: session.total_reasoning_tokens,
                context_window: session.context_window,
                protocol: PROTOCOL_VERSION,
                socket: socket_path.to_string_lossy().to_string(),
                activity: Some("idle".to_string()),
                memory: Vec::new(),
                thinking: "on".to_string(),
                reasoning_effort_supported: false,
                reasoning_effort: None,
                reasoning_efforts: Vec::new(),
                fast_mode_available: session.fast_mode_available(),
                fast_mode: session.fast_mode_available()
                    && session.service_tier == Some(crate::config::ServiceTier::Fast),
            }
        }
    }

    impl Server {
        async fn next_seq(&self) -> u64 {
            let mut mutable = self.mutable.lock().await;
            mutable.seq = mutable.seq.saturating_add(1);
            mutable.seq
        }

        async fn current_session_id(&self) -> String {
            self.session.lock().await.id.to_string()
        }

        async fn event_form(&self, event_type: &str, fields: String) -> String {
            let seq = self.next_seq().await;
            let session_id = self.current_session_id().await;
            format!(
                "(event :seq {} :session {} :type {}{})",
                seq,
                sexp_quote(&session_id),
                event_type,
                fields,
            )
        }

        async fn broadcast_event(&self, event_type: &str, fields: String) {
            if matches!(
                event_type,
                "loop-started"
                    | "loop-iteration"
                    | "loop-stopped"
                    | "compact-started"
                    | "compact-done"
                    | "aborted"
                    | "question-request"
                    | "question-answered"
                    | "permission-request"
                    | "permission-answered"
            ) {
                self.update_meta_from_session().await;
            }
            let form = self.event_form(event_type, fields).await;
            let _ = self.events.send(form);
        }

        /// Publish the Hindsight operations in flight, so clients can show them
        /// in the status line. An empty list says nothing is downloading.
        async fn publish_memory_activity(&self) {
            let ops = self
                .memory_ops
                .lock()
                .map(|ops| ops.clone())
                .unwrap_or_default();
            let labels: Vec<String> = ops.iter().map(|label| sexp_quote(label)).collect();
            let list = if labels.is_empty() {
                "nil".to_string()
            } else {
                format!("({})", labels.join(" "))
            };
            self.broadcast_event("memory-activity", format!(" :ops {list}"))
                .await;
        }

        async fn send_render_event(
            &self,
            event_type: &str,
            turn: u64,
            replace_from: usize,
            lines: Vec<WireLine>,
        ) {
            let len = lines.len();
            let should_update_meta = len > 0;
            {
                let mut mutable = self.mutable.lock().await;
                mutable.line_count = replace_from.saturating_add(len);
                if should_update_meta {
                    mutable.last_event_at = Some(chrono::Utc::now().to_rfc3339());
                }
            }
            if should_update_meta {
                self.update_meta_from_session().await;
            }
            self.broadcast_event(
                event_type,
                format!(
                    " :turn {} :replace-from {} :lines {}",
                    turn,
                    replace_from,
                    lines_to_sexp(&lines),
                ),
            )
            .await;
        }

        async fn append_lines(&self, event_type: &str, turn: u64, lines: Vec<WireLine>) {
            let start = {
                let mutable = self.mutable.lock().await;
                mutable.line_count
            };
            self.send_render_event(event_type, turn, start, lines).await;
        }

        async fn update_meta_from_session(&self) {
            if self.btw {
                return;
            }
            let title = {
                let session = self.session.lock().await;
                let mut meta = SessionMeta::from_session(&session, &self.socket_path);
                meta.fast_mode =
                    session.fast_mode_available() && session.fast_mode_requested(&self.cfg);
                {
                    let mutable = self.mutable.lock().await;
                    if let Some(last_event_at) = mutable.last_event_at.clone() {
                        meta.updated_at = last_event_at;
                    }
                    meta.activity = Some(session_activity(&mutable).to_string());
                    meta.thinking = thinking_label(mutable.reasoning_enabled).to_string();
                    apply_reasoning_effort_meta(&mut meta, &self.cli, &self.cfg, &mutable);
                }
                if let Err(e) = write_meta_atomic(&self.registry_dir, &meta) {
                    tracing::warn!("failed to update Emacs session metadata: {e}");
                }
                meta.title
            };
            let changed = {
                let mut mutable = self.mutable.lock().await;
                if mutable.last_title == title {
                    false
                } else {
                    mutable.last_title.clone_from(&title);
                    true
                }
            };
            if changed {
                // Send directly: broadcast_event calls back into this function.
                let form = self
                    .event_form("session-title", format!(" :title {}", sexp_quote(&title)))
                    .await;
                let _ = self.events.send(form);
            }
        }

        async fn next_artifact_id(&self) -> u64 {
            let mut mutable = self.mutable.lock().await;
            let id = mutable.next_artifact_id;
            mutable.next_artifact_id = mutable.next_artifact_id.saturating_add(1);
            id
        }

        async fn create_artifact(
            &self,
            turn: u64,
            kind: &'static str,
            label: &str,
            contents: &str,
        ) -> anyhow::Result<ArtifactInfo> {
            let id = self.next_artifact_id().await;
            let filename = format!("{:04}-{}.txt", id, safe_filename(label));
            self.write_artifact_file(turn, kind, &filename, contents)
                .await
        }

        async fn write_artifact_file(
            &self,
            turn: u64,
            kind: &'static str,
            filename: &str,
            contents: &str,
        ) -> anyhow::Result<ArtifactInfo> {
            self.write_artifact_file_with_mime(
                turn,
                kind,
                filename,
                contents,
                "text/plain; charset=utf-8",
            )
            .await
        }

        async fn write_artifact_file_with_mime(
            &self,
            turn: u64,
            kind: &'static str,
            filename: &str,
            contents: &str,
            mime: &'static str,
        ) -> anyhow::Result<ArtifactInfo> {
            let dir = self
                .registry_dir
                .join("artifacts")
                .join(format!("turn-{turn}"));
            ensure_private_dir(&dir)?;
            let path = dir.join(filename);
            tokio::fs::write(&path, contents)
                .await
                .with_context(|| format!("write artifact {}", path.display()))?;
            Ok(ArtifactInfo {
                kind,
                path,
                mime,
                bytes: contents.len(),
                preview: preview_text(contents),
                ephemeral: true,
            })
        }
    }

    async fn flush_streamed_response(
        server: &Server,
        turn: u64,
        assistant_index: usize,
        response: &str,
        response_start_line: &mut Option<usize>,
        state: &mut StreamRenderState,
    ) {
        if !state.dirty {
            return;
        }
        let cols = server.mutable.lock().await.cols;
        let lines = with_source_lines(
            render_assistant_lines(response, cols, false),
            assistant_index,
            MessageRole::Assistant,
        );
        let Some((offset, suffix)) = state.replace(lines, Instant::now()) else {
            return;
        };
        let start = match *response_start_line {
            Some(start) => start,
            None => {
                let start = server.mutable.lock().await.line_count;
                *response_start_line = Some(start);
                start
            }
        };
        server
            .send_render_event("assistant-render", turn, start + offset, suffix)
            .await;
    }

    async fn handle_client(server: Arc<Server>, stream: tokio::net::UnixStream) {
        let (reader, writer) = stream.into_split();
        let mut reader = BufReader::new(reader).lines();
        let (client_tx, mut client_rx) = mpsc::channel::<String>(128);

        let writer_task = tokio::spawn(async move {
            let mut writer = writer;
            while let Some(line) = client_rx.recv().await {
                if writer.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if writer.write_all(b"\n").await.is_err() {
                    break;
                }
            }
        });

        let mut event_rx = server.events.subscribe();
        let event_tx = client_tx.clone();
        let event_server = server.clone();
        let event_task = tokio::spawn(async move {
            loop {
                match event_rx.recv().await {
                    Ok(line) => {
                        if event_tx.send(line).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "Emacs client lagged; resyncing rendered session");
                        if resync_client_render(&event_server, &event_tx)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let ready = if server.btw {
            format!("(ready :protocol {PROTOCOL_VERSION})")
        } else {
            format!(
                "(ready :protocol {} :session {} :pid {} :socket {})",
                PROTOCOL_VERSION,
                sexp_quote(&server.current_session_id().await),
                std::process::id(),
                sexp_quote(server.socket_path.to_string_lossy().as_ref()),
            )
        };
        let _ = client_tx.send(ready).await;
        crate::startup_profile::mark("emacs:client_ready_sent");

        // A private connection channel keeps HTML and replies off the broadcast stream.
        let (html_tx, mut html_rx) = mpsc::channel::<html::Request>(1);
        let mut pending: Option<(u64, html::Request)> = None;
        let mut next_id = 0u64;
        let mut login = login::Connection::default();
        let mut side_chats = btw::Connection::default();
        loop {
            let line = tokio::select! {
                line = reader.next_line() => line,
                Some(req) = html_rx.recv() => {
                    if req.reply.is_closed() { continue; }
                    if pending.as_ref().is_some_and(|(_,old)| !old.reply.is_closed()) {
                        let _ = req.reply.send(Err("Wait for the current HTML request".into()));
                        continue;
                    }
                    next_id += 1;
                    let delay = req.capture_after_ms.map(|ms| format!(" :capture-after-ms {ms}")).unwrap_or_default();
                    let width = req.width.map(|cols| format!(" :width {cols}")).unwrap_or_default();
                    let title = req.title.as_deref().map(|s| format!(" :title {}", sexp_quote(s))).unwrap_or_default();
                    let event = format!("(event :type {} :request {next_id}{delay}{width}{title} :html {})", req.name, sexp_quote(&req.html));
                    if client_tx.send(event).await.is_err() {break;}
                    pending = Some((next_id,req));
                    continue;
                }
            };
            match line {
                Ok(Some(line)) => {
                    if line.trim().is_empty() {
                        continue;
                    }
                    match parse_command(&line) {
                        Ok(cmd)
                            if matches!(cmd.name.as_str(), "btw" | "btw-send" | "btw-close") =>
                        {
                            if let Err(e) = side_chats.handle(&server, &cmd, &client_tx).await {
                                send_error(&client_tx, request_arg(&cmd), &e.to_string()).await;
                            }
                        }
                        Ok(cmd) if !server.read_only && login::is_command(&cmd) => {
                            login
                                .handle(&cmd, &server.cfg, Some(&server), &client_tx)
                                .await;
                        }
                        Ok(cmd) if cmd.name == "html-result" => {
                            if let Some((id, _)) = &pending
                                && Some(*id) == u64_arg(&cmd, "request")
                            {
                                let (_, req) = pending.take().unwrap();
                                let result = match string_arg(&cmd, "result") {
                                    Some(text) if text.len() <= 32768 && !text.is_empty() => {
                                        Ok(html::Reply {
                                            text,
                                            png: string_arg(&cmd, "png"),
                                        })
                                    }
                                    _ => Err(string_arg(&cmd, "error")
                                        .unwrap_or_else(|| "Invalid HTML reply".into())),
                                };
                                let _ = req.reply.send(result);
                            }
                        }
                        Ok(cmd) => {
                            if cmd.name == "attach" && !server.read_only {
                                let mut clients = server.html_clients.lock().await;
                                clients.retain(|c| !c.same_channel(&html_tx));
                                if atom_arg(&cmd, "html").as_deref() == Some("t") {
                                    clients.push(html_tx.clone());
                                }
                            }
                            handle_command(server.clone(), cmd, &client_tx).await
                        }
                        Err(e) => {
                            let _ = client_tx
                                .send(format!("(error :message {})", sexp_quote(&e.to_string())))
                                .await;
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = client_tx
                        .send(format!("(error :message {})", sexp_quote(&e.to_string())))
                        .await;
                    break;
                }
            }
        }

        server
            .html_clients
            .lock()
            .await
            .retain(|c| !c.same_channel(&html_tx));
        server
            .track_clients
            .lock()
            .await
            .retain(|c| !c.same_channel(&client_tx));
        drop(side_chats);
        drop(html_rx);
        drop(pending);
        drop(login);
        event_task.abort();
        drop(client_tx);
        let _ = writer_task.await;
    }

    async fn handle_command(server: Arc<Server>, cmd: Command, out: &mpsc::Sender<String>) {
        if server.read_only
            && !matches!(
                cmd.name.as_str(),
                "hello"
                    | "attach"
                    | "render"
                    | "set-view"
                    | "list-sessions"
                    | "dismiss-attention"
                    | "status"
                    | "timing"
            )
        {
            send_error(
                out,
                request_arg(&cmd),
                "running subagent attachments are read-only",
            )
            .await;
            return;
        }
        let result = match cmd.name.as_str() {
            "hello" => handle_hello(&server, &cmd, out).await,
            "attach" | "render" => handle_attach(&server, &cmd, out).await,
            "set-view" => handle_set_view(&server, &cmd, out).await,
            "file-add" => handle_file_add(&server, &cmd, out).await,
            "file-drop" => handle_file_drop(&server, &cmd, out).await,
            "file-drop-all" => handle_file_drop_all(&server, &cmd, out).await,
            "file-list" => handle_file_list(&server, &cmd, out).await,
            "queue" | "rename" | "clear" | "undo" | "retry" | "history" | "mode"
            | "shell-command" | "mcp-login" | "mcp-logout" => {
                commands::handle(&server, &cmd, out).await
            }
            "prompt" => handle_prompt(server.clone(), &cmd, out).await,
            "track-check" if !server.btw => tracks::handle(&server, &cmd, out).await,
            "track-ack" | "track-retry" => tracks::handle_relay(&server, &cmd, out).await,
            "compact" => handle_compact(&server, &cmd, out).await,
            "rewind" => handle_rewind(&server, &cmd, out).await,
            "fork" => handle_fork(&server, &cmd, out).await,
            "redo" => handle_redo(&server, &cmd, out).await,
            "provider" => handle_provider(&server, &cmd, out).await,
            "model" => handle_model(&server, &cmd, out).await,
            "subagents" => handle_subagents(&server, &cmd, out).await,
            "subagent-provider" => handle_subagent_provider(&server, &cmd, out).await,
            "subagent-model" => handle_subagent_model(&server, &cmd, out).await,
            "subagent-models" => handle_subagent_models(&server, &cmd, out).await,
            "list-tools" | "tools" => handle_list_tools(&server, &cmd, out).await,
            "goal" => handle_goal(&server, &cmd, out).await,
            "mcp" => handle_mcp(&server, &cmd, out).await,
            "thinking" | "reasoning" => handle_thinking(&server, &cmd, out).await,
            "fast" => handle_fast(&server, &cmd, out).await,
            "loop-start" => handle_loop_start(server.clone(), &cmd, out).await,
            "loop-stop" => handle_loop_stop(&server, &cmd, out).await,
            "loop-status" => handle_loop_status(&server, &cmd, out).await,
            "abort" => handle_abort(&server, &cmd, out).await,
            "question-answer" => handle_question_answer(&server, &cmd, out).await,
            "permission-answer" => handle_permission_answer(&server, &cmd, out).await,
            "list-sessions" => handle_list_sessions(&cmd, out).await,
            "dismiss-attention" => handle_dismiss_attention(&server, &cmd, out).await,
            "status" => handle_status(&server, &cmd, out).await,
            "timing" => handle_timing(&server, &cmd, out).await,
            _ => Err(anyhow::anyhow!("unknown command '{}'", cmd.name)),
        };

        if let Err(e) = result {
            send_error(out, request_arg(&cmd), &e.to_string()).await;
        }
    }

    async fn handle_hello(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        if let Some(cols) = usize_arg(cmd, "cols") {
            server.mutable.lock().await.cols = cols.max(20);
        }
        let cols = server.mutable.lock().await.cols;
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :protocol {} :session {} :pid {} :cols {} :socket {}",
                PROTOCOL_VERSION,
                sexp_quote(&server.current_session_id().await),
                std::process::id(),
                cols,
                sexp_quote(server.socket_path.to_string_lossy().as_ref()),
            ),
        )
        .await;
        Ok(())
    }

    async fn handle_attach(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        const INITIAL_TAIL_LINES: usize = 800;
        const BACKFILL_CHUNK_LINES: usize = 400;

        crate::startup_profile::mark("emacs:attach_start");
        // Rendering an already-open session does not open it. A
        // user-initiated compaction leaves the session waiting for the user
        // and then asks for a fresh render, which must keep the mark.
        if cmd.name == "attach" {
            dismiss_attention_marker(server).await;
        }
        if let Some(cols) = usize_arg(cmd, "cols") {
            server.mutable.lock().await.cols = cols.max(20);
        }
        let cols = server.mutable.lock().await.cols;
        let lines = render_session_lines(server, cols).await;
        crate::startup_profile::mark("emacs:attach_rendered");
        let running = server.mutable.lock().await.running;
        if !running {
            server.mutable.lock().await.line_count = lines.len();
        }
        let session_id = server.current_session_id().await;
        if lines.len() <= INITIAL_TAIL_LINES {
            let seq = server.next_seq().await;
            send_lines_event(out, seq, &session_id, "session-render", 0, &lines).await?;
        } else {
            let split = lines.len() - INITIAL_TAIL_LINES;
            let seq = server.next_seq().await;
            send_lines_event(out, seq, &session_id, "session-render", 0, &lines[split..]).await?;
            crate::startup_profile::mark("emacs:attach_tail_sent");
            for start in (0..split).step_by(BACKFILL_CHUNK_LINES).rev() {
                let end = (start + BACKFILL_CHUNK_LINES).min(split);
                let seq = server.next_seq().await;
                send_lines_event(
                    out,
                    seq,
                    &session_id,
                    "session-prepend",
                    0,
                    &lines[start..end],
                )
                .await?;
            }
        }
        // Permission requests are live state, not part of the transcript.
        // Replay them only to this client when it attaches or renders again.
        let mut pending = {
            let mutable = server.mutable.lock().await;
            mutable
                .pending_permissions
                .iter()
                .filter(|(_, req)| !req.reply.is_closed())
                .map(|(&id, req)| (id, ask_event(id, req)))
                .collect::<Vec<_>>()
        };
        pending.sort_unstable_by_key(|(id, _)| *id);
        for (_, (event, fields)) in pending {
            out.send(server.event_form(event, fields).await).await?;
        }
        if cmd.name == "attach"
            && !server.read_only
            && server.cli.agent_role == crate::cli::AgentRole::Ordinary
            && atom_arg(cmd, "handoffs").as_deref() == Some("t")
        {
            {
                let mut clients = server.track_clients.lock().await;
                clients.retain(|c| !c.same_channel(out));
                clients.push(out.clone());
            }
            if !server.btw {
                tracks::replay(server, out).await?;
            }
        }
        crate::startup_profile::mark("emacs:attach_sent");
        spawn_session_latex_render(Arc::clone(server), cols);
        Ok(())
    }

    fn spawn_session_latex_render(server: Arc<Server>, cols: usize) {
        tokio::spawn(async move {
            let _render_guard = server.tool_render_lock.lock().await;
            let session = server.session.lock().await.clone();
            let options = MdOptions::ENABLE_STRIKETHROUGH
                | MdOptions::ENABLE_TABLES
                | MdOptions::ENABLE_TASKLISTS;
            if !session.messages.iter().any(|msg| {
                msg.role == MessageRole::Assistant
                    && !find_raw_latex_spans(&sanitize_output(&msg.content), options).is_empty()
            }) {
                return;
            }
            let context = server.context.lock().await.clone();
            let lines = render_session_lines_for(
                &session,
                &server.cli,
                &server.cfg,
                &context,
                cols,
                Some(&server),
                SessionRenderView::CompactWithLatex,
            )
            .await;
            let unchanged =
                {
                    let current = server.session.lock().await;
                    current.id == session.id
                        && current.messages.len() == session.messages.len()
                        && current.messages.iter().zip(&session.messages).all(
                            |(current, original)| {
                                current.role == original.role && current.content == original.content
                            },
                        )
                };
            if !unchanged || server.mutable.lock().await.running {
                return;
            }
            let latex_items = lines
                .iter()
                .flat_map(|line| line.latex.iter().cloned())
                .collect::<Vec<_>>();
            server
                .send_render_event("session-render", 0, 0, lines)
                .await;
            if !latex_items.is_empty() {
                server
                    .broadcast_event(
                        "latex-preview-ready",
                        format!(" :turn 0 :items {}", latex_items_to_sexp(&latex_items)),
                    )
                    .await;
            }
        });
    }

    async fn resync_client_render(
        server: &Arc<Server>,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let cols = server.mutable.lock().await.cols;
        let lines = render_session_lines(server, cols).await;
        let seq = server.next_seq().await;
        let session_id = server.current_session_id().await;
        send_lines_event(out, seq, &session_id, "session-render", 0, &lines).await
    }

    async fn send_lines_event(
        out: &mpsc::Sender<String>,
        seq: u64,
        session_id: &str,
        event_type: &str,
        replace_from: usize,
        lines: &[WireLine],
    ) -> anyhow::Result<()> {
        out.send(format!(
            "(event :seq {} :session {} :type {} :replace-from {} :lines {})",
            seq,
            sexp_quote(session_id),
            event_type,
            replace_from,
            lines_to_sexp(lines),
        ))
        .await?;
        Ok(())
    }

    async fn handle_set_view(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let cols = usize_arg(cmd, "cols").unwrap_or(DEFAULT_COLS).max(20);
        server.mutable.lock().await.cols = cols;
        send_ok(out, request_arg(cmd), format!(" :cols {}", cols)).await;
        Ok(())
    }

    async fn handle_file_add(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let raw_path = string_arg(cmd, "path")
            .or_else(|| string_arg(cmd, "file"))
            .context("file-add requires :path")?;
        let path = resolve_session_path(server, &raw_path).await;
        if !path.exists() {
            anyhow::bail!("file not found: {}", path.display());
        }
        if !path.is_file() {
            anyhow::bail!("not a file: {}", path.display());
        }

        let outcome = add_attachment_path(server, path).await?;
        send_ok(out, request_arg(cmd), outcome.fields()).await;
        Ok(())
    }

    async fn handle_file_drop(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let outcome = if let Some(index) = usize_arg(cmd, "index") {
            drop_attachment_index(server, index).await?
        } else {
            let raw_path = string_arg(cmd, "path")
                .or_else(|| string_arg(cmd, "file"))
                .context("file-drop requires :path or :index")?;
            let path = resolve_session_path(server, &raw_path).await;
            drop_attachment_path(server, path).await?
        };
        send_ok(out, request_arg(cmd), outcome.fields()).await;
        Ok(())
    }

    async fn handle_file_drop_all(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let files = {
            let mut context = server.context.lock().await;
            let count = context.extra_files.len();
            context.extra_files.clear();
            count
        };
        let media = clear_pending_media(server).await;
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :files {} :media {} :message {}",
                files,
                media,
                sexp_quote(&format!(
                    "dropped {files} file(s), {media} media attachment(s)"
                )),
            ),
        )
        .await;
        Ok(())
    }

    async fn handle_file_list(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let items = attachment_items(server).await;
        let total = items.len();
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :count {} :items {} :message {}",
                total,
                attachment_items_to_sexp(&items),
                sexp_quote(&attachment_list_message(&items)),
            ),
        )
        .await;
        Ok(())
    }

    async fn handle_provider(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        ensure_idle_for_switch(server, "provider").await?;
        let raw_provider = string_arg(cmd, "provider")
            .or_else(|| atom_arg(cmd, "provider"))
            .context("provider requires :provider")?;
        config::commands::validate_provider(&server.cfg, &raw_provider)?;
        let provider = config::commands::canonical_provider_name(&raw_provider);
        let model = if let Some((model, _)) =
            crate::provider::default_model_for_provider(&provider, &server.cfg)
        {
            model
        } else {
            let session = server.session.lock().await;
            session.model.to_string()
        };
        let session_id = {
            let session = server.session.lock().await;
            session.id.clone()
        };

        let client = crate::provider::create_client(
            &provider,
            server.cli.api_key.as_deref(),
            &server.cfg.custom_providers_map(),
            server.cfg.api_keys.as_ref(),
            Some(session_id.as_str()),
        )?;

        ensure_idle_for_switch(server, "provider").await?;
        {
            let mut current = server.client.lock().await;
            *current = client.clone();
        }
        update_session_provider_model(server, &provider, &model).await?;
        clear_unsupported_reasoning_effort(server).await;
        sync_subagent_with_main(server, &client, &provider, &model).await;

        let message = format!("switched to provider: {provider} (model: {model})");
        let effort = server.mutable.lock().await.reasoning_effort.clone();
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :provider {} :model {}{}{} :message {}",
                sexp_quote(&provider),
                sexp_quote(&model),
                reasoning_effort_fields(&provider, &model, effort.as_deref()),
                fast_mode_fields(&*server.session.lock().await, &server.cfg),
                sexp_quote(&message),
            ),
        )
        .await;
        Ok(())
    }

    fn fast_mode_fields(session: &Session, cfg: &Config) -> String {
        format!(
            " :fast-mode-available {} :fast-mode {}",
            if session.fast_mode_available() {
                "t"
            } else {
                "nil"
            },
            if session.fast_mode_available() && session.fast_mode_requested(cfg) {
                "t"
            } else {
                "nil"
            },
        )
    }

    async fn handle_fast(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let action = string_arg(cmd, "state")
            .or_else(|| atom_arg(cmd, "state"))
            .unwrap_or_else(|| "toggle".to_string());
        if action != "status" {
            ensure_idle_for_switch(server, "Fast mode").await?;
        }
        let (changed, fields, message) = {
            let mut session = server.session.lock().await;
            let previous = session.service_tier;
            let changed = session.update_fast_mode(&action, &server.cfg)?;
            if changed
                && !server.cli.no_session
                && let Err(error) = crate::session::storage::save_session(&session)
            {
                session.service_tier = previous;
                return Err(error);
            }
            (
                changed,
                fast_mode_fields(&session, &server.cfg),
                session.fast_mode_message(&server.cfg),
            )
        };
        if changed {
            server.update_meta_from_session().await;
            server.broadcast_event("fast-mode", fields.clone()).await;
        }
        send_ok(
            out,
            request_arg(cmd),
            format!("{} :message {}", fields, sexp_quote(message)),
        )
        .await;
        Ok(())
    }

    async fn handle_thinking(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        ensure_idle_for_switch(server, "thinking").await?;
        let level = string_arg(cmd, "level")
            .or_else(|| atom_arg(cmd, "level"))
            .unwrap_or_else(|| "toggle".to_string());
        if crate::provider::effort_for_request(&level).is_some() {
            let mut mutable = server.mutable.lock().await;
            let (provider, model) = current_provider_model(server).await;
            let Some(effort) =
                crate::provider::normalize_reasoning_effort_value(&provider, &model, &level)
            else {
                anyhow::bail!("reasoning effort '{level}' is not supported by {provider}/{model}");
            };
            mutable.reasoning_effort = Some(CompactString::new(effort.clone()));
            let label = thinking_label(mutable.reasoning_enabled);
            let effort = mutable
                .reasoning_effort
                .clone()
                .unwrap_or_else(|| effort.into());
            let effort = effort.as_str();
            {
                let mut session = server.session.lock().await;
                session.reasoning_effort = Some(CompactString::new(effort));
                if !server.cli.no_session {
                    crate::session::storage::save_session(&session)?;
                }
            }
            send_ok(
                out,
                request_arg(cmd),
                format!(
                    " :thinking {}{} :message {}",
                    sexp_quote(label),
                    reasoning_effort_fields(&provider, &model, Some(effort)),
                    sexp_quote(&format!("reasoning effort: {effort}")),
                ),
            )
            .await;
            return Ok(());
        }
        let enabled = match level.as_str() {
            "on" | "true" | "t" | "enabled" => true,
            "off" | "false" | "nil" | "disabled" => false,
            "toggle" => !server.mutable.lock().await.reasoning_enabled,
            other => anyhow::bail!(
                "unknown thinking level '{}'; use on, off, none, minimal, low, medium, high, xhigh, or max",
                other
            ),
        };
        server.mutable.lock().await.reasoning_enabled = enabled;
        {
            let mut session = server.session.lock().await;
            session.reasoning_enabled = enabled;
            if !server.cli.no_session {
                crate::session::storage::save_session(&session)?;
            }
        }
        let label = thinking_label(enabled);
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :thinking {} :message {}",
                sexp_quote(label),
                sexp_quote(&format!("thinking: {label}")),
            ),
        )
        .await;
        Ok(())
    }

    async fn handle_goal(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        use crate::agent::tools::goal::GOAL;

        if atom_arg(cmd, "action").as_deref() == Some("clear") {
            crate::agent::tools::goal::clear_goal_state();
            if !server.cli.no_session {
                let session = server.session.lock().await;
                crate::session::storage::save_session(&session)?;
            }
            send_ok(
                out,
                request_arg(cmd),
                format!(" :goal-active nil :message {}", sexp_quote("goal cleared")),
            )
            .await;
            return Ok(());
        }

        let message = {
            let goal = GOAL.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(goal) = goal {
                let verdict = goal
                    .evaluator_status
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| format!(" [{}]", s.trim()))
                    .unwrap_or_default();
                let mut lines = vec![format!(
                    "goal: {} ({}){}",
                    goal.content, goal.status, verdict
                )];
                if let Some(evidence) = goal.evidence.as_deref().filter(|s| !s.trim().is_empty()) {
                    lines.push(format!("  evidence: {}", evidence.trim()));
                }
                lines.join("\n")
            } else {
                "no goal".to_string()
            }
        };
        send_ok(
            out,
            request_arg(cmd),
            format!(" :goal-active t :message {}", sexp_quote(&message)),
        )
        .await;
        Ok(())
    }

    async fn handle_list_tools(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let mut tools = builtin_tool_names(&server.cfg);
        if !server.read_only && !server.cli.resolve_no_tools(&server.cfg) {
            match server.cli.agent_role {
                crate::cli::AgentRole::Ordinary => tools.push("track_propose"),
                crate::cli::AgentRole::Personal => tools.extend([
                    "track_create",
                    "track_history",
                    "track_list",
                    "track_update",
                ]),
            }
            tools.sort_unstable();
        }
        let lines = std::iter::once("Built-in tools:".to_string())
            .chain(tools.iter().map(|name| format!("  - {name}")))
            .collect::<Vec<_>>()
            .join("\n");
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :count {} :tools {} :message {}",
                tools.len(),
                string_list_to_sexp(&tools),
                sexp_quote(&lines),
            ),
        )
        .await;
        Ok(())
    }

    fn builtin_tool_names(_cfg: &Config) -> Vec<&'static str> {
        let mut tools = vec![
            "read",
            "write",
            "edit",
            "bash",
            "shell",
            "grep",
            "find_files",
            "list_dir",
            "todo_write",
            "goal_update",
        ];
        #[cfg(feature = "subagents")]
        if crate::extras::subagents::is_enabled() {
            tools.push("task");
        }
        tools.sort_unstable();
        tools
    }

    fn string_list_to_sexp<T: AsRef<str>>(items: &[T]) -> String {
        format!(
            "({})",
            items
                .iter()
                .map(|item| sexp_quote(item.as_ref()))
                .collect::<Vec<_>>()
                .join(" ")
        )
    }

    fn reasoning_effort_fields(provider: &str, model: &str, effort: Option<&str>) -> String {
        let efforts = crate::provider::supported_reasoning_efforts(provider, model);
        format!(
            " :reasoning-effort-supported {} :reasoning-effort {} :reasoning-efforts {}",
            if efforts.is_empty() { "nil" } else { "t" },
            effort.map(sexp_quote).unwrap_or_else(|| "nil".to_string()),
            string_list_to_sexp(&efforts),
        )
    }

    async fn handle_mcp(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        #[cfg(not(feature = "mcp"))]
        {
            send_ok(
                out,
                request_arg(cmd),
                format!(" :message {}", sexp_quote("MCP support not enabled")),
            )
            .await;
            return Ok(());
        }

        #[cfg(feature = "mcp")]
        {
            let Some(configs) = server.cfg.mcp_servers.as_ref() else {
                send_ok(
                    out,
                    request_arg(cmd),
                    format!(" :message {}", sexp_quote("no MCP servers configured")),
                )
                .await;
                return Ok(());
            };
            if configs.is_empty() {
                send_ok(
                    out,
                    request_arg(cmd),
                    format!(" :message {}", sexp_quote("no MCP servers configured")),
                )
                .await;
                return Ok(());
            }

            let mut guard = server.mcp_manager.lock().await;
            if guard.is_none() {
                *guard = Some(crate::extras::mcp::McpClientManager::connect_all(configs).await);
            }
            let Some(manager) = guard.as_ref() else {
                return Ok(());
            };
            if manager.handles.is_empty() {
                send_ok(
                    out,
                    request_arg(cmd),
                    format!(" :message {}", sexp_quote("no MCP servers connected")),
                )
                .await;
                return Ok(());
            }

            let mut lines = vec!["MCP servers:".to_string()];
            for handle in &manager.handles {
                match handle.list_tools().await {
                    Ok(tools) => {
                        lines.push(format!("{}: {} tool(s)", handle.server_name, tools.len()));
                        for tool in tools {
                            let description = tool.description.unwrap_or_default();
                            if description.is_empty() {
                                lines.push(format!("  - {}", tool.name));
                            } else {
                                lines.push(format!("  - {} — {}", tool.name, description));
                            }
                        }
                    }
                    Err(e) => {
                        lines.push(format!("{}: failed to list tools: {e}", handle.server_name))
                    }
                }
            }
            send_ok(
                out,
                request_arg(cmd),
                format!(" :message {}", sexp_quote(&lines.join("\n"))),
            )
            .await;
            Ok(())
        }
    }

    async fn handle_model(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        ensure_idle_for_switch(server, "model").await?;
        let model = string_arg(cmd, "model")
            .or_else(|| atom_arg(cmd, "model"))
            .context("model requires :model")?;
        if model.trim().is_empty() {
            anyhow::bail!("model cannot be empty");
        }
        let provider = {
            let session = server.session.lock().await;
            session.provider.to_string()
        };
        update_session_provider_model(server, &provider, &model).await?;
        clear_unsupported_reasoning_effort(server).await;
        let client = server.client.lock().await.clone();
        sync_subagent_with_main(server, &client, &provider, &model).await;

        let message = format!("switched to model: {model}");
        let effort = server.mutable.lock().await.reasoning_effort.clone();
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :provider {} :model {}{}{} :message {}",
                sexp_quote(&provider),
                sexp_quote(&model),
                reasoning_effort_fields(&provider, &model, effort.as_deref()),
                fast_mode_fields(&*server.session.lock().await, &server.cfg),
                sexp_quote(&message),
            ),
        )
        .await;
        Ok(())
    }

    #[cfg(feature = "subagents")]
    async fn handle_subagents(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        ensure_idle_for_switch(server, "subagents").await?;
        let enabled = match string_arg(cmd, "state")
            .or_else(|| atom_arg(cmd, "state"))
            .as_deref()
        {
            Some("on") => true,
            Some("off") => false,
            _ => anyhow::bail!("subagents requires :state on or off"),
        };
        crate::extras::subagents::set_enabled(enabled);
        {
            let mut session = server.session.lock().await;
            session.subagents_enabled = Some(enabled);
            if !server.cli.no_session {
                crate::session::storage::save_session(&session)?;
            }
        }
        server.update_meta_from_session().await;
        let message = format!("subagents: {}", if enabled { "on" } else { "off" });
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :subagents-enabled {} :message {}",
                if enabled { "t" } else { "nil" },
                sexp_quote(&message),
            ),
        )
        .await;
        Ok(())
    }

    #[cfg(not(feature = "subagents"))]
    async fn handle_subagents(
        _server: &Arc<Server>,
        _cmd: &Command,
        _out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("subagents support not enabled")
    }

    #[cfg(feature = "subagents")]
    async fn handle_subagent_provider(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        use crate::extras::subagents;

        ensure_idle_for_switch(server, "subagent provider").await?;
        let raw_provider = string_arg(cmd, "provider")
            .or_else(|| atom_arg(cmd, "provider"))
            .context("subagent-provider requires :provider")?;
        config::commands::validate_provider(&server.cfg, &raw_provider)?;
        let provider = config::commands::canonical_provider_name(&raw_provider);
        let model = crate::provider::default_model_for_provider(&provider, &server.cfg)
            .map(|(model, _)| model)
            .or_else(|| subagents::current_provider_model().map(|(_, model)| model))
            .context("subagent provider has no default model; set subagent model first")?;

        let client = crate::provider::create_client(
            &provider,
            server.cli.api_key.as_deref(),
            &server.cfg.custom_providers_map(),
            server.cfg.api_keys.as_ref(),
            None,
        )?;

        ensure_idle_for_switch(server, "subagent provider").await?;
        subagents::set_client_and_model(client, provider.clone(), model.clone());
        subagents::set_model_options(vec![subagents::ModelOption {
            name: model.clone(),
            provider: provider.clone(),
            model: model.clone(),
        }]);
        subagents::mark_runtime_model_override();

        let message = format!("switched subagent provider: {provider} (model: {model})");
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :subagent-provider {} :subagent-model {} :message {}",
                sexp_quote(&provider),
                sexp_quote(&model),
                sexp_quote(&message),
            ),
        )
        .await;
        Ok(())
    }

    #[cfg(not(feature = "subagents"))]
    async fn handle_subagent_provider(
        _server: &Arc<Server>,
        _cmd: &Command,
        _out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("subagents support not enabled")
    }

    #[cfg(feature = "subagents")]
    async fn handle_subagent_model(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        use crate::extras::subagents;

        ensure_idle_for_switch(server, "subagent model").await?;
        let model = string_arg(cmd, "model")
            .or_else(|| atom_arg(cmd, "model"))
            .context("subagent-model requires :model")?;
        if model.trim().is_empty() {
            anyhow::bail!("subagent model cannot be empty");
        }

        let (provider, _) = if let Some(current) = subagents::current_provider_model() {
            current
        } else {
            let session = server.session.lock().await;
            (session.provider.to_string(), session.model.to_string())
        };

        let client = crate::provider::create_client(
            &provider,
            server.cli.api_key.as_deref(),
            &server.cfg.custom_providers_map(),
            server.cfg.api_keys.as_ref(),
            None,
        )?;

        ensure_idle_for_switch(server, "subagent model").await?;
        subagents::set_client_and_model(client, provider.clone(), model.clone());
        subagents::set_model_options(vec![subagents::ModelOption {
            name: model.clone(),
            provider: provider.clone(),
            model: model.clone(),
        }]);
        subagents::mark_runtime_model_override();

        let message = format!("switched subagent model: {model}");
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :subagent-provider {} :subagent-model {} :message {}",
                sexp_quote(&provider),
                sexp_quote(&model),
                sexp_quote(&message),
            ),
        )
        .await;
        Ok(())
    }

    #[cfg(feature = "subagents")]
    async fn handle_subagent_models(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        use crate::extras::subagents;

        ensure_idle_for_switch(server, "subagent models").await?;
        let models = string_list_arg(cmd, "models").context("subagent-models requires :models")?;
        let fallback_provider = subagents::current_provider_model()
            .map(|(provider, _)| provider)
            .unwrap_or_else(|| config::commands::default_provider_name(&server.cfg));
        let options =
            subagents::resolve_named_model_options(&server.cfg, &fallback_provider, &models);
        let default = options
            .first()
            .context("at least one subagent model is required")?;
        let client = crate::provider::create_client(
            &default.provider,
            server.cli.api_key.as_deref(),
            &server.cfg.custom_providers_map(),
            server.cfg.api_keys.as_ref(),
            None,
        )?;
        let provider = default.provider.clone();
        let model = default.model.clone();
        ensure_idle_for_switch(server, "subagent models").await?;
        subagents::set_client_and_model(client, provider.clone(), model.clone());
        subagents::set_model_options(options);
        subagents::mark_runtime_model_override();
        let model_list = format!(
            "({})",
            models
                .iter()
                .map(|model| sexp_quote(model))
                .collect::<Vec<_>>()
                .join(" ")
        );
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :subagent-provider {} :subagent-model {} :subagent-models {} :message {}",
                sexp_quote(&provider),
                sexp_quote(&model),
                model_list,
                sexp_quote(&format!("permitted subagent models: {}", models.join(", "))),
            ),
        )
        .await;
        Ok(())
    }

    #[cfg(not(feature = "subagents"))]
    async fn handle_subagent_models(
        _server: &Arc<Server>,
        _cmd: &Command,
        _out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("subagents support not enabled")
    }

    #[cfg(not(feature = "subagents"))]
    async fn handle_subagent_model(
        _server: &Arc<Server>,
        _cmd: &Command,
        _out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("subagents support not enabled")
    }

    async fn ensure_idle_for_switch(server: &Arc<Server>, kind: &str) -> anyhow::Result<()> {
        let mutable = server.mutable.lock().await;
        if mutable.running {
            anyhow::bail!("cannot switch {kind} while a prompt is running");
        }
        #[cfg(feature = "loop")]
        if mutable
            .loop_state
            .as_ref()
            .map(|state| state.active)
            .unwrap_or(false)
        {
            anyhow::bail!("cannot switch {kind} while a loop is active");
        }
        Ok(())
    }

    async fn update_session_provider_model(
        server: &Arc<Server>,
        provider: &str,
        model: &str,
    ) -> anyhow::Result<()> {
        crate::model_discovery::prepare_capabilities(
            provider,
            server.cli.api_key.as_deref(),
            &server.cfg,
        )
        .await;
        crate::agent::model_caps::install_model_policy(provider, model);
        {
            let mut session = server.session.lock().await;
            session.provider = CompactString::new(provider);
            session.model = CompactString::new(model);
            session.update_context_window(server.cfg.resolve_context_window(provider, model));
            apply_quick_model_costs(&mut session, &server.cfg, provider, model);
            session.reset_calibration();
            session.updated_at = CompactString::new(chrono::Utc::now().to_rfc3339());
            if !server.cli.no_session {
                crate::session::storage::save_session(&session)?;
            }
        }
        server.update_meta_from_session().await;
        Ok(())
    }

    async fn handle_fork(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !server.cli.no_session,
            "fork requires session persistence; --no-session is active"
        );
        let before = if cmd.args.contains_key("index") {
            Some(usize_arg(cmd, "index").context("fork :index must be a nonnegative integer")?)
        } else {
            None
        };
        let (fork, draft, files) = {
            // Keep the idle check and snapshot together. A second client must not
            // start a turn between the check and the copy.
            let mutable = server.mutable.lock().await;
            anyhow::ensure!(
                !mutable.running,
                "cannot fork while an agent turn is running"
            );
            #[cfg(feature = "loop")]
            anyhow::ensure!(
                !mutable
                    .loop_state
                    .as_ref()
                    .is_some_and(|state| state.active),
                "cannot fork while a loop is active"
            );
            let session = server.session.lock().await;
            let fork = crate::session::fork::save(&session, before)?;
            let draft = before.map(|index| session.messages[index].content.to_string());
            let files = before
                .into_iter()
                .flat_map(|index| &session.messages[index].attachments)
                .map(|attachment| {
                    sexp_quote(
                        &crate::session::storage::media_dir(&fork.id)
                            .join(attachment.stored_name.as_str())
                            .to_string_lossy(),
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            (fork, draft, files)
        };
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :fork-session {} :fork-title {} :fork-cwd {} :fork-text {} :fork-files ({})",
                sexp_quote(&fork.id),
                sexp_quote(&fork.title()),
                sexp_quote(&fork.working_dir),
                draft
                    .as_deref()
                    .map(sexp_quote)
                    .unwrap_or_else(|| "nil".to_string()),
                files,
            ),
        )
        .await;
        Ok(())
    }

    fn apply_quick_model_costs(session: &mut Session, cfg: &Config, provider: &str, model: &str) {
        let qm = config::quick_models_map(cfg);
        if let Some(q) = qm
            .values()
            .find(|q| q.provider.as_str() == provider && q.model.as_str() == model)
        {
            session.input_token_cost = q.input_token_cost;
            session.output_token_cost = q.output_token_cost;
        } else {
            session.input_token_cost = 0.0;
            session.output_token_cost = 0.0;
        }
    }

    #[cfg(feature = "subagents")]
    async fn sync_subagent_with_main(
        server: &Arc<Server>,
        client: &AnyClient,
        provider: &str,
        model: &str,
    ) {
        use crate::extras::subagents;

        if server.cfg.subagent_model.is_some()
            || server.cfg.subagent_models.is_some()
            || !subagents::follows_main_model()
        {
            return;
        }

        let sub_provider = server
            .cfg
            .subagent_provider
            .as_deref()
            .unwrap_or(provider)
            .to_string();
        let sub_model = server
            .cfg
            .subagent_model
            .as_deref()
            .unwrap_or(model)
            .to_string();

        if sub_provider == client.provider_name() {
            subagents::set_client_and_model(
                client.clone(),
                sub_provider.clone(),
                sub_model.clone(),
            );
            subagents::set_model_options(vec![subagents::ModelOption {
                name: sub_model.clone(),
                provider: sub_provider,
                model: sub_model,
            }]);
            return;
        }

        match crate::provider::create_client(
            &sub_provider,
            server.cli.api_key.as_deref(),
            &server.cfg.custom_providers_map(),
            server.cfg.api_keys.as_ref(),
            None,
        ) {
            Ok(client) => {
                subagents::set_client_and_model(client, sub_provider.clone(), sub_model.clone());
                subagents::set_model_options(vec![subagents::ModelOption {
                    name: sub_model.clone(),
                    provider: sub_provider,
                    model: sub_model,
                }]);
            }
            Err(e) => tracing::warn!(
                "Could not propagate Emacs provider/model switch to subagent provider '{}' ({}); keeping previous subagent config",
                sub_provider,
                e,
            ),
        }
    }

    #[cfg(not(feature = "subagents"))]
    async fn sync_subagent_with_main(
        _server: &Arc<Server>,
        _client: &AnyClient,
        _provider: &str,
        _model: &str,
    ) {
    }

    async fn resolve_session_path(server: &Arc<Server>, raw_path: &str) -> PathBuf {
        let path = PathBuf::from(raw_path);
        if path.is_absolute() {
            path
        } else {
            let cwd = {
                let session = server.session.lock().await;
                PathBuf::from(session.working_dir.as_str())
            };
            cwd.join(path)
        }
    }

    async fn add_attachment_path(
        server: &Arc<Server>,
        path: PathBuf,
    ) -> anyhow::Result<AttachmentOutcome> {
        let canonical = path.canonicalize().unwrap_or(path);

        #[cfg(feature = "multimodal")]
        if crate::extras::multimodal::detect_media(&canonical).is_some() {
            let attachment = crate::extras::multimodal::load_attachment(&canonical)
                .with_context(|| format!("failed to load media: {}", canonical.display()))?;
            let bytes = attachment.size() as u64;
            let (kind, mime) = media_kind_mime(&attachment);
            let mime = mime.to_string();
            {
                let mut session = server.session.lock().await;
                session.pending_media.push(attachment);
            }
            return Ok(AttachmentOutcome {
                kind,
                path: canonical.clone(),
                bytes,
                mime: Some(mime),
                message: format!(
                    "attached {kind}: {} ({})",
                    canonical.display(),
                    format_bytes(bytes as usize)
                ),
            });
        }

        let bytes = std::fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
        let already_added = {
            let mut context = server.context.lock().await;
            if context.extra_files.contains(&canonical) {
                true
            } else {
                context.extra_files.push(canonical.clone());
                false
            }
        };
        Ok(AttachmentOutcome {
            kind: "context-file",
            path: canonical.clone(),
            bytes,
            mime: None,
            message: if already_added {
                format!("already attached: {}", canonical.display())
            } else {
                format!(
                    "attached file: {} ({})",
                    canonical.display(),
                    format_bytes(bytes as usize)
                )
            },
        })
    }

    async fn drop_attachment_path(
        server: &Arc<Server>,
        path: PathBuf,
    ) -> anyhow::Result<AttachmentOutcome> {
        let canonical = path.canonicalize().unwrap_or(path);
        let bytes = std::fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
        {
            let mut context = server.context.lock().await;
            if let Some(index) = context
                .extra_files
                .iter()
                .position(|item| item == &canonical)
            {
                context.extra_files.remove(index);
                return Ok(AttachmentOutcome {
                    kind: "context-file",
                    path: canonical.clone(),
                    bytes,
                    mime: None,
                    message: format!("dropped file: {}", canonical.display()),
                });
            }
        }

        #[cfg(feature = "multimodal")]
        {
            let mut session = server.session.lock().await;
            if let Some(index) = session
                .pending_media
                .iter()
                .position(|item| item.path() == canonical.as_path())
            {
                let attachment = session.pending_media.remove(index);
                let (kind, mime) = media_kind_mime(&attachment);
                return Ok(AttachmentOutcome {
                    kind,
                    path: canonical.clone(),
                    bytes: attachment.size() as u64,
                    mime: Some(mime.to_string()),
                    message: format!("dropped {kind}: {}", canonical.display()),
                });
            }
        }

        anyhow::bail!("not attached: {}", canonical.display())
    }

    async fn drop_attachment_index(
        server: &Arc<Server>,
        index: usize,
    ) -> anyhow::Result<AttachmentOutcome> {
        let context_count = server.context.lock().await.extra_files.len();
        if index < context_count {
            let path = {
                let mut context = server.context.lock().await;
                context.extra_files.remove(index)
            };
            let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            return Ok(AttachmentOutcome {
                kind: "context-file",
                path: path.clone(),
                bytes,
                mime: None,
                message: format!("dropped file: {}", path.display()),
            });
        }

        #[cfg(feature = "multimodal")]
        {
            let media_index = index.saturating_sub(context_count);
            let mut session = server.session.lock().await;
            if media_index < session.pending_media.len() {
                let attachment = session.pending_media.remove(media_index);
                let (kind, mime) = media_kind_mime(&attachment);
                return Ok(AttachmentOutcome {
                    kind,
                    path: attachment.path().to_path_buf(),
                    bytes: attachment.size() as u64,
                    mime: Some(mime.to_string()),
                    message: format!("dropped {kind}: {}", attachment.path().display()),
                });
            }
        }

        anyhow::bail!("no attachment at index {index}")
    }

    async fn clear_pending_media(server: &Arc<Server>) -> usize {
        #[cfg(feature = "multimodal")]
        {
            let mut session = server.session.lock().await;
            let count = session.pending_media.len();
            session.pending_media.clear();
            count
        }
        #[cfg(not(feature = "multimodal"))]
        {
            let _ = server;
            0
        }
    }

    async fn attachment_items(server: &Arc<Server>) -> Vec<AttachmentItem> {
        let mut items = Vec::new();
        {
            let context = server.context.lock().await;
            for path in &context.extra_files {
                let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                items.push(AttachmentItem {
                    index: items.len(),
                    kind: "context-file",
                    path: path.clone(),
                    bytes,
                    mime: None,
                });
            }
        }
        #[cfg(feature = "multimodal")]
        {
            let session = server.session.lock().await;
            for media in &session.pending_media {
                let (kind, mime) = media_kind_mime(media);
                items.push(AttachmentItem {
                    index: items.len(),
                    kind,
                    path: media.path().to_path_buf(),
                    bytes: media.size() as u64,
                    mime: Some(mime.to_string()),
                });
            }
        }
        items
    }

    fn attachment_list_message(items: &[AttachmentItem]) -> String {
        if items.is_empty() {
            return "no attached files".to_string();
        }
        items
            .iter()
            .map(|item| {
                let mime = item
                    .mime
                    .as_deref()
                    .map(|mime| format!(", {mime}"))
                    .unwrap_or_default();
                format!(
                    "{}:{} {} ({}{})",
                    item.index,
                    item.kind,
                    item.path.display(),
                    format_bytes(item.bytes as usize),
                    mime,
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    #[cfg(feature = "multimodal")]
    fn media_kind_mime(
        attachment: &crate::extras::multimodal::MediaAttachment,
    ) -> (&'static str, &str) {
        match attachment {
            crate::extras::multimodal::MediaAttachment::Image { mime, .. } => {
                ("image", mime.as_str())
            }
            crate::extras::multimodal::MediaAttachment::Audio { mime, .. } => {
                ("audio", mime.as_str())
            }
            crate::extras::multimodal::MediaAttachment::Document { mime, .. } => {
                ("document", mime.as_str())
            }
        }
    }

    async fn handle_prompt(
        server: Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let text = string_arg(cmd, "text").context("prompt requires :text")?;
        anyhow::ensure!(!text.trim().is_empty(), "prompt must not be empty");
        let mut state = server.mutable.lock().await;
        if state.running {
            // Prompt-only clients retain their original fail-if-busy contract.
            if atom_arg(cmd, "queue").as_deref() == Some("t")
                && let Some(queue) = &mut state.queue
            {
                anyhow::ensure!(queue.len() < 64, "prompt queue is full");
                queue.push_back(text);
                let size = queue.len();
                drop(state);
                send_ok(
                    out,
                    request_arg(cmd),
                    format!(" :queued {size} :message \"queued #{size}\""),
                )
                .await;
                return Ok(());
            }
            anyhow::bail!("agent is already running");
        }
        #[cfg(feature = "loop")]
        if state.loop_state.as_ref().is_some_and(|ls| ls.active) {
            anyhow::bail!("loop is active; stop it before sending a one-off prompt");
        }
        let turn = start_prompt(&server, &mut state, text, None);
        drop(state);
        server.update_meta_from_session().await;
        dismiss_attention_marker(&server).await;
        send_ok(out, request_arg(cmd), format!(" :turn {}", turn)).await;
        Ok(())
    }

    #[cfg(feature = "loop")]
    async fn handle_loop_start(
        server: Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let prompt = string_arg(cmd, "prompt")
            .or_else(|| string_arg(cmd, "text"))
            .context("loop-start requires :prompt")?;
        if prompt.trim().is_empty() {
            anyhow::bail!("loop-start requires a non-empty :prompt");
        }

        let plan_file = string_arg(cmd, "plan")
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(crate::extras::r#loop::DEFAULT_PLAN_FILENAME));
        let max_iterations = u64_arg(cmd, "max").map(|value| value as u32);
        let run_cmd = string_arg(cmd, "run").filter(|value| !value.trim().is_empty());

        let (turn, iteration_prompt, fields) = {
            let mut mutable = server.mutable.lock().await;
            if mutable.running {
                anyhow::bail!("agent is already running");
            }
            if mutable.loop_state.as_ref().is_some_and(|ls| ls.active) {
                anyhow::bail!("loop is already active");
            }

            let mut loop_state =
                crate::extras::r#loop::LoopState::new(prompt, plan_file, max_iterations, run_cmd);
            loop_state.iteration = 1;
            let iteration_prompt = loop_state.build_prompt();
            let fields = loop_fields(&loop_state);

            mutable.loop_state = Some(loop_state);
            mutable.running = true;
            mutable.turn = mutable.turn.saturating_add(1);
            (mutable.turn, iteration_prompt, fields)
        };

        dismiss_attention_marker(&server).await;
        server
            .broadcast_event("loop-started", format!(" :turn {}{}", turn, fields))
            .await;
        server
            .broadcast_event("loop-iteration", format!(" :turn {}{}", turn, fields))
            .await;
        let run_server = server.clone();
        let task = tokio::spawn(run_loop(run_server, iteration_prompt, turn));
        set_driver_abort_handle(&server, turn, task.abort_handle()).await;
        send_ok(out, request_arg(cmd), format!(" :turn {}{}", turn, fields)).await;
        Ok(())
    }

    #[cfg(not(feature = "loop"))]
    async fn handle_loop_start(
        _server: Arc<Server>,
        _cmd: &Command,
        _out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("loop support is not enabled in this build")
    }

    async fn handle_loop_stop(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let stopped = stop_loop_state(server, true).await;
        send_ok(
            out,
            request_arg(cmd),
            format!(" :stopped {}", bool_atom(stopped)),
        )
        .await;
        Ok(())
    }

    #[cfg(feature = "loop")]
    async fn handle_loop_status(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let fields = {
            let mutable = server.mutable.lock().await;
            match mutable.loop_state.as_ref() {
                Some(loop_state) => loop_fields(loop_state),
                None => " :active nil".to_string(),
            }
        };
        send_ok(out, request_arg(cmd), fields).await;
        Ok(())
    }

    #[cfg(not(feature = "loop"))]
    async fn handle_loop_status(
        _server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        send_ok(out, request_arg(cmd), " :active nil".to_string()).await;
        Ok(())
    }

    async fn handle_rewind(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let message_index = usize_arg(cmd, "index").context("rewind requires :index")?;
        let (message_count, text) = {
            let mutable = server.mutable.lock().await;
            if mutable.running {
                anyhow::bail!("cannot rewind while an agent turn is running");
            }
            #[cfg(feature = "loop")]
            if mutable.loop_state.as_ref().is_some_and(|ls| ls.active) {
                anyhow::bail!("cannot rewind while a loop is active");
            }
            let mut session = server.session.lock().await;
            let msg = session
                .messages
                .get(message_index)
                .filter(|msg| msg.role == MessageRole::User)
                .ok_or_else(|| anyhow::anyhow!("rewind target must be a user message"))?;
            let text = msg.content.to_string();
            session.rewind_to(message_index);
            if !server.cli.no_session {
                crate::session::storage::save_session(&session)?;
            }
            (session.messages.len(), text)
        };
        let cols = server.mutable.lock().await.cols;
        let lines = render_session_lines(server, cols).await;
        server
            .send_render_event("session-render", 0, 0, lines)
            .await;
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :index {} :messages {} :text {} :message {}",
                message_index,
                message_count,
                sexp_quote(&text),
                sexp_quote(&format!("rewound to message {message_index}")),
            ),
        )
        .await;
        Ok(())
    }

    async fn handle_redo(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let restored = {
            let mutable = server.mutable.lock().await;
            if mutable.running {
                anyhow::bail!("cannot redo while an agent turn is running");
            }
            let mut session = server.session.lock().await;
            let restored = session.redo();
            if restored && !server.cli.no_session {
                crate::session::storage::save_session(&session)?;
            }
            restored
        };
        if restored {
            let cols = server.mutable.lock().await.cols;
            let lines = render_session_lines(server, cols).await;
            server
                .send_render_event("session-render", 0, 0, lines)
                .await;
        }
        send_ok(
            out,
            request_arg(cmd),
            format!(
                " :restored {} :message {}",
                bool_atom(restored),
                sexp_quote(if restored {
                    "restored the last rewind"
                } else {
                    "nothing to redo"
                }),
            ),
        )
        .await;
        Ok(())
    }

    async fn handle_compact(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let turn = {
            let mut mutable = server.mutable.lock().await;
            if mutable.running {
                anyhow::bail!("cannot compact while an agent turn is running");
            }
            mutable.running = true;
            mutable.turn = mutable.turn.saturating_add(1);
            mutable.turn
        };
        dismiss_attention_marker(server).await;
        if let Some(ss) = server.status_signals.as_ref() {
            ss.send_start();
        }
        server
            .broadcast_event("compact-started", format!(" :turn {}", turn))
            .await;

        let instructions = string_arg(cmd, "instructions");
        let outcome = compact_session(server, instructions.as_deref()).await;
        if outcome.is_err() {
            {
                let mut mutable = server.mutable.lock().await;
                if mutable.turn == turn {
                    mutable.running = false;
                }
            }
            if let Some(ss) = server.status_signals.as_ref() {
                ss.send_stop();
            }
            mark_attention(server, "after compaction").await;
            server
                .broadcast_event("compact-done", format!(" :turn {}", turn))
                .await;
        }
        let outcome = outcome?;
        let cols = server.mutable.lock().await.cols;
        let lines = render_session_lines(server, cols).await;
        server
            .send_render_event("session-render", turn, 0, lines)
            .await;
        {
            let mut mutable = server.mutable.lock().await;
            if mutable.turn == turn {
                mutable.running = false;
            }
        }
        if let Some(ss) = server.status_signals.as_ref() {
            ss.send_stop();
        }
        mark_attention(server, "after compaction").await;
        server
            .broadcast_event(
                "compact-done",
                format!(" :turn {}{}", turn, compact_outcome_fields(&outcome)),
            )
            .await;

        send_ok(out, request_arg(cmd), compact_outcome_fields(&outcome)).await;
        Ok(())
    }

    fn compact_outcome_fields(outcome: &CompactionOutcome) -> String {
        format!(
            " :compacted {} :messages {} :saved-tokens {} :tokens {} :context-window {} :message {}",
            bool_atom(outcome.compacted),
            outcome.messages,
            outcome.saved_tokens,
            outcome.tokens,
            outcome.context_window,
            sexp_quote(&outcome.message),
        )
    }

    fn mid_turn_continue_prompt() -> String {
        "The conversation was compacted to fit the context window. Continue the current turn from the compacted session state. Do not repeat completed tool calls or repeat already completed work unless needed.".to_string()
    }

    async fn maybe_auto_compact_session(
        server: &Arc<Server>,
        turn: u64,
    ) -> anyhow::Result<CompactionOutcome> {
        let should_compact = {
            let session = server.session.lock().await;
            should_auto_compact(&session, &server.cfg)
        };
        if !should_compact || server.cli.no_session {
            let session = server.session.lock().await;
            return Ok(CompactionOutcome {
                compacted: false,
                messages: 0,
                saved_tokens: 0,
                tokens: session.effective_context_tokens(),
                context_window: session.context_window,
                message: "auto-compact not needed".to_string(),
            });
        }
        server
            .broadcast_event("compact-started", format!(" :turn {} :auto t", turn))
            .await;
        let outcome = compact_session(server, None).await?;
        finish_auto_compact(server, turn, &outcome, " :auto t").await;
        Ok(outcome)
    }

    fn continues_after_auto_compact(outcome: &CompactionOutcome) -> bool {
        outcome.compacted
    }

    async fn finish_auto_compact(
        server: &Arc<Server>,
        turn: u64,
        outcome: &CompactionOutcome,
        extra_fields: &str,
    ) {
        if continues_after_auto_compact(outcome) {
            dismiss_attention_marker(server).await;
            let cols = server.mutable.lock().await.cols;
            let lines = render_session_lines(server, cols).await;
            server
                .send_render_event("session-render", turn, 0, lines)
                .await;
        }
        server
            .broadcast_event(
                "compact-done",
                format!(
                    " :turn {}{}{}",
                    turn,
                    compact_outcome_fields(outcome),
                    extra_fields
                ),
            )
            .await;
    }

    // Only session agents use a static preamble. Children keep their full preamble.
    async fn session_sections(server: &Server) -> Option<Vec<crate::agent::world_state::Section>> {
        if !server.cli.emacs {
            return None;
        }
        let mut sections = {
            let context = server.context.lock().await;
            crate::agent::builder::build_sections(&context)
        };
        // Server instructions arrive with the MCP handshake and are versioned
        // like any other context, so a server's text is sent once and replaced
        // only when it changes.
        #[cfg(feature = "mcp")]
        if let Some(section) = server
            .mcp_manager
            .lock()
            .await
            .as_ref()
            .and_then(|manager| manager.instructions_section())
        {
            sections.push(section);
        }
        Some(sections)
    }

    enum SessionMemory {
        Active(crate::extras::memory::Memory),
        Silent,
        Unavailable(String),
    }

    /// Resolve Hindsight memory for this session, saying why when configured
    /// memory cannot be used.
    ///
    /// `btw` chats, subagent child sessions, read-only attach servers and
    /// ephemeral (`--no-session`) runs do not touch memory: their conversation
    /// is not the one the bank should remember, and they stay silent.
    async fn session_memory(server: &Server) -> SessionMemory {
        if !server.cli.emacs || server.btw || server.read_only || server.cli.no_session {
            return SessionMemory::Silent;
        }
        let cwd = {
            let session = server.session.lock().await;
            if session.parent_session_id.is_some() {
                return SessionMemory::Silent;
            }
            session.working_dir.to_string()
        };
        match crate::extras::memory::Memory::availability(&cwd) {
            crate::extras::memory::Availability::Active(memory) => SessionMemory::Active(memory),
            crate::extras::memory::Availability::NotConfigured => SessionMemory::Silent,
            crate::extras::memory::Availability::Unavailable(reason) => {
                SessionMemory::Unavailable(reason.notice())
            }
        }
    }

    /// Show a one-line notice in the transcript when it is new, so configured
    /// memory that never runs is not silent.
    async fn announce_memory_notice(server: &Server, turn: u64, notice: String) {
        {
            let mut mutable = server.mutable.lock().await;
            if mutable.hindsight_notice.as_deref() == Some(notice.as_str()) {
                return;
            }
            mutable.hindsight_notice = Some(notice.clone());
        }
        server
            .append_lines(
                "notice-render",
                turn,
                vec![WireLine::new(notice, "zs-muted")],
            )
            .await;
    }

    /// One Hindsight operation the status line shows while it runs.
    ///
    /// The guard publishes the current set of in-flight operations when it
    /// starts and again when it ends. Dropping it covers an aborted turn: the
    /// futures awaiting Hindsight are dropped with the turn, and a status that
    /// named them would otherwise stay on screen.
    struct MemoryOp {
        server: Arc<Server>,
        label: &'static str,
    }

    impl MemoryOp {
        async fn start(server: &Arc<Server>, label: &'static str) -> Self {
            if let Ok(mut ops) = server.memory_ops.lock() {
                ops.push(label);
            }
            server.publish_memory_activity().await;
            Self {
                server: server.clone(),
                label,
            }
        }
    }

    impl Drop for MemoryOp {
        fn drop(&mut self) {
            if let Ok(mut ops) = self.server.memory_ops.lock()
                && let Some(index) = ops.iter().position(|label| *label == self.label)
            {
                ops.remove(index);
            }
            // Drop is synchronous: publish once the task that dropped the
            // guard has given up its locks.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let server = self.server.clone();
                handle.spawn(async move { server.publish_memory_activity().await });
            }
        }
    }

    /// What one prompt's memory fetch did, for the transcript.
    struct MemoryTraceDraft {
        /// File label for the detail artifact.
        label: &'static str,
        /// What the row says after the operation name.
        summary: String,
        ms: u64,
        /// Everything the request asked and everything the model was given.
        detail: String,
    }

    /// The memory result for one prompt: the section body, a notice when the
    /// request failed, and what the transcript should show.
    #[derive(Default)]
    struct MemoryFetch {
        body: Option<String>,
        failure: Option<String>,
        trace: Option<MemoryTraceDraft>,
    }

    /// Ask Hindsight for the memory section body to apply for this prompt.
    /// The second value is a notice for a failed request, when one happened.
    async fn memory_section_body(
        server: &Arc<Server>,
        memory: &crate::extras::memory::Memory,
        prompt: &str,
    ) -> MemoryFetch {
        let (source, cached) = {
            let mut session = server.session.lock().await;
            let state = session.hindsight.get_or_insert_with(Default::default);
            match crate::extras::memory::take_turn(
                state,
                memory.settings.auto_inject,
                memory.settings.auto_inject_every_turns,
            ) {
                Some(source) => (Some(source), None),
                // The section keeps being supplied so the world-state diff sees
                // it unchanged instead of announcing a removal.
                None => (None, state.body.clone()),
            }
        };
        let Some(source) = source else {
            return MemoryFetch {
                body: cached,
                ..MemoryFetch::default()
            };
        };
        let label = if source == crate::extras::memory::AutoInject::Reflect {
            "reflect"
        } else {
            "recall"
        };
        let _activity = MemoryOp::start(server, label).await;
        let fetched = crate::extras::memory::inject::fetch(memory, prompt, source).await;
        let failure = match &fetched.outcome {
            crate::extras::memory::FetchOutcome::Failed(error) => {
                Some(crate::extras::memory::failure_notice(error))
            }
            _ => None,
        };
        let trace = memory_fetch_trace(memory, source, &fetched);
        let mut session = server.session.lock().await;
        let state = session.hindsight.get_or_insert_with(Default::default);
        MemoryFetch {
            body: crate::extras::memory::record_fetch(state, source, fetched.outcome),
            failure,
            trace: Some(trace),
        }
    }

    /// A one-line, length-bounded rendering of TEXT for a transcript row.
    fn transcript_excerpt(text: &str, max: usize) -> String {
        let one_line = sanitize_output(text)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if one_line.chars().count() > max {
            let cut: String = one_line.chars().take(max.saturating_sub(1)).collect();
            format!("{cut}…")
        } else {
            one_line
        }
    }

    /// The transcript row and detail text for one fetch: what we asked and
    /// what the model was given.
    fn memory_fetch_trace(
        memory: &crate::extras::memory::Memory,
        source: crate::extras::memory::AutoInject,
        fetched: &crate::extras::memory::inject::Fetched,
    ) -> MemoryTraceDraft {
        use crate::extras::memory::FetchOutcome;
        let reflect = source == crate::extras::memory::AutoInject::Reflect;
        let op = if reflect { "reflect" } else { "recall" };
        let body = match &fetched.outcome {
            FetchOutcome::Body(body) => Some(body.as_str()),
            _ => None,
        };
        let summary = match (&fetched.outcome, fetched.failed_query.is_some()) {
            (FetchOutcome::Body(body), true) => format!(
                "reflect → recall fallback, {} in context",
                format_bytes(body.len())
            ),
            (FetchOutcome::Body(body), false) => {
                format!("{op} → {} in context", format_bytes(body.len()))
            }
            (FetchOutcome::Empty, true) => "reflect → recall fallback, nothing matched".to_string(),
            (FetchOutcome::Empty, false) => format!("{op} → nothing to inject"),
            (FetchOutcome::Failed(error), _) => {
                format!("{op} → failed: {}", transcript_excerpt(error, 60))
            }
        };
        let mut detail = String::new();
        let _ = writeln!(detail, "hindsight {op}");
        let _ = writeln!(detail, "when: {}", chrono::Utc::now().to_rfc3339());
        let _ = writeln!(detail, "bank: {}", memory.bank);
        let _ = writeln!(
            detail,
            "took: {}",
            crate::session::format::fmt_duration_ms(fetched.elapsed_ms)
        );
        if let Some(goal) = &fetched.failed_query {
            let _ = writeln!(
                detail,
                "outcome: reflect did not answer; the recall fallback did"
            );
            let _ = writeln!(detail, "\nasked (reflect goal):\n{goal}");
            let _ = writeln!(detail, "\nasked (recall fallback):\n{}", fetched.query);
        } else {
            match &fetched.outcome {
                FetchOutcome::Body(_) => {
                    let _ = writeln!(detail, "outcome: answered");
                }
                FetchOutcome::Empty => {
                    let _ = writeln!(detail, "outcome: nothing matched");
                }
                FetchOutcome::Failed(error) => {
                    let _ = writeln!(detail, "outcome: failed: {error}");
                }
            }
            let _ = writeln!(detail, "\nasked:\n{}", fetched.query);
        }
        match body {
            Some(body) => {
                let _ = writeln!(
                    detail,
                    "\ngiven to the model as the <hindsight_memory> section:\n{body}"
                );
            }
            None => {
                let _ = writeln!(detail, "\ngiven to the model: nothing");
            }
        }
        MemoryTraceDraft {
            label: if reflect {
                "hindsight-reflect"
            } else {
                "hindsight-recall"
            },
            summary,
            ms: fetched.elapsed_ms,
            detail,
        }
    }

    /// The transcript row and detail text for one write-back: the messages we
    /// gave the bank, and how it answered.
    fn memory_write_trace(
        memory: &crate::extras::memory::Memory,
        session_id: &str,
        pending: &[crate::extras::memory::MemoryMessage],
        elapsed_ms: u64,
        result: &Result<crate::extras::memory::WriteOutcome, String>,
    ) -> MemoryTraceDraft {
        let bytes: usize = pending
            .iter()
            .map(|message| message.role.len() + message.content.len() + 2)
            .sum();
        let summary = match result {
            Ok(_) => format!("save → {} messages, {}", pending.len(), format_bytes(bytes)),
            Err(error) => format!("save → failed: {}", transcript_excerpt(error, 60)),
        };
        let mut detail = String::new();
        let _ = writeln!(detail, "hindsight save");
        let _ = writeln!(detail, "when: {}", chrono::Utc::now().to_rfc3339());
        let _ = writeln!(detail, "bank: {}", memory.bank);
        let _ = writeln!(detail, "document: conversation:{session_id}");
        let _ = writeln!(
            detail,
            "took: {}",
            crate::session::format::fmt_duration_ms(elapsed_ms)
        );
        match result {
            Ok(_) => {
                let _ = writeln!(
                    detail,
                    "outcome: appended {} messages ({bytes} bytes)",
                    pending.len()
                );
            }
            Err(error) => {
                let _ = writeln!(detail, "outcome: failed: {error}");
            }
        }
        let _ = writeln!(detail, "\nsent:");
        for message in pending {
            let _ = writeln!(detail, "\n[{}] {}", message.role, message.content);
        }
        MemoryTraceDraft {
            label: "hindsight-save",
            summary,
            ms: elapsed_ms,
            detail,
        }
    }

    /// Record one Hindsight operation on the session and hand back the row the
    /// transcript shows for it. The detail is written under the data directory
    /// rather than the daemon's own directory, so a session read back later
    /// still opens it.
    async fn push_memory_trace(
        server: &Arc<Server>,
        message_index: usize,
        draft: MemoryTraceDraft,
    ) -> Option<WireLine> {
        let artifact =
            match create_render_artifact(None, 0, "hindsight", draft.label, &draft.detail).await {
                Ok(artifact) => artifact,
                Err(error) => {
                    tracing::warn!("failed to write the Hindsight trace detail: {error}");
                    return None;
                }
            };
        {
            let mut session = server.session.lock().await;
            let state = session.hindsight.get_or_insert_with(Default::default);
            state.traces.push(crate::extras::memory::MemoryTrace {
                message_index,
                summary: draft.summary.clone(),
                ms: draft.ms,
                artifact: crate::extras::memory::TraceArtifact {
                    path: artifact.path.to_string_lossy().to_string(),
                    bytes: artifact.bytes,
                    preview: artifact.preview.clone(),
                },
            });
            let excess = state.traces.len().saturating_sub(MAX_MEMORY_TRACES);
            if excess > 0 {
                state.traces.drain(..excess);
            }
        }
        Some(hindsight_trace_line(
            &format!("hindsight {}", draft.summary),
            draft.ms,
            artifact,
        ))
    }

    /// The row one stored trace draws, for a transcript rebuilt from the
    /// session or opened as an archive.
    fn hindsight_trace_line(summary: &str, ms: u64, artifact: ArtifactInfo) -> WireLine {
        tool_call_row(
            summary,
            Some(artifact),
            &crate::session::format::fmt_duration_ms(ms),
        )
    }

    /// Draw the traces a session kept, keyed by the message each row sits
    /// before (`messages.len()` draws at the end of the transcript).
    fn hindsight_trace_rows(session: &Session) -> std::collections::BTreeMap<usize, Vec<WireLine>> {
        let mut rows: std::collections::BTreeMap<usize, Vec<WireLine>> = Default::default();
        let Some(state) = session.hindsight.as_ref() else {
            return rows;
        };
        for trace in &state.traces {
            let artifact = ArtifactInfo {
                kind: "hindsight",
                path: PathBuf::from(&trace.artifact.path),
                mime: "text/plain; charset=utf-8",
                bytes: trace.artifact.bytes,
                preview: trace.artifact.preview.clone(),
                ephemeral: false,
            };
            rows.entry(trace.message_index)
                .or_default()
                .push(hindsight_trace_line(
                    &format!("hindsight {}", trace.summary),
                    trace.ms,
                    artifact,
                ));
        }
        rows
    }
    /// Write this turn's messages back to the bank in the background.
    fn spawn_memory_writeback(server: Arc<Server>, turn: u64) {
        tokio::spawn(async move {
            let memory = match session_memory(&server).await {
                SessionMemory::Active(memory) => memory,
                _ => return,
            };
            if !memory.settings.retain_sessions {
                return;
            }
            let Ok(_guard) = server.memory_writeback.try_lock() else {
                return;
            };
            let batch = {
                let session = server.session.lock().await;
                session.hindsight.as_ref().and_then(|state| {
                    (!state.pending.is_empty()).then(|| {
                        (
                            session.id.to_string(),
                            state.pending.clone(),
                            state.sessions_unsupported,
                        )
                    })
                })
            };
            let Some((session_id, pending, sessions_unsupported)) = batch else {
                return;
            };
            let index = server.session.lock().await.messages.len();
            let _activity = MemoryOp::start(&server, "saving").await;
            let started = Instant::now();
            let result = crate::extras::memory::writeback(
                &memory,
                &session_id,
                &pending,
                sessions_unsupported,
            )
            .await;
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let draft = memory_write_trace(&memory, &session_id, &pending, elapsed_ms, &result);
            match result {
                Ok(outcome) => {
                    let mut session = server.session.lock().await;
                    if let Some(state) = session.hindsight.as_mut() {
                        state.sessions_unsupported = outcome.sessions_unsupported;
                        state.clear_delivered(&outcome.delivered);
                    }
                    if !server.cli.no_session {
                        let _ = crate::session::storage::save_session(&session);
                    }
                }
                Err(error) => tracing::debug!("hindsight write-back failed: {error}"),
            }
            if let Some(row) = push_memory_trace(&server, index, draft).await {
                {
                    let session = server.session.lock().await;
                    if !server.cli.no_session {
                        let _ = crate::session::storage::save_session(&session);
                    }
                }
                server
                    .append_lines("hindsight-render", turn, vec![row])
                    .await;
            }
        });
    }

    /// Connect the configured MCP servers on first use.
    ///
    /// Sections are assembled before the agent is built, and the handshake is
    /// where a server's instructions arrive, so the connection has to be made
    /// here too: otherwise the first turn of a session would reach the model
    /// without them and only learn them on the next one.
    #[cfg(feature = "mcp")]
    async fn ensure_mcp_connected(server: &Server) {
        let mut guard = server.mcp_manager.lock().await;
        if guard.is_some() {
            return;
        }
        if let Some(configs) = server.cfg.mcp_servers.as_ref()
            && !configs.is_empty()
        {
            *guard = Some(crate::extras::mcp::McpClientManager::connect_all(configs).await);
        }
    }

    async fn compact_session(
        server: &Arc<Server>,
        instructions: Option<&str>,
    ) -> anyhow::Result<CompactionOutcome> {
        let plan = {
            let session = server.session.lock().await;
            let keep_recent = server.cfg.resolve_keep_recent_tokens();

            let cut_idx = Session::select_compaction_cut(&session.messages, keep_recent);
            if cut_idx == 0 {
                return Ok(CompactionOutcome {
                    compacted: false,
                    messages: 0,
                    saved_tokens: 0,
                    tokens: session.effective_context_tokens(),
                    context_window: session.context_window,
                    message: "nothing to compress (entire context is recent)".to_string(),
                });
            }

            let messages = session.messages[..cut_idx].to_vec();
            let previous_summary = session.compactions.last().map(|c| c.summary.to_string());
            let saved_tokens = messages.iter().map(|m| m.estimated_tokens).sum::<u64>();
            (
                session.provider.to_string(),
                session.model.to_string(),
                cut_idx,
                messages,
                previous_summary,
                saved_tokens,
            )
        };

        let (active, model, cut_idx, messages, previous_summary, saved_tokens) = plan;
        let (provider, model) = match &server.cfg.compaction {
            Some(route) => (route.provider.as_str(), route.model.as_str()),
            None => (active.as_str(), model.as_str()),
        };
        let client = if provider == active {
            server.client.lock().await.clone()
        } else {
            // Never forward the active provider's CLI credential to another service.
            let global = crate::config::load_global()?;
            crate::provider::create_client(
                provider,
                None,
                &global.custom_providers_map(),
                global.api_keys.as_ref(),
                None,
            )?
        };
        let compression = client
            .compress_messages(model, &messages, previous_summary.as_deref(), instructions)
            .await?;

        let sections = session_sections(server).await;
        let (tokens, context_window) = {
            let mut session = server.session.lock().await;
            if let Some(call) = compression.provider_call {
                session.add_compaction_provider_call(provider, model, call);
            }
            if !server.cli.no_session {
                crate::session::storage::archive_pre_compaction(&session)?;
            }
            session.compress(compression.summary, cut_idx, saved_tokens);
            // A mid-turn retry goes straight to convert_history, without a new prompt.
            if let Some(sections) = &sections {
                session.apply_world_state(sections);
            }
            if !server.cli.no_session {
                crate::session::storage::save_session(&session)?;
            }
            (session.effective_context_tokens(), session.context_window)
        };
        server.update_meta_from_session().await;

        Ok(CompactionOutcome {
            compacted: true,
            messages: cut_idx,
            saved_tokens,
            tokens,
            context_window,
            message: format!("compressed {cut_idx} messages (saved ~{saved_tokens} tokens)"),
        })
    }

    async fn persist_partial_assistant_output(
        server: &Arc<Server>,
        response: &str,
        reasoning: Vec<crate::session::ProviderReasoning>,
    ) -> anyhow::Result<bool> {
        let persisted = {
            let mut session = server.session.lock().await;
            let persisted = session.add_partial_assistant_output(response, reasoning);
            if persisted && !server.cli.no_session {
                crate::session::storage::save_session(&session)?;
            }
            persisted
        };
        if persisted {
            server.update_meta_from_session().await;
        }
        Ok(persisted)
    }

    async fn persist_interrupted_live_output(server: &Arc<Server>) -> anyhow::Result<bool> {
        let active = std::mem::take(&mut server.mutable.lock().await.active_live_output);
        let mut persisted = false;
        for (id, active) in active {
            let bytes = tokio::fs::read(&active.path).await.unwrap_or_default();
            let partial = String::from_utf8_lossy(&bytes);
            let duration_ms = active
                .started_at
                .elapsed()
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX);
            let message = {
                let mut session = server.session.lock().await;
                let call = session.messages.iter().find_map(|msg| {
                    msg.tool_call
                        .as_ref()
                        .filter(|call| call.id == id || call.call_id.as_deref() == Some(&id))
                        .cloned()
                });
                let Some(call) = call else {
                    continue;
                };
                if session.messages.iter().any(|msg| {
                    msg.tool_result
                        .as_ref()
                        .is_some_and(|result| result.id == call.id)
                }) {
                    continue;
                }
                let output = if partial.is_empty() {
                    format!(
                        "[interrupted: {} was aborted before producing output]",
                        call.name
                    )
                } else {
                    format!(
                        "[interrupted: partial {} output captured before abort]\n{partial}",
                        call.name
                    )
                };
                session.add_tool_result_structured_with_context(
                    &call.name,
                    &output,
                    &call.id,
                    call.call_id.as_deref(),
                    Vec::new(),
                    duration_ms,
                );
                if let Some(result) = session
                    .messages
                    .last_mut()
                    .and_then(|message| message.tool_result.as_mut())
                {
                    result.status = Some(crate::session::ToolResultStatus::Interrupted);
                }
                if !server.cli.no_session {
                    crate::session::storage::save_session(&session)?;
                }
                session
                    .messages
                    .last()
                    .expect("tool result was added")
                    .clone()
            };
            let turn = server.mutable.lock().await.turn;
            emit_tool_result_message(server, turn, &message).await?;
            persisted = true;
        }
        Ok(persisted)
    }

    async fn set_driver_abort_handle(
        server: &Arc<Server>,
        turn: u64,
        handle: tokio::task::AbortHandle,
    ) {
        let mut mutable = server.mutable.lock().await;
        if mutable.running && mutable.turn == turn {
            mutable.driver_abort_handle = Some(handle);
        } else {
            handle.abort();
        }
    }

    async fn interrupt_running_prompt(
        server: &Arc<Server>,
        broadcast_abort: bool,
    ) -> anyhow::Result<bool> {
        let (aborted, abort_handle, driver_abort_handle, partial_response) = {
            let mut mutable = server.mutable.lock().await;
            let was_running = mutable.running;
            mutable.queue = None;
            mutable.permission_wait = None;
            let abort_handle = mutable.abort_handle.take();
            let driver_abort_handle = mutable.driver_abort_handle.take();
            mutable.running = false;
            let partial_response = mutable
                .active_response
                .take()
                .map(|(_, response)| response)
                .unwrap_or_default();
            (
                was_running,
                abort_handle,
                driver_abort_handle,
                partial_response,
            )
        };
        if let Some(handle) = abort_handle {
            handle.abort();
        }
        if let Some(handle) = driver_abort_handle {
            handle.abort();
        }
        server.sandbox.kill_active();
        if aborted {
            let _ = persist_interrupted_live_output(server).await?;
            let _ = persist_partial_assistant_output(server, &partial_response, Vec::new()).await?;
            let turn = server.mutable.lock().await.turn;
            interrupt_activity(server, turn).await;
            if let Some(ss) = server.status_signals.as_ref() {
                ss.send_stop();
            }
            if broadcast_abort {
                server.broadcast_event("aborted", "".to_string()).await;
            }
        }
        Ok(aborted)
    }

    async fn handle_abort(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        stop_loop_state(server, false).await;
        let aborted = interrupt_running_prompt(server, true).await?;
        server.update_meta_from_session().await;
        send_ok(
            out,
            request_arg(cmd),
            format!(" :aborted {}", bool_atom(aborted)),
        )
        .await;
        Ok(())
    }

    #[cfg(feature = "loop")]
    async fn stop_loop_state(server: &Arc<Server>, abort_running: bool) -> bool {
        let (stopped, aborted, abort_handle, driver_abort_handle, partial_response) = {
            let mut mutable = server.mutable.lock().await;
            let stopped = mutable.loop_state.take().is_some();
            let aborted = abort_running && mutable.running;
            let abort_handle = if abort_running {
                mutable.abort_handle.take()
            } else {
                None
            };
            let driver_abort_handle = if abort_running {
                mutable.driver_abort_handle.take()
            } else {
                None
            };
            let partial_response = if abort_running {
                mutable
                    .active_response
                    .take()
                    .map(|(_, response)| response)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            if abort_running {
                mutable.permission_wait = None;
                mutable.running = false;
            }
            (
                stopped,
                aborted,
                abort_handle,
                driver_abort_handle,
                partial_response,
            )
        };
        if let Some(handle) = abort_handle {
            handle.abort();
        }
        if let Some(handle) = driver_abort_handle {
            handle.abort();
        }
        if aborted {
            server.sandbox.kill_active();
            let _ = persist_interrupted_live_output(server).await;
            let _ = persist_partial_assistant_output(server, &partial_response, Vec::new()).await;
            let turn = server.mutable.lock().await.turn;
            interrupt_activity(server, turn).await;
            if let Some(ss) = server.status_signals.as_ref() {
                ss.send_stop();
            }
            server.broadcast_event("aborted", "".to_string()).await;
        }
        if stopped {
            server
                .broadcast_event("loop-stopped", " :reason stopped".to_string())
                .await;
        }
        stopped
    }

    #[cfg(not(feature = "loop"))]
    async fn stop_loop_state(_server: &Arc<Server>, _abort_running: bool) -> bool {
        false
    }

    fn remove_pending_permission(
        pending: &mut HashMap<u64, AskRequest>,
        request: u64,
    ) -> Option<(AskRequest, bool)> {
        let ask_req = pending.remove(&request)?;
        Some((ask_req, pending.is_empty()))
    }

    async fn handle_permission_answer(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let request = u64_arg(cmd, "request").context("permission-answer requires :request")?;
        let decision = atom_arg(cmd, "decision").context("permission-answer requires :decision")?;
        let (ask_req, last_pending_permission) = {
            let mut mutable = server.mutable.lock().await;
            anyhow::ensure!(
                mutable
                    .pending_permissions
                    .get(&request)
                    .is_some_and(|req| req.options.is_none()),
                "unknown permission request"
            );
            let removed = remove_pending_permission(&mut mutable.pending_permissions, request);
            if !mutable
                .pending_permissions
                .values()
                .any(|r| r.options.is_none() && !r.reply.is_closed())
            {
                mutable.permission_wait = None;
            }
            removed
        }
        .context("unknown permission request")?;

        let user_decision = match decision.as_str() {
            "allow-once" => UserDecision::AllowOnce,
            "allow-always" => {
                let pattern = string_arg(cmd, "pattern")
                    .unwrap_or_else(|| suggest_pattern(&ask_req.tool, &ask_req.input));
                {
                    let mut session = server.session.lock().await;
                    session.permission_allowlist.push(PermissionAllowEntry {
                        tool: ask_req.tool.clone(),
                        pattern: CompactString::from(pattern.clone()),
                    });
                    if !server.cli.no_session {
                        crate::session::storage::save_session(&session)?;
                    }
                }
                server.update_meta_from_session().await;
                UserDecision::AllowAlways(pattern)
            }
            "deny" => UserDecision::Deny,
            other => anyhow::bail!("unknown permission decision '{}'", other),
        };
        let _ = ask_req.reply.send(user_decision);
        if last_pending_permission {
            dismiss_attention_marker(server).await;
        }
        server
            .broadcast_event(
                "permission-answered",
                format!(" :request {} :decision {}", request, decision),
            )
            .await;
        send_ok(out, request_arg(cmd), format!(" :request {}", request)).await;
        Ok(())
    }

    async fn handle_list_sessions(cmd: &Command, out: &mpsc::Sender<String>) -> anyhow::Result<()> {
        let limit = usize_arg(cmd, "limit").unwrap_or(usize::MAX);
        let sessions = list_registered_sessions()?;
        let rendered = sessions
            .iter()
            .take(limit)
            .map(meta_to_sexp)
            .collect::<Vec<_>>()
            .join(" ");
        out.send(format!(
            "(sessions :request {} :items ({}))",
            request_arg(cmd).unwrap_or_else(|| "nil".to_string()),
            rendered,
        ))
        .await?;
        Ok(())
    }

    async fn handle_dismiss_attention(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let session_id = match string_arg(cmd, "session").or_else(|| string_arg(cmd, "id")) {
            Some(session_id) => session_id,
            None => server.current_session_id().await,
        };
        if !server.btw {
            crate::extras::emacs_attention::dismiss_in(&server.attention_root, &session_id)?;
        }
        send_ok(
            out,
            request_arg(cmd),
            format!(" :session {}", sexp_quote(&session_id)),
        )
        .await;
        Ok(())
    }

    async fn handle_timing(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let message = {
            let session = server.session.lock().await;
            crate::session::timing::format_report(&session)
        };
        out.send(format!(
            "(timing :request {} :message {})",
            request_arg(cmd).unwrap_or_else(|| "nil".to_string()),
            sexp_quote(&message),
        ))
        .await?;
        Ok(())
    }

    async fn handle_status(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let mut meta = {
            let session = server.session.lock().await;
            let mut meta = SessionMeta::from_session(&session, &server.socket_path);
            meta.fast_mode =
                session.fast_mode_available() && session.fast_mode_requested(&server.cfg);
            meta
        };
        {
            let mutable = server.mutable.lock().await;
            meta.activity = Some(session_activity(&mutable).to_string());
            meta.thinking = thinking_label(mutable.reasoning_enabled).to_string();
            apply_reasoning_effort_meta(&mut meta, &server.cli, &server.cfg, &mutable);
        }
        meta.memory = server
            .memory_ops
            .lock()
            .map(|ops| ops.iter().map(|label| label.to_string()).collect())
            .unwrap_or_default();
        out.send(format!(
            "(status :request {} :session {})",
            request_arg(cmd).unwrap_or_else(|| "nil".to_string()),
            meta_to_sexp(&meta),
        ))
        .await?;
        Ok(())
    }

    fn start_prompt(
        server: &Arc<Server>,
        state: &mut MutableState,
        text: String,
        track: Option<crate::extras::tracks::store::Track>,
    ) -> u64 {
        state.running = true;
        state.queue = Some(Default::default());
        state.last_error = None;
        state.turn = state.turn.saturating_add(1);
        let task = tokio::spawn(run_prompt(server.clone(), text, state.turn, track));
        state.driver_abort_handle = Some(task.abort_handle());
        state.turn
    }

    async fn run_prompt(
        server: Arc<Server>,
        text: String,
        turn: u64,
        mut track: Option<crate::extras::tracks::store::Track>,
    ) {
        let mut prompt = text;
        let mut current_turn = turn;
        loop {
            let (cleared_current_turn, response) =
                run_prompt_turn(server.clone(), prompt, current_turn, false, track.is_some()).await;
            if !cleared_current_turn {
                break;
            }
            // Select the next turn atomically, before opening the idle gate.
            // A submitted follow-up has priority over automatic goal nudges.
            let mut state = server.mutable.lock().await;
            if state.turn != current_turn || !state.running {
                break;
            }
            if let Some(check) = track.take() {
                tracks::finish(&check, response.as_deref(), state.last_error.as_deref());
            } else if let (Some(channel), Some(text)) = (server.telegram.get(), response.as_ref()) {
                channel.post(text.to_string(), None);
            }
            let queued = state.queue.as_mut().and_then(|queue| queue.pop_front());
            let is_nudge = queued.is_none();
            let next = queued.or_else(|| {
                response.as_ref()?;
                crate::agent::tools::goal::next_goal_nudge(server.cfg.resolve_goal_max_nudges())
            });
            let Some(next) = next else {
                state.queue = None;
                state.running = false;
                state.driver_abort_handle = None;
                drop(state);
                mark_attention(&server, "after turn").await;
                break;
            };
            state.turn += 1;
            state.last_error = None;
            current_turn = state.turn;
            drop(state);
            dismiss_attention_marker(&server).await;
            if is_nudge {
                server
                    .broadcast_event(
                        "goal-nudge",
                        format!(" :message {}", sexp_quote("goal still open; continuing...")),
                    )
                    .await;
            }
            prompt = next;
        }
        finish_driver(&server, current_turn).await;
        if server.cli.agent_role == crate::cli::AgentRole::Personal {
            crate::extras::tracks::store::CHANGED.notify_one();
        }
    }

    async fn finish_driver(server: &Arc<Server>, turn: u64) {
        {
            let mut mutable = server.mutable.lock().await;
            if mutable.turn == turn {
                mutable.driver_abort_handle = None;
            }
        }
        server.update_meta_from_session().await;
    }

    async fn run_prompt_once(
        server: Arc<Server>,
        text: String,
        turn: u64,
        mark_attention_on_clear: bool,
    ) -> (bool, Option<String>) {
        run_prompt_turn(server, text, turn, mark_attention_on_clear, false).await
    }

    async fn run_prompt_turn(
        server: Arc<Server>,
        text: String,
        turn: u64,
        mark_attention_on_clear: bool,
        scheduled: bool,
    ) -> (bool, Option<String>) {
        let response = match run_prompt_inner(server.clone(), text, turn, scheduled).await {
            Ok(response) => response,
            Err(e) => {
                let error = e.to_string();
                server.mutable.lock().await.last_error = Some(error.clone());
                let message = format!("error: {}", sanitize_output(&error));
                server
                    .append_lines(
                        "error-render",
                        turn,
                        vec![WireLine::new(message, "zs-error")],
                    )
                    .await;
                server
                    .broadcast_event("error", format!(" :message {}", sexp_quote(&error)))
                    .await;
                None
            }
        };
        spawn_memory_writeback(server.clone(), turn);
        let active_before_cleanup = server.sandbox.active_group_count();
        if active_before_cleanup > 0 {
            server.sandbox.kill_active();
        }
        let cleared_current_turn = {
            let mut mutable = server.mutable.lock().await;
            if mutable.turn == turn {
                if mutable.queue.is_none() {
                    mutable.running = false;
                }
                mutable.abort_handle = None;
                mutable.permission_wait = None;
                true
            } else {
                false
            }
        };
        if cleared_current_turn {
            interrupt_activity(&server, turn).await;
            server.update_meta_from_session().await;
            if let Some(ss) = server.status_signals.as_ref() {
                ss.send_stop();
            }
            if mark_attention_on_clear {
                mark_attention(&server, "after turn").await;
            }
        }
        (cleared_current_turn, response)
    }

    #[cfg(feature = "loop")]
    async fn run_loop(server: Arc<Server>, mut prompt: String, mut turn: u64) {
        loop {
            let (cleared_current_turn, response) =
                run_prompt_once(server.clone(), prompt, turn, true).await;
            if !cleared_current_turn {
                break;
            }

            let Some(response) = response else {
                stop_loop_state(&server, false).await;
                break;
            };

            match continue_loop_after_turn(server.clone(), turn, response).await {
                NextLoop::Start {
                    turn: next_turn,
                    prompt: next_prompt,
                    fields,
                } => {
                    server
                        .broadcast_event(
                            "loop-iteration",
                            format!(" :turn {}{}", next_turn, fields),
                        )
                        .await;
                    turn = next_turn;
                    prompt = next_prompt;
                }
                NextLoop::Stopped { reason } => {
                    server
                        .broadcast_event("loop-stopped", format!(" :reason {}", reason))
                        .await;
                    break;
                }
                NextLoop::None => break,
            }
        }
        finish_driver(&server, turn).await;
    }

    async fn run_prompt_inner(
        server: Arc<Server>,
        text: String,
        turn: u64,
        _scheduled: bool,
    ) -> anyhow::Result<Option<String>> {
        let provider = server.session.lock().await.provider.clone();
        crate::model_discovery::prepare_capabilities(
            &provider,
            server.cli.api_key.as_deref(),
            &server.cfg,
        )
        .await;
        #[cfg(feature = "mcp")]
        ensure_mcp_connected(&server).await;
        let memory = match session_memory(&server).await {
            SessionMemory::Active(memory) => Some(memory),
            SessionMemory::Unavailable(notice) => {
                announce_memory_notice(&server, turn, notice).await;
                None
            }
            SessionMemory::Silent => None,
        };
        let fetched_memory = match &memory {
            Some(memory) => memory_section_body(&server, memory, &text).await,
            None => MemoryFetch::default(),
        };
        if let Some(notice) = fetched_memory.failure {
            announce_memory_notice(&server, turn, notice).await;
        }
        let memory_body = fetched_memory.body;
        let memory_trace = fetched_memory.trace;
        let mut sections = session_sections(&server).await;
        if let (Some(sections), Some(body)) = (&mut sections, memory_body) {
            sections.push(crate::extras::memory::section(body));
        }
        let (history, user_index, mut assistant_index, attachments, audio_note) = {
            let mut session = server.session.lock().await;
            if let Some(sections) = &sections {
                session.apply_world_state(sections);
            }
            let user_index = session.messages.len();
            let audio_note = session.preflight_audio();
            let history = convert_history(&session);
            #[cfg(feature = "multimodal")]
            let (history, media) = {
                // Pending uploads belong to the next human prompt, not a timer.
                let media = if _scheduled {
                    Vec::new()
                } else {
                    session.drain_media()
                };
                let mut history = history;
                history.extend(crate::agent::runner::media_to_messages(&media));
                (history, media)
            };
            session.add_message(MessageRole::User, &text);
            if memory.is_some() {
                session
                    .hindsight
                    .get_or_insert_with(Default::default)
                    .record("user", &text);
            }
            #[cfg(feature = "multimodal")]
            {
                let session_id = session.id.clone();
                let message = session.messages.last_mut().expect("user message was added");
                for attachment in &media {
                    message
                        .attachments
                        .push(crate::extras::multimodal::persist_attachment(
                            &session_id,
                            attachment,
                        )?);
                }
            }
            let attachments = session.messages[user_index].attachments.clone();
            let assistant_index = session.messages.len();
            if !server.cli.no_session {
                let _ = crate::session::chat_history::append_entry(
                    &crate::session::chat_history::ChatHistoryEntry {
                        content: text.clone(),
                        timestamp: session.updated_at.clone(),
                    },
                );
            }
            (
                history,
                user_index,
                assistant_index,
                attachments,
                audio_note,
            )
        };
        if let Some(draft) = memory_trace
            && let Some(row) = push_memory_trace(&server, user_index, draft).await
        {
            server
                .append_lines("hindsight-render", turn, vec![row])
                .await;
        }
        server
            .append_lines(
                "user-render",
                turn,
                with_source_lines(
                    render_user_lines(&text, &attachments),
                    user_index,
                    MessageRole::User,
                ),
            )
            .await;
        server.update_meta_from_session().await;

        if let Some(ss) = server.status_signals.as_ref() {
            ss.send_start();
        }

        let client = server.client.lock().await.clone();
        let model = client.completion_model({
            let session = server.session.lock().await;
            session.model.to_string()
        });
        let (temperature, extra_body, reasoning_effort, service_tier) = {
            let session = server.session.lock().await;
            let temperature = config::resolve_temperature(&server.cli, &server.cfg, &session.model);
            let extra_body = config::resolve_extra_body(&server.cfg, &session.model);
            let reasoning_effort = {
                let mutable = server.mutable.lock().await;
                mutable.reasoning_effort.clone().or_else(|| {
                    crate::config::resolve_reasoning_effort(
                        &server.cli,
                        &server.cfg,
                        &session.provider,
                        &session.model,
                    )
                })
            };
            (
                temperature,
                extra_body,
                reasoning_effort,
                session.service_tier,
            )
        };
        let (reasoning_enabled, finalizing) = {
            let mutable = server.mutable.lock().await;
            (mutable.reasoning_enabled, mutable.finalizing)
        };
        let mut turn_cli = server.cli.clone();
        if finalizing {
            turn_cli.no_tools = true;
        }
        let context = server.context.lock().await;
        let agent = {
            #[cfg(feature = "mcp")]
            ensure_mcp_connected(&server).await;
            #[cfg(feature = "mcp")]
            let mcp_guard = server.mcp_manager.lock().await;

            let html_client = server.html_clients.lock().await.last().cloned();
            let build = build_agent(
                model,
                &turn_cli,
                &server.cfg,
                &context,
                server.permission.clone(),
                server.ask_tx.clone(),
                server.sandbox.clone(),
                reasoning_enabled,
                reasoning_effort.as_deref(),
                temperature,
                extra_body,
                service_tier,
                #[cfg(feature = "mcp")]
                mcp_guard.as_ref(),
            );
            let build = shell::CHAT_SHELL.scope(server.shell.clone(), build);
            crate::extras::tracks::tools::PROPOSER
                .scope(
                    tracks::proposer(&server),
                    html::CLIENT.scope(html_client, build),
                )
                .await
        };
        drop(context);
        if let Some(note) = audio_note {
            trim_activity(&server, turn, assistant_index, &note).await?;
        }
        let budget = agent.new_turn();
        let mut runner = agent.clone().spawn_in_turn(text, history, budget.clone());
        {
            let mut mutable = server.mutable.lock().await;
            mutable.abort_handle = Some(runner.abort_handle.clone());
            mutable.active_live_output.clear();
            mutable.active_response = Some((turn, String::new()));
        }

        server.activity.lock().await.current = None;
        let mut segment = user_index + 1;
        let mut response_buf = String::new();
        let mut response_start_line: Option<usize> = None;
        let mut stream_render = StreamRenderState::new(Instant::now());
        let mut reasoning_buf = String::new();
        let mut reasoning_segment = 0usize;
        // When the current segment last wrote its entry to the activity log.
        // Reasoning can stream for a long time, so the log gets an entry at once
        // and then at this cadence instead of only when the segment ends.
        let mut thinking_recorded_at: Option<Instant> = None;
        let mut awaiting_compaction_relief = false;
        let mut continued_after_auto_compact = false;

        loop {
            let activity_deadline = server.activity.lock().await.next_flush;
            let deadline = match (stream_render.dirty, activity_deadline) {
                (true, Some(deadline)) => Some(stream_render.next_flush.min(deadline)),
                (true, None) => Some(stream_render.next_flush),
                (false, deadline) => deadline,
            };
            let event = if let Some(deadline) = deadline {
                tokio::select! {
                    event = runner.event_rx.recv() => event,
                    _ = tokio::time::sleep_until(deadline.into()) => {
                        if stream_render.flush_due(Instant::now()) {
                            flush_streamed_response(
                                &server,
                                turn,
                                assistant_index,
                                &response_buf,
                                &mut response_start_line,
                                &mut stream_render,
                            ).await;
                        }
                        flush_activity_rows(&server, turn, false).await;
                        continue;
                    }
                }
            } else {
                runner.event_rx.recv().await
            };
            let Some(event) = event else {
                break;
            };
            if !matches!(&event, AgentEvent::Token(_)) {
                flush_streamed_response(
                    &server,
                    turn,
                    assistant_index,
                    &response_buf,
                    &mut response_start_line,
                    &mut stream_render,
                )
                .await;
            }
            if !matches!(
                &event,
                AgentEvent::ToolCall { .. }
                    | AgentEvent::ToolResult { .. }
                    | AgentEvent::Reasoning(_)
            ) {
                flush_activity_rows(&server, turn, true).await;
            }
            match event {
                AgentEvent::Reasoning(text) => {
                    let safe = sanitize_output(&text);
                    if safe.is_empty() {
                        continue;
                    }
                    reasoning_buf.push_str(&safe);
                    let filename = reasoning_artifact_filename(reasoning_segment);
                    let artifact = match server
                        .write_artifact_file(turn, "thinking", &filename, &reasoning_buf)
                        .await
                    {
                        Ok(artifact) => Some(artifact),
                        Err(e) => {
                            tracing::warn!("failed to write Emacs reasoning artifact: {e}");
                            None
                        }
                    };
                    // The log gets its entry as soon as the model starts thinking,
                    // so the activity view is not empty while reasoning streams. It
                    // then stays current on a cadence instead of writing one record
                    // per chunk.
                    let record_now = match thinking_recorded_at {
                        None => true,
                        Some(at) => at.elapsed() >= THINKING_RECORD_INTERVAL,
                    };
                    if record_now {
                        thinking_recorded_at = Some(Instant::now());
                    }
                    {
                        // Sync first: a group created before the session identity is
                        // recorded is wiped by the next sync, as if it belonged to
                        // another session, which split reasoning from its calls.
                        let session = server.session.lock().await;
                        let mut activity = server.activity.lock().await;
                        activity.sync_session(&session);
                        drop(session);
                        // Reasoning stays with the calls since the last visible message.
                        let key = format!("turn-{segment}");
                        let first = !activity.groups.contains_key(&key);
                        let row = match attach_thinking_record(
                            &server,
                            &mut activity,
                            turn,
                            key,
                            assistant_index,
                            reasoning_segment,
                            reasoning_buf.len(),
                            if record_now { artifact.clone() } else { None },
                        )
                        .await
                        {
                            Ok(key) => {
                                let row = activity.groups.get(&key).map(ActivityLog::row);
                                // The first reasoning of a turn creates its activity
                                // row; later segments and tool calls update that row.
                                if first { row } else { None }
                            }
                            Err(error) => {
                                tracing::warn!(
                                    "failed to record Emacs reasoning activity: {error}"
                                );
                                None
                            }
                        };
                        if let Some(row) = row {
                            server.append_lines("tool-render", turn, vec![row]).await;
                        }
                    }
                    let preview = preview_text(&safe);
                    server
                        .broadcast_event(
                            "reasoning",
                            format!(
                                " :turn {} :preview {}{}",
                                turn,
                                sexp_quote(&preview),
                                artifact_field(artifact.as_ref()),
                            ),
                        )
                        .await;
                }
                AgentEvent::Token(text) => {
                    let safe = sanitize_output(&text);
                    if safe.is_empty() {
                        continue;
                    }
                    server.activity.lock().await.current = None;
                    response_buf.push_str(&safe);
                    {
                        let mut mutable = server.mutable.lock().await;
                        if let Some((active_turn, active_response)) = &mut mutable.active_response
                            && *active_turn == turn
                        {
                            active_response.push_str(&safe);
                        }
                    }
                    stream_render.mark_dirty();
                    if stream_render.flush_due(Instant::now()) {
                        flush_streamed_response(
                            &server,
                            turn,
                            assistant_index,
                            &response_buf,
                            &mut response_start_line,
                            &mut stream_render,
                        )
                        .await;
                    }
                }
                AgentEvent::ToolCall {
                    id,
                    call_id,
                    name,
                    args,
                    reasoning,
                } => {
                    if response_start_line.is_some() {
                        server
                            .append_lines(
                                "assistant-render",
                                turn,
                                vec![
                                    blank_line()
                                        .with_source(assistant_index, MessageRole::Assistant),
                                ],
                            )
                            .await;
                    }
                    {
                        let mut mutable = server.mutable.lock().await;
                        if let Some((active_turn, active_response)) = &mut mutable.active_response
                            && *active_turn == turn
                        {
                            active_response.clear();
                        }
                    }
                    // The segment ends here, so its log entry gets its final size.
                    finalize_thinking_segment(
                        &server,
                        turn,
                        assistant_index,
                        reasoning_segment,
                        format!("turn-{segment}"),
                        &reasoning_buf,
                    )
                    .await;
                    // A later model call may emit a new reasoning stream after this
                    // tool result. Keep its text and artifact separate so the new
                    // trace neither repeats nor overwrites the previous trace.
                    advance_reasoning_render_segment(
                        &mut reasoning_buf,
                        &mut reasoning_segment,
                        &mut thinking_recorded_at,
                    );
                    let _render_guard = server.tool_render_lock.lock().await;
                    let summary = format_tool_call_summary(&name, &args);
                    let message_index;
                    {
                        let mut session = server.session.lock().await;
                        session.add_partial_assistant_output(&response_buf, reasoning);
                        message_index = session.messages.len();
                        if !response_buf.trim().is_empty() {
                            segment = message_index;
                        }
                        session.add_tool_call_structured(&name, &args, &id, call_id.as_deref());
                        if !server.cli.no_session {
                            crate::session::storage::save_session(&session)?;
                        }
                    }
                    response_buf.clear();
                    response_start_line = None;
                    stream_render.reset(Instant::now());
                    if compact_activity_tool(&name) {
                        start_activity_call(&server, turn, message_index, &id, &summary, &args)
                            .await?;
                    } else {
                        server.activity.lock().await.current = None;
                    }
                    if name != "task" && name != "todo_write" && !compact_activity_tool(&name) {
                        server
                            .append_lines(
                                "tool-render",
                                turn,
                                vec![{
                                    let live = server
                                        .mutable
                                        .lock()
                                        .await
                                        .active_live_output
                                        .get(id.as_str())
                                        .map(|live| live.artifact.clone());
                                    tool_call_row(&summary, live, "live output")
                                        .with_source(message_index, MessageRole::ToolCall)
                                }],
                            )
                            .await;
                    }
                    if name != "task" {
                        server
                            .broadcast_event(
                                "tool-call",
                                format!(
                                    " :turn {} :name {} :summary {} :args {}",
                                    turn,
                                    sexp_quote(&name),
                                    sexp_quote(&summary),
                                    sexp_quote(&args.to_string()),
                                ),
                            )
                            .await;
                    }
                }
                AgentEvent::SubagentToolCall { name, args } => {
                    server.activity.lock().await.current = None;
                    let summary = format_tool_call_summary(&name, &args);
                    {
                        let mut session = server.session.lock().await;
                        session.add_subagent_tool_call(&name, &args);
                        if !server.cli.no_session {
                            crate::session::storage::save_session(&session)?;
                        }
                    }
                    let lines = subagent_session_link(&name, &args)
                        .map(|line| vec![line])
                        .unwrap_or_else(|| {
                            vec![WireLine::new(
                                format!("⌥ {}", sanitize_output(&summary)),
                                "zs-tool",
                            )]
                        });
                    server.append_lines("tool-render", turn, lines).await;
                    server
                        .broadcast_event(
                            "subagent-tool-call",
                            format!(
                                " :turn {} :name {} :summary {} :args {}",
                                turn,
                                sexp_quote(&name),
                                sexp_quote(&summary),
                                sexp_quote(&args.to_string()),
                            ),
                        )
                        .await;
                }
                AgentEvent::ToolResult {
                    id,
                    call_id,
                    name,
                    output,
                    media: _result_media,
                    loaded_context,
                    duration_ms,
                    display_artifact,
                    is_error,
                } => {
                    if matches!(name.as_str(), "bash" | "shell") {
                        server
                            .mutable
                            .lock()
                            .await
                            .active_live_output
                            .remove(id.as_str());
                    }
                    let message = {
                        let mut session = server.session.lock().await;
                        session.add_live_tool_result(
                            &name,
                            &output,
                            &id,
                            call_id.as_deref(),
                            loaded_context,
                            duration_ms,
                        );
                        if let Some(result) = session
                            .messages
                            .last_mut()
                            .and_then(|message| message.tool_result.as_mut())
                        {
                            result.status = Some(if is_error {
                                crate::session::ToolResultStatus::Failed
                            } else {
                                crate::session::ToolResultStatus::Complete
                            });
                        }
                        #[cfg(feature = "multimodal")]
                        {
                            session.attach_tool_media(&_result_media)?;
                            session.refresh_audio_usage();
                        }
                        if let Some(display) = display_artifact
                            && let Ok(path) = if display.kind == "read-source" {
                                crate::session::storage::save_named_tool_output(
                                    &session.id,
                                    &display.label,
                                    &display.contents,
                                )
                            } else {
                                crate::session::storage::save_named_tool_output(
                                    &session.id,
                                    &format!("{}.{}", display.label, display.extension),
                                    &display.contents,
                                )
                            }
                            && let Some(result) = session
                                .messages
                                .last_mut()
                                .and_then(|message| message.tool_result.as_mut())
                        {
                            result.display_path = Some(path.to_string_lossy().into_owned().into());
                        }
                        if !server.cli.no_session {
                            crate::session::storage::save_session(&session)?;
                        }
                        assistant_index = session.messages.len();
                        session
                            .messages
                            .last()
                            .expect("tool result was added")
                            .clone()
                    };
                    emit_tool_result_message(&server, turn, &message).await?;
                }
                AgentEvent::Retry {
                    attempt,
                    delay_ms,
                    message,
                    continuing,
                } => {
                    if continuing {
                        let mut session = server.session.lock().await;
                        session.add_partial_assistant_output(&response_buf, Vec::new());
                        session.add_message(MessageRole::User, "Go");
                        if !server.cli.no_session {
                            crate::session::storage::save_session(&session)?;
                        }
                        drop(session);
                        response_buf.clear();
                        response_start_line = None;
                        stream_render.reset(Instant::now());
                        advance_reasoning_render_segment(
                            &mut reasoning_buf,
                            &mut reasoning_segment,
                            &mut thinking_recorded_at,
                        );
                        server
                            .append_lines(
                                "retry-continuation-render",
                                turn,
                                vec![WireLine::new("> Go", "zs-user")],
                            )
                            .await;
                    }
                    let text = format!(
                        "retrying provider request #{} in {:.1}s: {}",
                        attempt,
                        delay_ms as f64 / 1000.0,
                        sanitize_output(&message)
                    );
                    server
                        .append_lines("retry-render", turn, vec![WireLine::new(text, "zs-muted")])
                        .await;
                    server
                        .broadcast_event(
                            "retry",
                            format!(
                                " :turn {} :attempt {} :delay-ms {} :message {}",
                                turn,
                                attempt,
                                delay_ms,
                                sexp_quote(&message)
                            ),
                        )
                        .await;
                }
                AgentEvent::CompletionCall {
                    call_index,
                    usage,
                    duration_ms,
                } => {
                    let context_window = {
                        let mut session = server.session.lock().await;
                        session.add_provider_call(call_index, usage, duration_ms);
                        if !server.cli.no_session {
                            crate::session::storage::save_session(&session)?;
                        }
                        session.context_window
                    };
                    server
                        .broadcast_event(
                            "completion-call",
                            format!(
                                " :turn {} :call-index {} :input-tokens {} :output-tokens {} :reasoning-tokens {} :tokens {} :context-window {} :duration-ms {}",
                                turn, call_index, usage.input_tokens, usage.output_tokens, usage.reasoning_tokens, usage.context_tokens(), context_window, duration_ms,
                            ),
                        )
                        .await;
                    let pressure = if server.cli.no_session {
                        None
                    } else {
                        match should_mid_turn_compact(
                            usage.input_tokens,
                            context_window,
                            &server.cfg,
                            &mut awaiting_compaction_relief,
                        ) {
                            Ok(pressure) => pressure,
                            Err(message) => {
                                runner.abort_handle.abort();
                                persist_partial_assistant_output(
                                    &server,
                                    &response_buf,
                                    Vec::new(),
                                )
                                .await?;
                                {
                                    let mut mutable = server.mutable.lock().await;
                                    mutable.last_error = Some(message.to_string());
                                    mutable.active_response = None;
                                }
                                server
                                    .append_lines(
                                        "error-render",
                                        turn,
                                        vec![WireLine::new(
                                            format!("error: {message}"),
                                            "zs-error",
                                        )],
                                    )
                                    .await;
                                server
                                    .broadcast_event(
                                        "error",
                                        format!(" :turn {} :message {}", turn, sexp_quote(message)),
                                    )
                                    .await;
                                return Ok(None);
                            }
                        }
                    };
                    if pressure.is_none() && !awaiting_compaction_relief {
                        continued_after_auto_compact = false;
                    }
                    if let Some(pressure) = pressure {
                        if let Some(handle) = server.mutable.lock().await.abort_handle.take() {
                            handle.abort();
                        }
                        {
                            let mut mutable = server.mutable.lock().await;
                            if let Some((active_turn, active_response)) =
                                &mut mutable.active_response
                                && *active_turn == turn
                            {
                                active_response.clear();
                            }
                        }
                        server
                            .broadcast_event(
                                "compact-started",
                                format!(
                                    " :turn {} :auto t :mid-turn t :pressure {}",
                                    turn,
                                    (pressure * 100.0).round() as u64
                                ),
                            )
                            .await;
                        persist_partial_assistant_output(&server, &response_buf, Vec::new())
                            .await?;
                        match compact_session(&server, None).await {
                            Ok(outcome) => {
                                finish_auto_compact(
                                    &server,
                                    turn,
                                    &outcome,
                                    " :auto t :mid-turn t",
                                )
                                .await;
                                if !outcome.compacted {
                                    return Ok(None);
                                }
                                awaiting_compaction_relief = true;
                                response_buf.clear();
                                response_start_line = None;
                                stream_render.reset(Instant::now());
                                advance_reasoning_render_segment(
                                    &mut reasoning_buf,
                                    &mut reasoning_segment,
                                    &mut thinking_recorded_at,
                                );
                                let history = {
                                    let session = server.session.lock().await;
                                    assistant_index = session.messages.len();
                                    convert_history(&session)
                                };
                                runner = agent.clone().spawn_in_turn(
                                    mid_turn_continue_prompt(),
                                    history,
                                    budget.clone(),
                                );
                                {
                                    let mut mutable = server.mutable.lock().await;
                                    mutable.abort_handle = Some(runner.abort_handle.clone());
                                }
                                continue;
                            }
                            Err(e) => {
                                server
                                    .broadcast_event(
                                        "error",
                                        format!(
                                            " :turn {} :message {}",
                                            turn,
                                            sexp_quote(&format!("mid-turn compact error: {e}"))
                                        ),
                                    )
                                    .await;
                            }
                        }
                        return Ok(None);
                    }
                }
                AgentEvent::Done {
                    response,
                    usage,
                    context_usage,
                    reasoning,
                } => {
                    // The turn ends here, so any reasoning still streaming gets its
                    // final size in the activity log.
                    finalize_thinking_segment(
                        &server,
                        turn,
                        assistant_index,
                        reasoning_segment,
                        format!("turn-{segment}"),
                        &reasoning_buf,
                    )
                    .await;
                    let cols = {
                        let mut mutable = server.mutable.lock().await;
                        if mutable
                            .active_response
                            .as_ref()
                            .is_some_and(|(active_turn, _)| *active_turn == turn)
                        {
                            mutable.active_response = None;
                        }
                        mutable.cols
                    };
                    let start = match response_start_line {
                        Some(start) => start,
                        None => server.mutable.lock().await.line_count,
                    };
                    let mut provider_usage = crate::session::SessionTokenUsage::from(context_usage);
                    provider_usage.reasoning_tokens = usage.reasoning_tokens;
                    let mut lines = with_source_lines(
                        render_assistant_final_lines(&response, Some(provider_usage), cols),
                        assistant_index,
                        MessageRole::Assistant,
                    );
                    let latex_items =
                        attach_latex_metadata(&server, turn, start, &response, &mut lines).await;
                    if let Some((offset, suffix)) = stream_render.replace(lines, Instant::now()) {
                        server
                            .send_render_event("assistant-render", turn, start + offset, suffix)
                            .await;
                    }
                    let (
                        tokens,
                        context_window,
                        billable_input_tokens,
                        billable_output_tokens,
                        billable_reasoning_tokens,
                    ) = {
                        let mut session = server.session.lock().await;
                        session.add_message_with_reasoning_and_usage(
                            MessageRole::Assistant,
                            &response,
                            reasoning,
                            Some(provider_usage),
                        );
                        if memory.is_some() {
                            session
                                .hindsight
                                .get_or_insert_with(Default::default)
                                .record("assistant", &response);
                        }
                        let billable_input_tokens = usage.billable_input_tokens();
                        let billable_output_tokens = usage.billable_output_tokens();
                        session.total_input_tokens = session
                            .total_input_tokens
                            .saturating_add(billable_input_tokens);
                        session.total_cached_input_tokens = session
                            .total_cached_input_tokens
                            .saturating_add(usage.cached_input_tokens);
                        session.total_output_tokens = session
                            .total_output_tokens
                            .saturating_add(billable_output_tokens);
                        session.total_reasoning_tokens = session
                            .total_reasoning_tokens
                            .saturating_add(usage.reasoning_tokens);
                        // Anthropic reports `input_tokens` excluding the cache
                        // tiers it still bills, so price the billable count.
                        session.total_cost += crate::pricing::estimate_cost(
                            crate::pricing::billable_input_tokens(
                                server.cfg.is_anthropic_native(&session.provider),
                                usage.input_tokens,
                                usage.cached_input_tokens,
                                usage.cache_creation_input_tokens,
                            ),
                            billable_output_tokens,
                            session.input_token_cost,
                            session.output_token_cost,
                        );
                        let calibration_input = calibration_input_tokens(
                            server.cfg.is_anthropic_native(&session.provider),
                            &context_usage,
                        );
                        session.set_calibration(calibration_input, context_usage.output_tokens);
                        (
                            session.effective_context_tokens(),
                            session.context_window,
                            billable_input_tokens,
                            billable_output_tokens,
                            usage.reasoning_tokens,
                        )
                    };
                    let auto_compacted = if continued_after_auto_compact {
                        false
                    } else {
                        match maybe_auto_compact_session(&server, turn).await {
                            Ok(outcome) => continues_after_auto_compact(&outcome),
                            Err(e) => {
                                server
                                    .broadcast_event(
                                        "error",
                                        format!(
                                            " :turn {} :message {}",
                                            turn,
                                            sexp_quote(&format!("auto-compact error: {e}"))
                                        ),
                                    )
                                    .await;
                                false
                            }
                        }
                    };
                    if !server.cli.no_session {
                        let session = server.session.lock().await;
                        crate::session::storage::save_session(&session)?;
                    }
                    server.update_meta_from_session().await;
                    if !latex_items.is_empty() {
                        server
                            .broadcast_event(
                                "latex-preview-ready",
                                format!(
                                    " :turn {} :items {}",
                                    turn,
                                    latex_items_to_sexp(&latex_items),
                                ),
                            )
                            .await;
                    }
                    if auto_compacted {
                        continued_after_auto_compact = true;
                        awaiting_compaction_relief = true;
                        response_buf.clear();
                        response_start_line = None;
                        stream_render.reset(Instant::now());
                        advance_reasoning_render_segment(
                            &mut reasoning_buf,
                            &mut reasoning_segment,
                            &mut thinking_recorded_at,
                        );
                        let history = {
                            let session = server.session.lock().await;
                            assistant_index = session.messages.len();
                            convert_history(&session)
                        };
                        runner = agent.clone().spawn_in_turn(
                            mid_turn_continue_prompt(),
                            history,
                            budget.clone(),
                        );
                        {
                            let mut mutable = server.mutable.lock().await;
                            mutable.abort_handle = Some(runner.abort_handle.clone());
                            mutable.active_response = Some((turn, String::new()));
                        }
                        continue;
                    }
                    server
                        .broadcast_event(
                            "done",
                            format!(
                                " :turn {} :input-tokens {} :output-tokens {} :reasoning-tokens {} :tokens {} :context-window {}",
                                turn, billable_input_tokens, billable_output_tokens, billable_reasoning_tokens, tokens, context_window,
                            ),
                        )
                        .await;
                    return Ok(Some(response.to_string()));
                }
                AgentEvent::Error { message, reasoning } => {
                    if response_buf.is_empty() && reasoning.is_empty() && reasoning_buf.is_empty() {
                        let body_retry = {
                            let mut session = server.session.lock().await;
                            session.retry_request_body(&message).map(|note| {
                                (note, crate::agent::runner::retry_turn_input(&session))
                            })
                        };
                        if let Some((note, (prompt, history))) = body_retry {
                            trim_activity(&server, turn, assistant_index, &note).await?;
                            runner = agent.clone().spawn_in_turn(prompt, history, budget.clone());
                            server.mutable.lock().await.abort_handle =
                                Some(runner.abort_handle.clone());
                            continue;
                        }
                        let retry = {
                            let mut session = server.session.lock().await;
                            session.retry_audio(&message).map(|note| {
                                (note, crate::agent::runner::retry_turn_input(&session))
                            })
                        };
                        if let Some((note, (prompt, history))) = retry {
                            trim_activity(&server, turn, assistant_index, &note).await?;
                            runner = agent.clone().spawn_in_turn(prompt, history, budget.clone());
                            server.mutable.lock().await.abort_handle =
                                Some(runner.abort_handle.clone());
                            continue;
                        }
                    }
                    persist_partial_assistant_output(&server, &response_buf, reasoning).await?;
                    if should_recover_context_limit(
                        &message,
                        &server.cfg,
                        server.cli.no_session,
                        awaiting_compaction_relief,
                    ) {
                        runner.abort_handle.abort();
                        server
                            .broadcast_event(
                                "compact-started",
                                format!(" :turn {} :auto t :context-limit t", turn),
                            )
                            .await;
                        match compact_session(&server, None).await {
                            Ok(outcome) if outcome.compacted => {
                                finish_auto_compact(
                                    &server,
                                    turn,
                                    &outcome,
                                    " :auto t :context-limit t",
                                )
                                .await;
                                awaiting_compaction_relief = true;
                                response_buf.clear();
                                response_start_line = None;
                                stream_render.reset(Instant::now());
                                advance_reasoning_render_segment(
                                    &mut reasoning_buf,
                                    &mut reasoning_segment,
                                    &mut thinking_recorded_at,
                                );
                                let history = {
                                    let session = server.session.lock().await;
                                    assistant_index = session.messages.len();
                                    convert_history(&session)
                                };
                                runner = agent.clone().spawn_in_turn(
                                    mid_turn_continue_prompt(),
                                    history,
                                    budget.clone(),
                                );
                                let mut mutable = server.mutable.lock().await;
                                mutable.abort_handle = Some(runner.abort_handle.clone());
                                mutable.active_response = Some((turn, String::new()));
                                continue;
                            }
                            Ok(outcome) => {
                                finish_auto_compact(
                                    &server,
                                    turn,
                                    &outcome,
                                    " :auto t :context-limit t",
                                )
                                .await;
                            }
                            Err(error) => {
                                server
                                    .broadcast_event(
                                        "error",
                                        format!(
                                            " :turn {} :message {}",
                                            turn,
                                            sexp_quote(&format!(
                                                "context-limit compact error: {error}"
                                            ))
                                        ),
                                    )
                                    .await;
                            }
                        }
                    }
                    {
                        let mut mutable = server.mutable.lock().await;
                        mutable.last_error = Some(message.to_string());
                        if mutable
                            .active_response
                            .as_ref()
                            .is_some_and(|(active_turn, _)| *active_turn == turn)
                        {
                            mutable.active_response = None;
                        }
                    }
                    server
                        .append_lines(
                            "error-render",
                            turn,
                            vec![WireLine::new(
                                format!("error: {}", sanitize_output(&message)),
                                "zs-error",
                            )],
                        )
                        .await;
                    server
                        .broadcast_event(
                            "error",
                            format!(" :turn {} :message {}", turn, sexp_quote(&message)),
                        )
                        .await;
                    return Ok(None);
                }
            }
        }

        flush_streamed_response(
            &server,
            turn,
            assistant_index,
            &response_buf,
            &mut response_start_line,
            &mut stream_render,
        )
        .await;
        let (should_report, should_persist) = {
            let mut mutable = server.mutable.lock().await;
            let should_persist = mutable
                .active_response
                .as_ref()
                .is_some_and(|(active_turn, _)| *active_turn == turn);
            if should_persist {
                mutable.active_response = None;
            }
            (should_report_agent_ended(&mutable, turn), should_persist)
        };
        if should_persist {
            persist_partial_assistant_output(&server, &response_buf, Vec::new()).await?;
        }
        if should_report {
            server
                .broadcast_event(
                    "error",
                    format!(
                        " :turn {} :message {}",
                        turn,
                        sexp_quote("agent ended without response")
                    ),
                )
                .await;
        }
        Ok(None)
    }

    fn should_report_agent_ended(mutable: &MutableState, turn: u64) -> bool {
        mutable.running && mutable.turn == turn
    }

    #[cfg(feature = "loop")]
    enum NextLoop {
        None,
        Stopped {
            reason: &'static str,
        },
        Start {
            turn: u64,
            prompt: String,
            fields: String,
        },
    }

    #[cfg(feature = "loop")]
    async fn continue_loop_after_turn(
        server: Arc<Server>,
        completed_turn: u64,
        response: String,
    ) -> NextLoop {
        let current = {
            let mutable = server.mutable.lock().await;
            mutable
                .loop_state
                .as_ref()
                .filter(|ls| ls.active)
                .map(|ls| {
                    let summary: String = response
                        .chars()
                        .take(crate::extras::r#loop::SUMMARY_TRUNCATION_CHARS)
                        .collect();
                    (ls.iteration, ls.build_prompt(), ls.run_cmd.clone(), summary)
                })
        };
        let Some((iteration, prompt, run_cmd, summary)) = current else {
            return NextLoop::None;
        };

        let validation_output = run_loop_validation(run_cmd.as_deref()).await;
        if let Err(e) = crate::extras::r#loop::transcript::save_iteration(
            &server.current_session_id().await,
            iteration,
            &prompt,
            &response,
            validation_output.as_deref(),
            &summary,
        ) {
            tracing::warn!("failed to save Emacs loop transcript: {e}");
        }

        let mut dismiss_attention = false;
        let next = {
            let mut mutable = server.mutable.lock().await;
            if mutable.turn != completed_turn || mutable.running {
                NextLoop::None
            } else if let Some(ls) = mutable.loop_state.as_mut().filter(|ls| ls.active) {
                ls.last_summary = Some(summary);
                ls.last_run_output = validation_output;
                ls.iteration = ls.iteration.saturating_add(1);
                if ls.should_stop() {
                    ls.active = false;
                    mutable.loop_state = None;
                    NextLoop::Stopped { reason: "max" }
                } else {
                    let prompt = ls.build_prompt();
                    let fields = loop_fields(ls);
                    mutable.running = true;
                    mutable.turn = mutable.turn.saturating_add(1);
                    dismiss_attention = true;
                    NextLoop::Start {
                        turn: mutable.turn,
                        prompt,
                        fields,
                    }
                }
            } else {
                NextLoop::None
            }
        };
        if dismiss_attention {
            dismiss_attention_marker(&server).await;
        }
        next
    }

    async fn dismiss_attention_marker(server: &Arc<Server>) {
        if server.btw {
            return;
        }
        let session_id = server.current_session_id().await;
        if let Err(e) =
            crate::extras::emacs_attention::dismiss_in(&server.attention_root, &session_id)
        {
            tracing::warn!("failed to dismiss Emacs attention marker: {e}");
        }
    }

    async fn mark_attention(server: &Arc<Server>, reason: &str) {
        if server.btw {
            return;
        }
        let session_id = server.current_session_id().await;
        if let Err(e) = crate::extras::emacs_attention::mark_in(&server.attention_root, &session_id)
        {
            tracing::warn!("failed to mark Emacs attention {reason}: {e}");
        }
    }

    #[cfg(feature = "loop")]
    async fn run_loop_validation(run_cmd: Option<&str>) -> Option<String> {
        let cmd = run_cmd?.trim();
        if cmd.is_empty() {
            return None;
        }
        let shell = if cfg!(windows) { "powershell" } else { "sh" };
        let shell_arg = if cfg!(windows) { "-Command" } else { "-c" };
        match ProcessCommand::new(shell)
            .arg(shell_arg)
            .arg(cmd)
            .output()
            .await
        {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                if stderr.is_empty() {
                    Some(stdout)
                } else if stdout.is_empty() {
                    Some(stderr)
                } else {
                    Some(format!("{}\n{}", stdout, stderr))
                }
            }
            Err(e) => Some(format!("error: {e}")),
        }
    }

    fn permission_request_fields(request: u64, tool: &str, input: &str) -> String {
        format!(
            " :request {} :tool {} :input {} :suggested-pattern {}",
            request,
            sexp_quote(tool),
            sexp_quote(input),
            sexp_quote(&suggest_pattern(tool, input)),
        )
    }

    fn ask_event(id: u64, req: &AskRequest) -> (&'static str, String) {
        if let Some(options) = &req.options {
            let choices = options
                .iter()
                .map(|s| sexp_quote(s))
                .collect::<Vec<_>>()
                .join(" ");
            (
                "question-request",
                format!(
                    " :request {id} :question {} :options ({choices})",
                    sexp_quote(&req.input)
                ),
            )
        } else {
            (
                "permission-request",
                permission_request_fields(id, &req.tool, &req.input),
            )
        }
    }

    async fn handle_question_answer(
        server: &Arc<Server>,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> anyhow::Result<()> {
        let id = u64_arg(cmd, "request").context("missing question id")?;
        let decision = match atom_arg(cmd, "decision").as_deref() {
            Some("cancel") => UserDecision::Deny,
            Some("answer") => UserDecision::Answer(
                string_arg(cmd, "text")
                    .filter(|s| !s.trim().is_empty())
                    .context("empty answer")?,
            ),
            _ => anyhow::bail!("expected answer or cancel"),
        };
        let (req, last) = {
            let mut state = server.mutable.lock().await;
            anyhow::ensure!(
                state
                    .pending_permissions
                    .get(&id)
                    .is_some_and(|r| r.options.is_some()),
                "unknown question"
            );
            remove_pending_permission(&mut state.pending_permissions, id)
                .context("unknown question")?
        };
        let sent = req.reply.send(decision).is_ok();
        if last {
            dismiss_attention_marker(server).await;
        }
        server
            .broadcast_event("question-answered", format!(" :request {id}"))
            .await;
        anyhow::ensure!(sent, "question expired");
        send_ok(out, request_arg(cmd), String::new()).await;
        Ok(())
    }

    async fn permission_pump(server: Arc<Server>, mut ask_rx: AskReceiver) {
        while let Some(req) = ask_rx.recv().await {
            let (event, fields) = {
                let mut mutable = server.mutable.lock().await;
                mutable
                    .pending_permissions
                    .retain(|_, r| !r.reply.is_closed());
                let id = mutable.next_permission_id;
                mutable.next_permission_id = mutable.next_permission_id.saturating_add(1);
                if req.reply.is_closed() {
                    continue;
                }
                if req.options.is_none() && mutable.running && mutable.permission_wait.is_none() {
                    use crate::extras::status_signals::{BlockedReason, blocked_scope};
                    mutable.permission_wait =
                        blocked_scope(server.status_signals.as_ref(), BlockedReason::Permission);
                }
                let event = ask_event(id, &req);
                if let (Some(channel), Some(options)) = (server.telegram.get(), &req.options) {
                    channel.post(
                        format!(
                            "{}\n{}\nUse Reply to answer.",
                            req.input,
                            options.join("\n")
                        ),
                        Some(id),
                    );
                }
                mutable.pending_permissions.insert(id, req);
                event
            };
            mark_attention(
                &server,
                if event == "question-request" {
                    "for user input"
                } else {
                    "for permission request"
                },
            )
            .await;
            server.broadcast_event(event, fields).await;
        }
    }

    async fn live_output_pump(server: Arc<Server>, mut rx: mpsc::Receiver<LiveToolOutputRequest>) {
        while let Some(req) = rx.recv().await {
            let turn = server.mutable.lock().await.turn;
            let artifact = match server
                .create_artifact(
                    turn,
                    "live-tool-output",
                    &format!("{}-live-output", req.tool),
                    "",
                )
                .await
            {
                Ok(artifact) => artifact,
                Err(e) => {
                    tracing::warn!("failed to create live {} output artifact: {e}", req.tool);
                    let _ = req.reply.send(None);
                    continue;
                }
            };
            let path = artifact.path.clone();
            let _render_guard = server.tool_render_lock.lock().await;
            server.mutable.lock().await.active_live_output.insert(
                req.call_id.clone(),
                ActiveLiveOutput {
                    artifact: artifact.clone(),
                    path: path.clone(),
                    started_at: Instant::now(),
                },
            );
            update_tool_call_row(
                &server,
                turn,
                &req.call_id,
                Some(artifact),
                &live_output_line_text(&req.command),
            )
            .await;
            let _ = req.reply.send(Some(path));
        }
    }

    async fn render_session_lines(server: &Arc<Server>, cols: usize) -> Vec<WireLine> {
        let _render_guard = server.tool_render_lock.lock().await;
        let session = server.session.lock().await.clone();
        let assistant_index = session.messages.len();
        let context = server.context.lock().await.clone();
        let mut lines = render_session_lines_for(
            &session,
            &server.cli,
            &server.cfg,
            &context,
            cols,
            Some(server),
            SessionRenderView::Compact,
        )
        .await;
        let active_response = server.mutable.lock().await.active_response.clone();
        if let Some((_, response)) = active_response
            && !response.is_empty()
        {
            lines.extend(with_source_lines(
                render_assistant_lines(&response, cols, false),
                assistant_index,
                MessageRole::Assistant,
            ));
        }
        lines
    }

    async fn create_render_artifact(
        server: Option<&Arc<Server>>,
        turn: u64,
        kind: &'static str,
        label: &str,
        contents: &str,
    ) -> anyhow::Result<ArtifactInfo> {
        if let Some(server) = server {
            return server.create_artifact(turn, kind, label, contents).await;
        }
        let dir = crate::session::storage::data_dir().join("archive-activity");
        ensure_private_dir(&dir)?;
        let path = dir.join(format!(
            "{}-{}.txt",
            safe_filename(label),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::write(&path, contents).await?;
        Ok(ArtifactInfo {
            kind,
            path,
            mime: "text/plain; charset=utf-8",
            bytes: contents.len(),
            preview: preview_text(contents),
            ephemeral: false,
        })
    }

    // Rebuild referenced renders from the canonical calls, never from a widget,
    // a page's diagnostic text, or the (now expired) live preview cache.
    fn saved_html<'a>(
        session: &'a Session,
        index: usize,
        results: &HashMap<&str, usize>,
    ) -> Option<&'a str> {
        let args = &session.messages[index].tool_call.as_ref()?.arguments;
        let source = args.get("html").and_then(|v| v.as_str());
        let Some(id) = args.get("preview_id").filter(|v| !v.is_null()) else {
            return source.filter(|s| html::valid_source(s));
        };
        let id = id.as_str()?;
        if source.is_some() {
            return None;
        }
        for (i, msg) in session.messages[..index].iter().enumerate().rev() {
            // An automatic retry can insert a user message between the two calls.
            // Live execution already checked the ID against that turn's cache.
            if let Some(call) = &msg.tool_call
                && call.name == "html_preview"
                && let Some(&j) = results.get(call.id.as_str())
                && i < j
                && j < index
                && let Some(result) = &session.messages[j].tool_result
                && result.name == call.name
                && result.status == Some(crate::session::ToolResultStatus::Complete)
                && let Some(source) = call.arguments.get("html").and_then(|v| v.as_str())
                && html::valid_source(source)
                && html::preview_id(source) == id
            {
                return Some(source);
            }
        }
        None
    }
    async fn render_activity_message(
        server: Option<&Arc<Server>>,
        activity: &mut ActivityState,
        running: bool,
        session: &Session,
        index: usize,
        turn: usize,
        results: &HashMap<&str, usize>,
        current: &mut Option<String>,
        positions: &mut HashMap<String, usize>,
        out: &mut Vec<WireLine>,
    ) -> anyhow::Result<bool> {
        let msg = &session.messages[index];
        if let Some(call) = msg.tool_call.as_ref()
            && compact_activity_tool(&call.name)
        {
            // Use the same segment anchor as live calls.
            let key = format!("turn-{turn}");
            activity.calls.insert(call.id.to_string(), key.clone());
            *current = Some(key.clone());
            let live = running
                && activity
                    .groups
                    .get(&key)
                    .is_some_and(|log| log.pending.contains_key(call.id.as_str()));
            if !activity.groups.contains_key(&key) {
                activity.groups.insert(
                    key.clone(),
                    ActivityLog {
                        artifact: create_render_artifact(server, 0, "activity-log", "activity", "")
                            .await?,
                        message_index: index,
                        calls: 0,
                        pending: Default::default(),
                        results: Default::default(),
                        failed: 0,
                        unknown: 0,
                        interrupted: Default::default(),
                        exceptions: Default::default(),
                        thinking: Vec::new(),
                    },
                );
            }
            activity.calls.insert(call.id.to_string(), key.clone());
            let log = activity.groups.get_mut(&key).unwrap();
            log.add_call(&call.id, &msg.content, &call.arguments)
                .await?;
            if !results.contains_key(call.id.as_str()) && !live {
                log.pending.remove(call.id.as_str());
                if log.interrupted.insert(call.id.to_string()) {
                    log.append_record(format!(
                        "(:id {} :status interrupted)",
                        sexp_quote(&call.id)
                    ))
                    .await?;
                }
            }
            let position = *positions.entry(key).or_insert_with(|| {
                log.message_index = index;
                out.push(log.row());
                out.len() - 1
            });
            out[position] = log.row();
            // Live HTML is client-only. On replay reserve a logical row at the
            // call site, not at the first (grouped) activity of the turn.
            if call.name == "html_render"
                && let Some(&result_index) = results.get(call.id.as_str())
                && result_index > index
                && let Some(result) = &session.messages[result_index].tool_result
                && result.name == call.name
                && result.status == Some(crate::session::ToolResultStatus::Complete)
                && let Some(source) = saved_html(session, index, results)
            {
                let title = call
                    .arguments
                    .get("title")
                    .and_then(|v| v.as_str())
                    .filter(|s| s.chars().count() <= 200 && !s.chars().any(char::is_control));
                let mut row = WireLine::new(
                    format!("[HTML] {}", title.unwrap_or("Document")),
                    "zs-muted",
                )
                .with_source(index, msg.role);
                row.html = Some(Box::new((source.to_owned(), title.map(str::to_owned))));
                out.push(row);
            }
            return Ok(true);
        }
        if let Some(result) = msg.tool_result.as_ref() {
            if let Some(key) = activity.calls.get(result.id.as_str()).cloned()
                && let Some(&position) = positions.get(&key)
                && let Some(log) = activity.groups.get_mut(&key)
            {
                if !log.results.contains(result.id.as_str()) {
                    let rendered = render_tool_result_message(msg, server, 0).await;
                    log.add_result(result, &rendered.lines).await?;
                    let exceptions = tool_exception_lines(session, msg, rendered.artifact);
                    if !exceptions.is_empty() {
                        log.exceptions.insert(result.id.to_string(), exceptions);
                    }
                }
                out[position] = log.row();
                if let Some(exceptions) = log.exceptions.get(result.id.as_str()) {
                    out.extend(
                        exceptions
                            .iter()
                            .cloned()
                            .map(|line| line.with_source(index, msg.role)),
                    );
                }
                if log.pending.is_empty() {
                    activity.pending_groups.remove(&key);
                }
                return Ok(true);
            }
        }
        if msg.role != MessageRole::ToolResult {
            *current = None;
        }
        Ok(false)
    }

    #[derive(Clone, Copy)]
    enum SessionRenderView {
        Compact,
        CompactWithLatex,
    }

    // A successful todo_write replaces the open list. Once closed, retain it
    // in the transcript and anchor the next list at its own message index.
    fn plan_rows(session: &Session) -> HashMap<usize, WireLine> {
        let mut calls = HashMap::new();
        let mut rows = HashMap::new();
        let mut anchor = None;
        for (index, msg) in session.messages.iter().enumerate() {
            if let Some(call) = &msg.tool_call
                && call.name == "todo_write"
            {
                calls.insert(call.id.as_str(), &call.arguments);
            }
            let Some(result) = &msg.tool_result else {
                continue;
            };
            if result.name != "todo_write"
                || !matches!(
                    result.status,
                    Some(crate::session::ToolResultStatus::Complete)
                )
            {
                continue;
            }
            let Some(args) = calls.remove(result.id.as_str()) else {
                continue;
            };
            let Ok(plan) =
                serde_json::from_value::<crate::agent::tools::todo::TodoWriteArgs>(args.clone())
            else {
                continue;
            };
            let start = *anchor.get_or_insert(index);
            let mut row = WireLine::new(format!("Plan · {} tasks", plan.todos.len()), "zs-muted")
                .with_source(start, MessageRole::ToolResult);
            let items = plan
                .todos
                .iter()
                .map(|item| {
                    format!(
                        "(:text {} :status {} :priority {})",
                        sexp_quote(&sanitize_output(&item.content)),
                        sexp_quote(&item.status),
                        sexp_quote(&item.priority)
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            row.plan = Some(format!(" :plan ({items})"));
            rows.insert(index, row);
            if plan
                .todos
                .iter()
                .all(|item| matches!(item.status.as_str(), "completed" | "cancelled"))
            {
                anchor = None;
            }
        }
        rows
    }

    async fn render_session_lines_for(
        session: &Session,
        cli: &Cli,
        cfg: &Config,
        context: &ContextFiles,
        cols: usize,
        server: Option<&Arc<Server>>,
        view: SessionRenderView,
    ) -> Vec<WireLine> {
        let include_latex = matches!(view, SessionRenderView::CompactWithLatex);
        let mut out = Vec::new();
        if let Ok(Some(path)) = crate::session::storage::previous_compaction_archive(session) {
            let url = format!("zerostack-archive:{}", path.display());
            let mut line = WireLine::new("Previous session before compaction", "zs-link");
            line.spans = vec![WireSpan {
                text: line.text.clone(),
                face: "zs-link",
                url: Some(url),
                image: None,
            }];
            out.push(line);
            out.push(blank_line());
        }
        if context.agents.is_some() {
            out.push(WireLine::new("[system] loaded AGENTS.md", "zs-muted"));
            out.push(blank_line());
        }
        #[cfg(feature = "archmd")]
        if context.architecture.is_some() {
            out.push(WireLine::new("[system] loaded ARCHITECTURE.md", "zs-muted"));
            out.push(blank_line());
        }
        let has_compaction_summary = session
            .messages
            .first()
            .is_some_and(|msg| msg.role == MessageRole::System);
        if !session.compactions.is_empty() && !has_compaction_summary {
            out.push(WireLine::new(
                format!(
                    "compacted {} times (saved ~{} tokens)",
                    session.compactions.len(),
                    session
                        .compactions
                        .last()
                        .map(|c| c.token_savings)
                        .unwrap_or(0),
                ),
                "zs-muted",
            ));
            out.push(blank_line());
        }
        let results: HashMap<&str, usize> = session
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, msg)| {
                msg.tool_result
                    .as_ref()
                    .map(|result| (result.id.as_str(), index))
            })
            .collect();
        let mut plans = plan_rows(session);
        let mut plan_positions = HashMap::new();
        let mut grouped_results = std::collections::HashSet::new();
        let mut activity_group = None;
        let mut activity_positions = HashMap::new();
        let running = if let Some(server) = server {
            server.mutable.lock().await.running
        } else {
            false
        };
        let mut offline_activity = ActivityState::default();
        let mut live_activity = if let Some(server) = server {
            Some(server.activity.lock().await)
        } else {
            None
        };
        let activity = live_activity
            .as_deref_mut()
            .unwrap_or(&mut offline_activity);
        activity.sync_session(session);
        // Hindsight rows sit before the message they were recorded for, so a
        // rebuilt transcript keeps them where the live one had them.
        let mut memory_rows = hindsight_trace_rows(session);
        // The daemon counter restarts on resume. Use the same user index as live turns.
        let mut turn = 0usize;
        for (message_index, msg) in session.messages.iter().enumerate() {
            if let Some(rows) = memory_rows.remove(&message_index) {
                out.extend(rows);
            }
            if msg.role == MessageRole::System
                && crate::agent::world_state::is_section(&msg.content)
            {
                continue;
            }
            if let Some(row) = plans.remove(&message_index) {
                if let Some(&pos) = plan_positions.get(&row.message_index) {
                    out[pos] = row;
                } else {
                    plan_positions.insert(row.message_index, out.len());
                    out.push(row);
                }
                continue;
            }
            if msg.tool_call.as_ref().is_some_and(|call| {
                call.name == "todo_write"
                    && results
                        .get(call.id.as_str())
                        .is_some_and(|idx| plans.contains_key(idx))
            }) {
                continue;
            }
            if grouped_results.contains(&message_index) {
                continue;
            }
            if msg.role == MessageRole::User {
                turn = message_index + 1;
            }
            if msg.role == MessageRole::Assistant {
                let reasoning = msg
                    .provider_reasoning
                    .iter()
                    .map(crate::session::ProviderReasoning::display_text)
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !reasoning.is_empty()
                    && let Some(server) = server
                {
                    // Restored reasoning belongs in the message's activity log with
                    // its calls, not in a line of its own.
                    match persist_reasoning_record(
                        server,
                        activity,
                        message_index,
                        turn,
                        &reasoning,
                    )
                    .await
                    {
                        Ok(()) => {
                            let key = format!("turn-{turn}");
                            let log = &activity.groups[&key];
                            let position = *activity_positions.entry(key).or_insert_with(|| {
                                out.push(log.row());
                                out.len() - 1
                            });
                            out[position] = log.row();
                        }
                        Err(error) => {
                            tracing::warn!("failed to restore reasoning activity: {error}");
                        }
                    }
                }
                if !msg.content.trim().is_empty() {
                    turn = message_index + 1;
                }
                if msg.content.is_empty() && msg.tool_call.is_none() {
                    continue;
                }
            }
            {
                match render_activity_message(
                    server,
                    activity,
                    running,
                    session,
                    message_index,
                    turn,
                    &results,
                    &mut activity_group,
                    &mut activity_positions,
                    &mut out,
                )
                .await
                {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!("failed to render compact activity: {error}");
                        out.push(WireLine::new(
                            format!("activity details unavailable: {error}"),
                            "zs-error",
                        ));
                    }
                }
            }
            if let Some(call) = msg.tool_call.as_ref()
                && call.name != "task"
                && call.name != "goal_update"
            {
                if let Some(&result_index) = results.get(call.id.as_str()) {
                    let result_msg = &session.messages[result_index];
                    let rendered =
                        render_tool_result_message(result_msg, server, result_index as u64).await;
                    if let Some(artifact) = rendered.artifact {
                        let duration = result_msg
                            .tool_result
                            .as_ref()
                            .map(|r| r.duration_ms)
                            .unwrap_or(0);
                        let label = format!(
                            "output {}{}",
                            format_bytes(artifact.bytes),
                            tool_duration_suffix(duration)
                        );
                        out.push(
                            tool_call_row(&msg.content, Some(artifact), &label)
                                .with_source(message_index, msg.role),
                        );
                        out.extend(
                            rendered
                                .lines
                                .into_iter()
                                .filter(|line| {
                                    !line.text.starts_with("  output:") && !line.text.is_empty()
                                })
                                .map(|line| {
                                    line.with_source(result_index, MessageRole::ToolResult)
                                }),
                        );
                        grouped_results.insert(result_index);
                        continue;
                    }
                } else if let Some(server) = server {
                    let live = server
                        .mutable
                        .lock()
                        .await
                        .active_live_output
                        .get(call.id.as_str())
                        .map(|live| live.artifact.clone());
                    if live.is_some() {
                        out.push(
                            tool_call_row(&msg.content, live, "live output")
                                .with_source(message_index, msg.role),
                        );
                        continue;
                    }
                }
            }
            if msg.role == MessageRole::ToolCall
                && msg
                    .tool_call
                    .as_ref()
                    .is_some_and(|call| call.name == "task")
            {
                continue;
            }
            match msg.role {
                MessageRole::ToolResult => {
                    out.extend(
                        render_tool_result_message(msg, server, message_index as u64)
                            .await
                            .lines
                            .into_iter()
                            .map(|line| line.with_source(message_index, msg.role)),
                    );
                }
                _ => {
                    let mut lines = render_message_lines(
                        msg.role,
                        &msg.content,
                        &msg.attachments,
                        msg.provider_usage,
                        cols,
                    );
                    if include_latex
                        && msg.role == MessageRole::Assistant
                        && let Some(server) = server
                    {
                        attach_latex_metadata(
                            server,
                            u64::MAX.saturating_sub(message_index as u64),
                            out.len(),
                            &msg.content,
                            &mut lines,
                        )
                        .await;
                    }
                    out.extend(
                        lines
                            .into_iter()
                            .map(|line| line.with_source(message_index, msg.role)),
                    );
                }
            }
        }
        // Rows anchored past the last message (a write-back, or a trace with
        // no message to sit before) end the transcript.
        for rows in memory_rows.into_values() {
            out.extend(rows);
        }

        if session.messages.is_empty() && session.btw_history.is_none() {
            let cwd = std::env::current_dir().ok();
            let cwd_str = cwd
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or(".");
            out.push(WireLine::new(
                format!(
                    "[>] zerostack {} | {} | {}",
                    env!("CARGO_PKG_VERSION"),
                    cli.resolve_model(cfg),
                    cwd_str,
                ),
                "zs-heading",
            ));
            out.push(WireLine::new(
                "──────────────────────────────────────────────────",
                "zs-heading",
            ));
            out.push(WireLine::new(
                "Ready for Emacs; connect to this session socket",
                "zs-normal",
            ));
            out.push(blank_line());
            out.push(blank_line());
        }
        out
    }

    /// Write restored reasoning into the message's activity log, so reopening a
    /// session shows the same `thinking (N KB)` entry as the live turn produced.
    async fn persist_reasoning_record(
        server: &Arc<Server>,
        activity: &mut ActivityState,
        message_index: usize,
        turn: usize,
        reasoning: &str,
    ) -> anyhow::Result<()> {
        let filename = format!("restored-thinking-{message_index}.txt");
        let artifact = server
            .write_artifact_file(message_index as u64, "thinking", &filename, reasoning)
            .await?;
        // Keyed by segment, with one id per message, so a re-render replaces the
        // entry instead of adding another to the same list.
        attach_thinking_record(
            server,
            activity,
            turn as u64,
            format!("turn-{turn}"),
            message_index,
            0,
            artifact.bytes,
            Some(artifact),
        )
        .await?;
        Ok(())
    }

    fn render_message_lines(
        role: MessageRole,
        content: &str,
        attachments: &[crate::session::SessionAttachment],
        provider_usage: Option<crate::session::SessionTokenUsage>,
        cols: usize,
    ) -> Vec<WireLine> {
        match role {
            MessageRole::User => render_user_lines(content, attachments),
            MessageRole::Assistant => render_assistant_final_lines(content, provider_usage, cols),
            MessageRole::System => render_compaction_summary_lines(content),
            MessageRole::ToolCall => render_prefixed_lines("◈", content, "zs-tool"),
            MessageRole::ToolResult => unreachable!("tool results use render_tool_result_message"),
            MessageRole::SubagentToolCall => {
                let lines = markdown_to_wire_lines(content, cols);
                if lines
                    .iter()
                    .any(|line| line.spans.iter().any(|span| span.url.is_some()))
                {
                    lines
                } else {
                    render_prefixed_lines("⌥", content, "zs-tool")
                }
            }
        }
    }

    async fn trim_activity(
        server: &Arc<Server>,
        turn: u64,
        index: usize,
        note: &str,
    ) -> anyhow::Result<()> {
        if !server.cli.no_session {
            crate::session::storage::save_session(&*server.session.lock().await)?;
        }
        let id = format!("trim-{}", uuid::Uuid::new_v4());
        start_activity_call(server, turn, index, &id, note, &serde_json::json!({})).await?;
        let mut activity = server.activity.lock().await;
        let key = activity.calls[&id].clone();
        let log = activity.groups.get_mut(&key).unwrap();
        log.pending.remove(&id);
        log.append_record(format!("(:id {} :status complete)", sexp_quote(&id)))
            .await?;
        if log.pending.is_empty() {
            activity.pending_groups.remove(&key);
        }
        activity.mark_dirty(key);
        Ok(())
    }

    async fn start_activity_call(
        server: &Arc<Server>,
        turn: u64,
        message_index: usize,
        id: &str,
        summary: &str,
        args: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let session = server.session.lock().await;
        let mut activity = server.activity.lock().await;
        activity.sync_session(&session);
        let prompt = session
            .messages
            .iter()
            .rposition(|msg| {
                msg.role == MessageRole::User
                    || (msg.role == MessageRole::Assistant && !msg.content.trim().is_empty())
            })
            .map_or(turn as usize, |index| index + 1);
        drop(session);
        // Anchor each segment after the last visible message.
        let key = format!("turn-{prompt}");
        let first = !activity.groups.contains_key(&key);
        if first {
            activity.groups.insert(
                key.clone(),
                ActivityLog {
                    artifact: server
                        .create_artifact(
                            turn,
                            "activity-log",
                            &format!("activity-{}", uuid::Uuid::new_v4()),
                            "",
                        )
                        .await?,
                    message_index,
                    calls: 0,
                    pending: Default::default(),
                    results: Default::default(),
                    failed: 0,
                    unknown: 0,
                    interrupted: Default::default(),
                    exceptions: Default::default(),
                    thinking: Vec::new(),
                },
            );
        }
        activity.current = Some(key.clone());
        activity.calls.insert(id.to_string(), key.clone());
        let log = activity.groups.get_mut(&key).unwrap();
        log.add_call(id, summary, args).await?;
        let live = server
            .mutable
            .lock()
            .await
            .active_live_output
            .get(id)
            .map(|live| live.artifact.clone());
        if let Some(artifact) = live {
            log.append_record(format!(
                "(:id {} :lines {})",
                sexp_quote(id),
                lines_to_sexp(&[WireLine::with_artifact("live output", "zs-link", artifact)])
            ))
            .await?;
        }
        if first {
            server
                .append_lines("tool-render", turn, vec![log.row()])
                .await;
        } else {
            activity.mark_dirty(key.clone());
        }
        activity.pending_groups.insert(key);
        Ok(())
    }

    async fn interrupt_activity(server: &Server, turn: u64) {
        let mut activity = server.activity.lock().await;
        activity.current = None;
        let pending = std::mem::take(&mut activity.pending_groups);
        for key in pending {
            if let Some(log) = activity.groups.get_mut(&key)
                && !log.pending.is_empty()
            {
                let ids: Vec<_> = log.pending.keys().cloned().collect();
                log.interrupted
                    .extend(log.pending.drain().map(|(id, _)| id));
                if let Err(error) = log
                    .append_record(format!("(:interrupted {})", string_list_to_sexp(&ids)))
                    .await
                {
                    tracing::warn!("failed to append interrupted activity: {error}");
                }
                activity.mark_dirty(key);
            }
        }
        drop(activity);
        flush_activity_rows(server, turn, true).await;
    }

    async fn flush_activity_rows(server: &Server, turn: u64, force: bool) {
        let mut activity = server.activity.lock().await;
        if !force
            && activity
                .next_flush
                .is_none_or(|deadline| Instant::now() < deadline)
        {
            return;
        }
        let dirty = std::mem::take(&mut activity.dirty);
        activity.next_flush = None;
        for key in dirty {
            if let Some(log) = activity.groups.get(&key) {
                update_activity_row(server, turn, log).await;
            }
        }
    }

    async fn update_activity_row(server: &Server, turn: u64, log: &ActivityLog) {
        server
            .broadcast_event(
                "activity-row",
                format!(
                    " :turn {turn} :message-index {} :lines {}",
                    log.message_index,
                    lines_to_sexp(&[log.row()])
                ),
            )
            .await;
    }

    /// Track one reasoning segment in the activity log of a turn or message.
    ///
    /// `artifact` is `Some` when the log should (re)write this segment's entry,
    /// which happens when thinking starts, on a cadence while it streams, and once
    /// more when the segment ends. `None` only updates the row's size in memory.
    async fn attach_thinking_record(
        server: &Arc<Server>,
        activity: &mut ActivityState,
        turn: u64,
        key: String,
        message_index: usize,
        segment: usize,
        bytes: usize,
        artifact: Option<ArtifactInfo>,
    ) -> anyhow::Result<String> {
        if !activity.groups.contains_key(&key) {
            let log_artifact = server
                .create_artifact(
                    turn,
                    "activity-log",
                    &format!("activity-{}", uuid::Uuid::new_v4()),
                    "",
                )
                .await?;
            activity.groups.insert(
                key.clone(),
                ActivityLog {
                    artifact: log_artifact,
                    message_index,
                    calls: 0,
                    pending: Default::default(),
                    results: Default::default(),
                    failed: 0,
                    unknown: 0,
                    interrupted: Default::default(),
                    exceptions: Default::default(),
                    thinking: Vec::new(),
                },
            );
        }
        let id = format!("thinking-{message_index}-{segment}");
        let log = activity.groups.get_mut(&key).expect("group just ensured");
        match log.thinking.iter_mut().find(|entry| entry.id == id) {
            Some(entry) => {
                entry.bytes = bytes;
                if artifact.is_some() {
                    entry.artifact = artifact.clone();
                }
            }
            None => log.thinking.push(ThinkingEntry {
                id: id.clone(),
                bytes,
                artifact: artifact.clone(),
            }),
        }
        if let Some(artifact) = artifact {
            log.append_record(format!(
                "(:id {} :summary {} :status complete :artifact {})",
                sexp_quote(&id),
                sexp_quote(&format!("thinking ({})", format_bytes(bytes))),
                artifact_to_sexp(&artifact),
            ))
            .await?;
        }
        activity.mark_dirty(key.clone());
        Ok(key)
    }

    /// Close a reasoning segment: write its text and give the log its entry.
    async fn finalize_thinking_segment(
        server: &Arc<Server>,
        turn: u64,
        message_index: usize,
        segment: usize,
        key: String,
        reasoning: &str,
    ) {
        if reasoning.is_empty() {
            return;
        }
        let filename = reasoning_artifact_filename(segment);
        let artifact = match server
            .write_artifact_file(turn, "thinking", &filename, reasoning)
            .await
        {
            Ok(artifact) => artifact,
            Err(error) => {
                tracing::warn!("failed to write Emacs reasoning artifact: {error}");
                return;
            }
        };
        let bytes = artifact.bytes;
        let mut activity = server.activity.lock().await;
        if let Err(error) = attach_thinking_record(
            server,
            &mut activity,
            turn,
            key,
            message_index,
            segment,
            bytes,
            Some(artifact),
        )
        .await
        {
            tracing::warn!("failed to record Emacs reasoning activity: {error}");
        }
    }

    fn tool_call_row(summary: &str, artifact: Option<ArtifactInfo>, label: &str) -> WireLine {
        let summary = sanitize_output(summary);
        match artifact {
            Some(artifact) => {
                let (name, args) = summary.split_once(' ').unwrap_or((&summary, ""));
                let text = format!(
                    "◈ {name}({}){}{}",
                    label.trim(),
                    if args.is_empty() { "" } else { " " },
                    args
                );
                WireLine::with_artifact(text, "zs-tool", artifact)
            }
            None => WireLine::new(format!("◈ {summary}"), "zs-tool"),
        }
    }

    async fn update_tool_call_row(
        server: &Arc<Server>,
        turn: u64,
        id: &str,
        artifact: Option<ArtifactInfo>,
        label: &str,
    ) -> bool {
        {
            let mut activity = server.activity.lock().await;
            if let Some(key) = activity.calls.get(id).cloned()
                && let Some(log) = activity.groups.get_mut(&key)
            {
                if let Some(artifact) = artifact {
                    let line = WireLine::with_artifact(format!("  {label}"), "zs-link", artifact);
                    if let Err(error) = log
                        .append_record(format!(
                            "(:id {} :lines {})",
                            sexp_quote(id),
                            lines_to_sexp(&[line])
                        ))
                        .await
                    {
                        tracing::warn!("failed to append live activity output: {error}");
                    }
                }
                return true;
            }
        }
        let call = server
            .session
            .lock()
            .await
            .messages
            .iter()
            .enumerate()
            .find_map(|(index, msg)| {
                msg.tool_call
                    .as_ref()
                    .filter(|call| call.id == id || call.call_id.as_deref() == Some(id))
                    .map(|_| (index, msg.content.to_string()))
            });
        let Some((index, summary)) = call else {
            return false;
        };
        let row =
            tool_call_row(&summary, artifact, label).with_source(index, MessageRole::ToolCall);
        server
            .broadcast_event(
                "tool-row",
                format!(
                    " :turn {turn} :message-index {index} :lines {}",
                    lines_to_sexp(&[row])
                ),
            )
            .await;
        true
    }

    async fn emit_tool_result_message(
        server: &Arc<Server>,
        turn: u64,
        msg: &crate::session::SessionMessage,
    ) -> anyhow::Result<()> {
        if let Some(result) = &msg.tool_result
            && result.name == "todo_write"
        {
            let _guard = server.tool_render_lock.lock().await;
            let session = server.session.lock().await;
            if let Some(index) = session
                .messages
                .iter()
                .rposition(|m| m.tool_result.as_ref().is_some_and(|r| r.id == result.id))
                && let Some(row) = plan_rows(&session).remove(&index)
            {
                drop(session);
                if row.message_index == Some(index) {
                    server.append_lines("tool-render", turn, vec![row]).await;
                } else {
                    server
                        .broadcast_event(
                            "plan-row",
                            format!(" :turn {turn} :lines {}", lines_to_sexp(&[row])),
                        )
                        .await;
                }
                return Ok(());
            }
        }
        let rendered = render_tool_result_message(msg, Some(server), turn).await;
        let _render_guard = server.tool_render_lock.lock().await;
        let mut compact = false;
        let mut exceptions = Vec::new();
        if let Some(result) = msg.tool_result.as_ref() {
            let session = server.session.lock().await;
            let mut activity = server.activity.lock().await;
            activity.sync_session(&session);
            exceptions = tool_exception_lines(&session, msg, rendered.artifact.clone());
            drop(session);
            if let Some(key) = activity.calls.get(result.id.as_str()).cloned()
                && let Some(log) = activity.groups.get_mut(&key)
            {
                log.add_result(result, &rendered.lines).await?;

                if !exceptions.is_empty() {
                    log.exceptions
                        .insert(result.id.to_string(), exceptions.clone());
                }
                if log.pending.is_empty() {
                    activity.pending_groups.remove(&key);
                }
                activity.mark_dirty(key);
                compact = true;
            }
        }
        let grouped = if !compact
            && let Some(result) = msg.tool_result.as_ref()
            && result.name != "task"
            && result.name != "goal_update"
            && result.name != "todo_write"
            && rendered.artifact.is_some()
        {
            update_tool_call_row(
                server,
                turn,
                &result.id,
                rendered.artifact.clone(),
                &format!(
                    "output {}{}",
                    format_bytes(rendered.artifact.as_ref().unwrap().bytes),
                    tool_duration_suffix(result.duration_ms)
                ),
            )
            .await
        } else {
            false
        };
        let lines = if compact {
            exceptions
        } else if grouped {
            rendered
                .lines
                .into_iter()
                .filter(|line| !line.text.starts_with("  output:") && !line.text.is_empty())
                .collect()
        } else {
            rendered.lines
        };
        if !lines.is_empty() {
            server.append_lines("tool-render", turn, lines).await;
        }
        let name = msg
            .tool_result
            .as_ref()
            .map(|result| result.name.as_str())
            .unwrap_or("tool");
        server
            .broadcast_event(
                "tool-result",
                format!(
                    " :turn {} :compact {} :name {} :chars {} :preview {}{}",
                    turn,
                    bool_atom(compact),
                    sexp_quote(name),
                    rendered.content.chars().count(),
                    sexp_quote(&preview_text(&rendered.content)),
                    artifact_field(rendered.artifact.as_ref()),
                ),
            )
            .await;
        Ok(())
    }

    fn tool_exception_lines(
        session: &Session,
        msg: &crate::session::SessionMessage,
        artifact: Option<ArtifactInfo>,
    ) -> Vec<WireLine> {
        let Some(result) = msg.tool_result.as_ref() else {
            return Vec::new();
        };
        if result.name == "request_user_input"
            && let Some(question) = session
                .messages
                .iter()
                .rev()
                .filter_map(|m| m.tool_call.as_ref())
                .find(|c| c.id == result.id)
                .and_then(|c| c.arguments.get("question")?.as_str())
        {
            let answer = match result.status {
                Some(crate::session::ToolResultStatus::Interrupted) => "Interrupted",
                Some(crate::session::ToolResultStatus::Failed)
                    if msg.content.contains("cancelled") =>
                {
                    "Cancelled"
                }
                Some(crate::session::ToolResultStatus::Failed) => {
                    return vec![WireLine::new(
                        format!("✗ {}", sanitize_output(&msg.content)),
                        "zs-error",
                    )];
                }
                _ => msg
                    .content
                    .strip_prefix("request_user_input:\n")
                    .unwrap_or(&msg.content),
            };
            let mut rows = vec![WireLine::new(
                format!("?  {}", sanitize_output(question)),
                "zs-tool",
            )];
            rows.extend(
                answer
                    .lines()
                    .map(|line| WireLine::new(format!("↳  {}", sanitize_output(line)), "zs-muted")),
            );
            return rows;
        }
        let label = match result.status {
            Some(crate::session::ToolResultStatus::Failed) => "failed",
            Some(crate::session::ToolResultStatus::Interrupted) => "interrupted",
            _ => return Vec::new(),
        };
        let text = format!("✗ {} · {label}  [output]", sanitize_output(&result.name));
        vec![match artifact {
            Some(artifact) => WireLine::with_artifact(text, "zs-error", artifact),
            None => WireLine::new(text, "zs-error"),
        }]
    }

    async fn render_tool_result_message(
        msg: &crate::session::SessionMessage,
        server: Option<&Arc<Server>>,
        turn: u64,
    ) -> RenderedToolResult {
        let result = msg.tool_result.as_ref();
        let name = result
            .map(|result| result.name.as_str())
            .or_else(|| msg.content.split_once(":\n").map(|(name, _)| name));
        let loaded_context = result
            .map(|result| result.loaded_context.as_slice())
            .unwrap_or(&[]);
        let safe = sanitize_output(&msg.content);
        let output = safe
            .split_once(":\n")
            .map(|(_, output)| output)
            .unwrap_or(&safe);
        let content = if name == Some("task") {
            sanitize_output(task_response_from_output(output))
        } else {
            safe.clone()
        };
        let artifact_kind = if name == Some("task") {
            "subagent-response"
        } else {
            "tool-output"
        };
        let output_path = result
            .and_then(|result| result.output_path.as_deref())
            .map(PathBuf::from)
            .or_else(|| legacy_tool_output_path(&safe));
        let artifact = output_path
            .as_deref()
            .and_then(|path| persistent_artifact(artifact_kind, path, &content));
        let artifact = match (artifact, server, name) {
            (Some(artifact), _, _) => Some(artifact),
            (None, server, Some(name)) => {
                create_render_artifact(server, turn, artifact_kind, name, &content)
                    .await
                    .ok()
            }
            _ => None,
        };
        let display_path = result
            .and_then(|result| result.display_path.as_deref())
            .map(PathBuf::from);
        let display_artifact = display_path.as_deref().and_then(|path| {
            if name == Some("read") {
                persistent_artifact("read-source", path, &content)
            } else {
                persistent_artifact("display-artifact", path, "patch")
            }
        });
        // Use the source-only snapshot for read links in both compact activity
        // and transcript rendering. Keep the original tool output in storage.
        let artifact = if name == Some("read") {
            display_artifact.clone().or(artifact)
        } else {
            artifact
        };
        let display_artifact = if name == Some("read") {
            None
        } else {
            display_artifact
        };
        let duration_ms = result.map(|result| result.duration_ms).unwrap_or(0);
        let lines = if name == Some("task") {
            render_subagent_response_lines(&content, artifact.clone(), duration_ms)
        } else {
            render_tool_result_lines(
                name,
                &safe,
                artifact.clone(),
                display_artifact,
                loaded_context,
                duration_ms,
            )
        };
        RenderedToolResult {
            lines,
            artifact,
            content: content.to_string(),
        }
    }

    fn legacy_tool_output_path(content: &str) -> Option<PathBuf> {
        content.lines().find_map(|line| {
            line.strip_prefix("[full output saved to: ")
                .and_then(|rest| rest.split_once(';'))
                .map(|(path, _)| PathBuf::from(path.trim()))
        })
    }

    fn persistent_artifact(kind: &'static str, path: &Path, preview: &str) -> Option<ArtifactInfo> {
        let bytes = std::fs::metadata(path).ok()?.len().try_into().ok()?;
        Some(ArtifactInfo {
            kind,
            path: path.to_path_buf(),
            mime: if kind == "display-artifact" {
                "text/x-diff"
            } else {
                "text/plain; charset=utf-8"
            },
            bytes,
            preview: preview_text(preview),
            ephemeral: false,
        })
    }

    fn render_compaction_summary_lines(content: &str) -> Vec<WireLine> {
        let mut out = vec![
            blank_line(),
            WireLine::new("── compacted history ──", "zs-muted"),
        ];
        for line in content.lines() {
            out.push(WireLine::new(sanitize_output(line), "zs-muted"));
        }
        out.push(WireLine::new("───────────────────────", "zs-muted"));
        out.push(blank_line());
        out
    }

    fn subagent_session_link(name: &str, args: &serde_json::Value) -> Option<WireLine> {
        if name != "session" {
            return None;
        }
        let id = args.get("session_id")?.as_str()?;
        let workspace = args.get("workspace")?.as_str()?;
        let socket = args.get("socket").and_then(serde_json::Value::as_str);
        let model = args
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("default");
        let resolved_model = args
            .get("resolved_model")
            .and_then(serde_json::Value::as_str)
            .filter(|resolved| *resolved != model)
            .map(|resolved| format!("{model}->{resolved}"))
            .unwrap_or_else(|| model.to_string());
        let provider = args
            .get("provider")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("default");
        let reasoning = args
            .get("reasoning")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("default");
        let access = args
            .get("access")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("read");
        let finalize_after = args
            .get("timeout")
            .and_then(serde_json::Value::as_u64)
            .map(|seconds| format!(", finalize-after={seconds}s"))
            .unwrap_or_default();
        let label = format!(
            "subagent session {} [model={}, provider={}, thinking={}, access={}{}]",
            id.get(..8).unwrap_or(id),
            resolved_model,
            provider,
            reasoning,
            access,
            finalize_after,
        );
        let mut url = format!("zerostack-session:{id}?workspace={workspace}");
        if let Some(socket) = socket {
            url.push_str("&socket=");
            url.push_str(socket);
        }
        Some(WireLine::with_spans(
            vec![WireSpan {
                text: label,
                face: "zs-link",
                url: Some(url),
                image: None,
            }],
            "zs-tool",
        ))
    }

    fn task_response_from_output(output: &str) -> &str {
        output
            .rsplit_once("\n\nSession: ")
            .map(|(response, _)| response)
            .unwrap_or(output)
            .trim()
    }

    fn render_subagent_response_lines(
        response: &str,
        artifact: Option<ArtifactInfo>,
        duration_ms: u64,
    ) -> Vec<WireLine> {
        let duration = tool_duration_suffix(duration_ms);
        match artifact {
            Some(artifact) => vec![
                WireLine::with_artifact(
                    format!(
                        "  subagent response ({}){}",
                        format_bytes(artifact.bytes),
                        duration,
                    ),
                    "zs-link",
                    artifact,
                ),
                blank_line(),
            ],
            None => render_prefixed_lines("◈", response, "zs-muted"),
        }
    }

    fn render_prefixed_lines(prefix: &str, content: &str, face: &'static str) -> Vec<WireLine> {
        let mut out = Vec::new();
        for line in content.lines() {
            out.push(WireLine::new(
                format!("{} {}", prefix, sanitize_output(line)),
                face,
            ));
        }
        out.push(blank_line());
        out
    }

    fn tool_duration_suffix(duration_ms: u64) -> String {
        if duration_ms > 0 {
            format!(
                " [{}]",
                crate::session::format::fmt_duration_ms(duration_ms)
            )
        } else {
            String::new()
        }
    }

    fn render_tool_result_lines(
        name: Option<&str>,
        content: &str,
        artifact: Option<ArtifactInfo>,
        display_artifact: Option<ArtifactInfo>,
        loaded_context: &[CompactString],
        duration_ms: u64,
    ) -> Vec<WireLine> {
        let mut out = loaded_context
            .iter()
            .map(|path| {
                WireLine::new(
                    format!("  loaded context: {}", sanitize_output(path)),
                    "zs-muted",
                )
            })
            .collect::<Vec<_>>();
        if name == Some("goal_update") {
            let output = content
                .split_once(":\n")
                .map(|(_, output)| output)
                .unwrap_or(content);
            for line in output.lines() {
                out.push(WireLine::new(sanitize_output(line), "zs-muted"));
            }
            out.push(blank_line());
            return out;
        }

        let duration = tool_duration_suffix(duration_ms);
        if let Some(display_artifact) = display_artifact {
            out.push(WireLine::with_artifact(
                format!(
                    "  patch: {} ({}){}",
                    sanitize_output(name.unwrap_or("tool")),
                    format_bytes(display_artifact.bytes),
                    duration,
                ),
                "zs-link",
                display_artifact,
            ));
        }
        if let Some(artifact) = artifact {
            out.push(WireLine::with_artifact(
                format!(
                    "  output: {} ({}){}",
                    sanitize_output(name.unwrap_or("tool")),
                    format_bytes(artifact.bytes),
                    duration,
                ),
                "zs-link",
                artifact,
            ));
        } else {
            let output = content
                .split_once(":\n")
                .map(|(_, output)| output)
                .unwrap_or(content);
            for (idx, line) in output.lines().enumerate() {
                let suffix = if idx == 0 { duration.as_str() } else { "" };
                out.push(WireLine::new(
                    format!("◈ result{} {}", suffix, sanitize_output(line)),
                    "zs-muted",
                ));
            }
        }
        out.push(blank_line());
        out
    }

    fn with_source_lines(
        lines: Vec<WireLine>,
        message_index: usize,
        role: MessageRole,
    ) -> Vec<WireLine> {
        lines
            .into_iter()
            .map(|line| line.with_source(message_index, role))
            .collect()
    }

    fn render_user_lines(
        text: &str,
        attachments: &[crate::session::SessionAttachment],
    ) -> Vec<WireLine> {
        let mut out = Vec::new();
        if text.is_empty() {
            out.push(WireLine::new("> ", "zs-user"));
        } else {
            for line in text.lines() {
                out.push(WireLine::new(
                    format!("> {}", sanitize_output(line)),
                    "zs-user",
                ));
            }
        }
        for attachment in attachments {
            out.push(WireLine::new(
                format!(
                    "  attachment: {} ({}, {})",
                    sanitize_output(&attachment.filename),
                    attachment.mime,
                    format_bytes(attachment.size_bytes as usize)
                ),
                "zs-muted",
            ));
        }
        out.push(blank_line());
        out
    }

    fn render_assistant_final_lines(
        text: &str,
        provider_usage: Option<crate::session::SessionTokenUsage>,
        cols: usize,
    ) -> Vec<WireLine> {
        let mut out = render_assistant_lines(text, cols, false);
        if let Some(marker) = crate::session::format::thinking_marker(provider_usage) {
            out.push(WireLine::new(marker, "zs-reasoning"));
        }
        out.push(blank_line());
        out.push(blank_line());
        out
    }

    fn render_assistant_lines(text: &str, cols: usize, trailing_blank: bool) -> Vec<WireLine> {
        let safe = sanitize_output(text);
        let mut out = markdown_to_wire_lines(&safe, cols);
        if out.is_empty() {
            out.push(WireLine::new("< ", "zs-normal"));
        } else if let Some(first) = out.first_mut() {
            first.text.insert_str(0, "< ");
            if first.spans.is_empty() {
                first.spans.push(WireSpan {
                    text: first.text.clone(),
                    face: first.face,
                    url: None,
                    image: None,
                });
            } else {
                first.spans.insert(
                    0,
                    WireSpan {
                        text: "< ".to_string(),
                        face: "zs-normal",
                        url: None,
                        image: None,
                    },
                );
            }
        }
        if trailing_blank {
            out.push(blank_line());
        }
        out
    }

    fn markdown_to_wire_lines(text: &str, cols: usize) -> Vec<WireLine> {
        let options = MdOptions::ENABLE_STRIKETHROUGH
            | MdOptions::ENABLE_TABLES
            | MdOptions::ENABLE_TASKLISTS;
        let (protected, latex_segments) = protect_latex_segments(text, options);
        let protected = protect_latex_delimiters(&protected);
        let parser = MdParser::new_ext(&protected, options);
        let mut out = Vec::new();
        let mut line = SpanLine::new("zs-normal");
        let mut faces = vec!["zs-normal"];
        let mut link_url: Option<String> = None;
        let mut image: Option<(String, String)> = None;
        let mut list_stack: Vec<Option<u64>> = Vec::new();
        let mut in_code_block = false;
        let mut in_table = false;
        let mut table_alignments: Vec<MdAlignment> = Vec::new();
        let mut table_rows: Vec<Vec<String>> = Vec::new();
        let mut table_row: Vec<String> = Vec::new();
        let mut table_cell = String::new();

        for event in parser {
            match event {
                MdEvent::Start(tag) => match tag {
                    MdTag::Paragraph => {}
                    MdTag::Heading { .. } => {
                        line.flush(&mut out, cols);
                        line.face = "zs-heading";
                        faces.push("zs-heading");
                    }
                    MdTag::CodeBlock(_) => {
                        line.flush(&mut out, cols);
                        line.face = "zs-code-block";
                        faces.push("zs-code-block");
                        in_code_block = true;
                    }
                    MdTag::BlockQuote(_) => {
                        line.flush(&mut out, cols);
                        line.face = "zs-quote";
                        faces.push("zs-quote");
                        line.push("│ ", "zs-quote");
                    }
                    MdTag::List(start) => list_stack.push(start),
                    MdTag::Item => {
                        line.flush(&mut out, cols);
                        let marker = match list_stack.last_mut().and_then(Option::as_mut) {
                            Some(n) => {
                                let current = *n;
                                *n = n.saturating_add(1);
                                format!("{current}. ")
                            }
                            None => "• ".to_string(),
                        };
                        line.push(&marker, "zs-list-marker");
                    }
                    MdTag::Emphasis => faces.push("zs-italic"),
                    MdTag::Strong => faces.push("zs-bold"),
                    MdTag::Link { dest_url, .. } => {
                        faces.push("zs-link");
                        link_url = Some(dest_url.into_string());
                    }
                    MdTag::Image { dest_url, .. } => {
                        image = Some((dest_url.into_string(), String::new()));
                    }
                    MdTag::Table(alignments) => {
                        line.flush(&mut out, cols);
                        in_table = true;
                        table_alignments = alignments;
                        table_rows.clear();
                    }
                    MdTag::TableHead | MdTag::TableRow if in_table => {
                        table_row.clear();
                    }
                    MdTag::TableCell if in_table => {
                        table_cell.clear();
                    }
                    MdTag::TableHead | MdTag::TableRow | MdTag::TableCell => {}
                    _ => {}
                },
                MdEvent::End(tag) => match tag {
                    MdTagEnd::Paragraph => line.flush(&mut out, cols),
                    MdTagEnd::Heading(_) => {
                        line.flush(&mut out, cols);
                        out.push(blank_line());
                        pop_face(&mut faces, "zs-heading");
                        line.face = *faces.last().unwrap_or(&"zs-normal");
                    }
                    MdTagEnd::CodeBlock => {
                        line.flush(&mut out, cols);
                        out.push(blank_line());
                        in_code_block = false;
                        pop_face(&mut faces, "zs-code-block");
                        line.face = *faces.last().unwrap_or(&"zs-normal");
                    }
                    MdTagEnd::BlockQuote(_) => {
                        line.flush(&mut out, cols);
                        pop_face(&mut faces, "zs-quote");
                        line.face = *faces.last().unwrap_or(&"zs-normal");
                    }
                    MdTagEnd::List(_) => {
                        list_stack.pop();
                        line.flush(&mut out, cols);
                    }
                    MdTagEnd::Item => line.flush(&mut out, cols),
                    MdTagEnd::Emphasis => pop_face(&mut faces, "zs-italic"),
                    MdTagEnd::Strong => pop_face(&mut faces, "zs-bold"),
                    MdTagEnd::Link => {
                        pop_face(&mut faces, "zs-link");
                        link_url = None;
                    }
                    MdTagEnd::Image => {
                        if let Some((path, alt)) = image.take() {
                            line.push_image(&alt, &path);
                        }
                    }
                    MdTagEnd::Table => {
                        flush_wire_table(&table_rows, &table_alignments, cols, &mut out);
                        in_table = false;
                        table_alignments.clear();
                        table_rows.clear();
                    }
                    MdTagEnd::TableHead | MdTagEnd::TableRow if in_table => {
                        if !table_row.is_empty() {
                            table_rows.push(std::mem::take(&mut table_row));
                        }
                    }
                    MdTagEnd::TableCell if in_table => {
                        table_row.push(table_cell.trim().to_string());
                        table_cell.clear();
                    }
                    MdTagEnd::TableHead | MdTagEnd::TableRow | MdTagEnd::TableCell => {
                        line.flush(&mut out, cols)
                    }
                    _ => {}
                },
                MdEvent::Text(value) => {
                    let value =
                        restore_latex_segments(&restore_latex_delimiters(&value), &latex_segments);
                    if let Some((_, alt)) = image.as_mut() {
                        alt.push_str(&value);
                    } else if in_table {
                        if !table_cell.is_empty() {
                            table_cell.push(' ');
                        }
                        table_cell.push_str(&value);
                    } else {
                        line.push_with_url(
                            &value,
                            *faces.last().unwrap_or(&"zs-normal"),
                            link_url.as_deref(),
                        );
                    }
                }
                MdEvent::Code(value) => {
                    let value =
                        restore_latex_segments(&restore_latex_delimiters(&value), &latex_segments);
                    if in_table {
                        if !table_cell.is_empty() {
                            table_cell.push(' ');
                        }
                        table_cell.push('`');
                        table_cell.push_str(&value);
                        table_cell.push('`');
                    } else {
                        line.push(&value, "zs-code");
                    }
                }
                MdEvent::SoftBreak | MdEvent::HardBreak => {
                    if in_table {
                        table_cell.push(' ');
                    } else if in_code_block {
                        line.flush(&mut out, cols);
                    } else {
                        line.push(" ", *faces.last().unwrap_or(&"zs-normal"));
                    }
                }
                MdEvent::TaskListMarker(checked) => {
                    line.push(if checked { "[x] " } else { "[ ] " }, "zs-list-marker");
                }
                _ => {}
            }
        }
        line.flush(&mut out, cols);
        out
    }

    fn protect_latex_segments(text: &str, options: MdOptions) -> (String, Vec<String>) {
        let spans = find_raw_latex_spans(text, options);
        let mut protected = String::with_capacity(text.len());
        let mut segments = Vec::with_capacity(spans.len());
        let mut pos = 0;
        for (index, span) in spans.into_iter().enumerate() {
            protected.push_str(&text[pos..span.byte_start]);
            protected.push('\u{e100}');
            protected.push_str(&index.to_string());
            protected.push('\u{e101}');
            segments.push(text[span.byte_start..span.byte_end].to_string());
            pos = span.byte_end;
        }
        protected.push_str(&text[pos..]);
        (protected, segments)
    }

    fn restore_latex_segments(text: &str, segments: &[String]) -> String {
        let mut restored = text.to_string();
        for (index, segment) in segments.iter().enumerate() {
            restored = restored.replace(&format!("\u{e100}{index}\u{e101}"), segment);
        }
        restored
    }

    fn protect_latex_delimiters(text: &str) -> String {
        const DELIMITERS: [(&str, char); 4] = [
            (r"\(", '\u{e000}'),
            (r"\)", '\u{e001}'),
            (r"\[", '\u{e002}'),
            (r"\]", '\u{e003}'),
        ];
        let mut out = String::with_capacity(text.len());
        let mut pos = 0;
        while pos < text.len() {
            if let Some((delimiter, replacement)) = DELIMITERS
                .iter()
                .find(|(delimiter, _)| text[pos..].starts_with(delimiter) && !is_escaped(text, pos))
            {
                out.push(*replacement);
                pos += delimiter.len();
            } else {
                let ch = text[pos..].chars().next().expect("position is in bounds");
                out.push(ch);
                pos += ch.len_utf8();
            }
        }
        out
    }

    fn restore_latex_delimiters(text: &str) -> String {
        text.replace('\u{e000}', r"\(")
            .replace('\u{e001}', r"\)")
            .replace('\u{e002}', r"\[")
            .replace('\u{e003}', r"\]")
    }

    fn flush_wire_table(
        rows: &[Vec<String>],
        alignments: &[MdAlignment],
        cols: usize,
        out: &mut Vec<WireLine>,
    ) {
        if rows.is_empty() {
            return;
        }

        let col_count = rows.iter().map(|row| row.len()).max().unwrap_or(0);
        if col_count == 0 {
            return;
        }

        let mut col_widths = vec![0usize; col_count];
        for row in rows {
            for (idx, cell) in row.iter().enumerate() {
                col_widths[idx] = col_widths[idx].max(display_width(cell));
            }
        }

        let overhead = 3 * col_count + 1;
        let available = cols.max(20).saturating_sub(overhead);
        if available == 0 {
            return;
        }

        let mut total_req: usize = col_widths.iter().sum();
        const MIN_COL_WIDTH: usize = 4;
        while total_req > available {
            let Some((widest_idx, widest_w)) = col_widths
                .iter()
                .copied()
                .enumerate()
                .max_by_key(|(_, width)| *width)
            else {
                break;
            };
            if widest_w <= MIN_COL_WIDTH {
                break;
            }
            col_widths[widest_idx] -= 1;
            total_req -= 1;
        }

        push_wire_table_rule(&col_widths, '┌', '┬', '┐', out);
        for (idx, row) in rows.iter().enumerate() {
            for table_line in format_wire_table_row(row, &col_widths, alignments) {
                out.push(WireLine::with_spans(
                    vec![WireSpan {
                        text: table_line,
                        face: "zs-table",
                        url: None,
                        image: None,
                    }],
                    "zs-table",
                ));
            }
            if idx == 0 && rows.len() > 1 {
                push_wire_table_rule(&col_widths, '├', '┼', '┤', out);
            }
        }
        push_wire_table_rule(&col_widths, '└', '┴', '┘', out);
    }

    fn push_wire_table_rule(
        widths: &[usize],
        left: char,
        mid: char,
        right: char,
        out: &mut Vec<WireLine>,
    ) {
        let mut text = String::new();
        text.push(left);
        for (idx, width) in widths.iter().enumerate() {
            for _ in 0..*width + 2 {
                text.push('─');
            }
            if idx + 1 < widths.len() {
                text.push(mid);
            }
        }
        text.push(right);
        out.push(WireLine::with_spans(
            vec![WireSpan {
                text,
                face: "zs-table-border",
                url: None,
                image: None,
            }],
            "zs-table-border",
        ));
    }

    fn format_wire_table_row(
        cells: &[String],
        widths: &[usize],
        alignments: &[MdAlignment],
    ) -> Vec<String> {
        let mut wrapped_cells = Vec::new();
        let mut max_subrows = 0usize;

        for (idx, cell) in cells.iter().enumerate() {
            let width = widths.get(idx).copied().unwrap_or(10);
            let wrapped: Vec<String> = if display_width(cell) <= width {
                vec![cell.clone()]
            } else {
                word_wrap(cell, width)
                    .into_iter()
                    .map(|chunk| chunk.to_string())
                    .collect()
            };
            max_subrows = max_subrows.max(wrapped.len());
            wrapped_cells.push(wrapped);
        }

        for _ in cells.len()..widths.len() {
            wrapped_cells.push(vec![String::new()]);
            max_subrows = max_subrows.max(1);
        }

        let mut lines = Vec::new();
        for subrow in 0..max_subrows {
            let mut line = String::new();
            line.push('│');
            for (idx, wrapped) in wrapped_cells.iter().enumerate() {
                let width = widths.get(idx).copied().unwrap_or(10);
                let text = wrapped.get(subrow).map(String::as_str).unwrap_or("");
                let padding = width.saturating_sub(display_width(text));
                line.push(' ');
                match alignments.get(idx).copied().unwrap_or(MdAlignment::None) {
                    MdAlignment::Center => {
                        let left_pad = padding / 2;
                        let right_pad = padding - left_pad;
                        push_spaces(&mut line, left_pad);
                        line.push_str(text);
                        push_spaces(&mut line, right_pad);
                    }
                    MdAlignment::Right => {
                        push_spaces(&mut line, padding);
                        line.push_str(text);
                    }
                    MdAlignment::None | MdAlignment::Left => {
                        line.push_str(text);
                        push_spaces(&mut line, padding);
                    }
                }
                line.push(' ');
                if idx + 1 < wrapped_cells.len() {
                    line.push('│');
                }
            }
            line.push('│');
            lines.push(line);
        }
        lines
    }

    fn push_spaces(line: &mut String, count: usize) {
        for _ in 0..count {
            line.push(' ');
        }
    }

    struct SpanLine {
        face: &'static str,
        spans: Vec<WireSpan>,
    }

    impl SpanLine {
        fn new(face: &'static str) -> Self {
            Self {
                face,
                spans: Vec::new(),
            }
        }

        fn push(&mut self, text: &str, face: &'static str) {
            self.push_with_url(text, face, None);
        }

        fn push_with_url(&mut self, text: &str, face: &'static str, url: Option<&str>) {
            if text.is_empty() {
                return;
            }
            if let Some(last) = self.spans.last_mut()
                && last.face == face
                && last.url.as_deref() == url
                && last.image.is_none()
            {
                last.text.push_str(text);
                return;
            }
            self.spans.push(WireSpan {
                text: text.to_string(),
                face,
                url: url.map(ToOwned::to_owned),
                image: None,
            });
        }

        fn push_image(&mut self, alt: &str, path: &str) {
            self.spans.push(WireSpan {
                text: if alt.is_empty() { "image" } else { alt }.to_string(),
                face: "zs-normal",
                url: None,
                image: Some(path.to_string()),
            });
        }

        fn flush(&mut self, out: &mut Vec<WireLine>, cols: usize) {
            if self.spans.is_empty() {
                return;
            }
            out.extend(wrap_spans(std::mem::take(&mut self.spans), self.face, cols));
        }
    }

    fn wrap_spans(spans: Vec<WireSpan>, line_face: &'static str, cols: usize) -> Vec<WireLine> {
        let max = cols.max(20);
        let mut out = Vec::new();
        let mut current = Vec::new();
        let mut width = 0usize;
        for span in spans {
            if span.image.is_some() {
                let span_width = span.text.chars().count();
                if width > 0 && width + span_width > max {
                    push_wrapped_line(&mut out, &mut current, line_face, true);
                    width = 0;
                }
                width += span_width;
                current.push(span);
                continue;
            }
            for part in span.text.split_inclusive('\n') {
                let (text, newline) = part
                    .strip_suffix('\n')
                    .map(|s| (s, true))
                    .unwrap_or((part, false));
                for word in text.split_inclusive(' ') {
                    let word_width = word.chars().count();
                    if width > 0 && width + word_width > max {
                        push_wrapped_line(&mut out, &mut current, line_face, true);
                        width = 0;
                    }
                    if !word.is_empty() {
                        current.push(WireSpan {
                            text: word.to_string(),
                            face: span.face,
                            url: span.url.clone(),
                            image: None,
                        });
                        width += word_width;
                    }
                }
                if newline {
                    push_wrapped_line(&mut out, &mut current, line_face, false);
                    width = 0;
                }
            }
        }
        push_wrapped_line(&mut out, &mut current, line_face, false);
        out
    }

    fn push_wrapped_line(
        out: &mut Vec<WireLine>,
        current: &mut Vec<WireSpan>,
        line_face: &'static str,
        soft_wrap: bool,
    ) {
        if current.is_empty() {
            return;
        }
        let spans = std::mem::take(current);
        let mut line = WireLine::with_spans(spans, line_face);
        line.soft_wrap = soft_wrap;
        out.push(line);
    }

    fn pop_face(faces: &mut Vec<&'static str>, face: &'static str) {
        if let Some(pos) = faces.iter().rposition(|item| *item == face) {
            faces.remove(pos);
        }
    }

    async fn attach_latex_metadata(
        server: &Arc<Server>,
        turn: u64,
        replace_from: usize,
        markdown: &str,
        lines: &mut [WireLine],
    ) -> Vec<LatexInfo> {
        let spans = map_raw_latex_spans(markdown, lines);
        let mut latex_items = Vec::new();

        for (idx, span) in spans.into_iter().enumerate() {
            let id = format!("turn-{turn}-latex-{}", idx + 1);
            let document = latex_document(&span.source, span.display);
            let filename = format!("latex-{:04}.tex", idx + 1);
            let artifact = match server
                .write_artifact_file_with_mime(
                    turn,
                    "latex-source",
                    &filename,
                    &document,
                    "text/x-tex; charset=utf-8",
                )
                .await
            {
                Ok(artifact) => artifact,
                Err(e) => {
                    tracing::warn!("failed to write Emacs LaTeX artifact: {e}");
                    continue;
                }
            };
            let (svg_artifact, error) =
                render_latex_svg_artifact(server, turn, &filename, idx + 1).await;
            let latex = LatexInfo {
                id,
                source: span.source,
                display: span.display,
                artifact,
                svg_artifact,
                error,
                line_start: replace_from.saturating_add(span.line_start),
                col_start: span.col_start,
                line_end: replace_from.saturating_add(span.line_end),
                col_end: span.col_end,
            };
            if let Some(line) = lines.get_mut(span.line_start) {
                line.push_latex(latex.clone());
            }
            latex_items.push(latex);
        }

        latex_items
    }

    async fn render_latex_svg_artifact(
        server: &Arc<Server>,
        turn: u64,
        tex_filename: &str,
        index: usize,
    ) -> (Option<ArtifactInfo>, Option<String>) {
        match render_latex_svg_artifact_inner(server, turn, tex_filename, index).await {
            Ok(artifact) => (Some(artifact), None),
            Err(e) => {
                let error = format!("{e:#}");
                tracing::warn!("failed to render Emacs LaTeX SVG artifact: {error}");
                (None, Some(error))
            }
        }
    }

    async fn render_latex_svg_artifact_inner(
        server: &Arc<Server>,
        turn: u64,
        tex_filename: &str,
        index: usize,
    ) -> anyhow::Result<ArtifactInfo> {
        let dir = server
            .registry_dir
            .join("artifacts")
            .join(format!("turn-{turn}"));
        let stem = Path::new(tex_filename)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .context("LaTeX artifact filename has no stem")?;
        let dvi_filename = format!("{stem}.dvi");
        let svg_filename = format!("latex-{index:04}.svg");
        let svg_path = dir.join(&svg_filename);

        run_latex_command(&dir, tex_filename).await?;
        run_dvisvgm_command(&dir, &dvi_filename, &svg_filename).await?;

        let svg = tokio::fs::read(&svg_path)
            .await
            .with_context(|| format!("read SVG artifact {}", svg_path.display()))?;
        let preview = preview_text(&String::from_utf8_lossy(&svg));
        Ok(ArtifactInfo {
            kind: "latex-svg",
            path: svg_path,
            mime: "image/svg+xml",
            bytes: svg.len(),
            preview,
            ephemeral: true,
        })
    }

    async fn run_latex_command(dir: &Path, tex_filename: &str) -> anyhow::Result<()> {
        let command = std::env::var("ZEROSTACK_LATEX").unwrap_or_else(|_| "latex".to_string());
        run_latex_command_with(dir, tex_filename, &command).await
    }

    async fn run_latex_command_with(
        dir: &Path,
        tex_filename: &str,
        command: &str,
    ) -> anyhow::Result<()> {
        let output = timeout(
            Duration::from_secs(8),
            ProcessCommand::new(command)
                .current_dir(dir)
                .args(["-interaction=nonstopmode", "-halt-on-error", tex_filename])
                .output(),
        )
        .await
        .context("LaTeX timed out")?
        .context("run latex")?;
        if !output.status.success() {
            anyhow::bail!(
                "latex exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    async fn run_dvisvgm_command(
        dir: &Path,
        dvi_filename: &str,
        svg_filename: &str,
    ) -> anyhow::Result<()> {
        let command = std::env::var("ZEROSTACK_DVISVGM").unwrap_or_else(|_| "dvisvgm".to_string());
        run_dvisvgm_command_with(dir, dvi_filename, svg_filename, &command).await
    }

    async fn run_dvisvgm_command_with(
        dir: &Path,
        dvi_filename: &str,
        svg_filename: &str,
        command: &str,
    ) -> anyhow::Result<()> {
        let output_arg = format!("--output={svg_filename}");
        let output = timeout(
            Duration::from_secs(8),
            ProcessCommand::new(command)
                .current_dir(dir)
                .args([
                    "--no-fonts",
                    "--exact",
                    "--page=1",
                    output_arg.as_str(),
                    dvi_filename,
                ])
                .output(),
        )
        .await
        .context("dvisvgm timed out")?
        .context("run dvisvgm")?;
        if !output.status.success() {
            anyhow::bail!(
                "dvisvgm exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    fn map_raw_latex_spans(markdown: &str, lines: &[WireLine]) -> Vec<LocatedLatexSpan> {
        let options = MdOptions::ENABLE_STRIKETHROUGH
            | MdOptions::ENABLE_TABLES
            | MdOptions::ENABLE_TASKLISTS;
        let raw_spans = find_raw_latex_spans(&sanitize_output(markdown), options);
        let rendered_spans = find_latex_spans(lines);
        let mut rendered_index = 0;
        raw_spans
            .into_iter()
            .filter_map(|raw| {
                let offset = rendered_spans[rendered_index..].iter().position(|span| {
                    span.display == raw.display
                        && normalized_latex_source(&span.source)
                            == normalized_latex_source(&raw.source)
                })?;
                rendered_index += offset + 1;
                Some(rendered_spans[rendered_index - 1].clone())
            })
            .collect()
    }

    fn find_raw_latex_spans(text: &str, options: MdOptions) -> Vec<RawLatexSpan> {
        let mut code_ranges = Vec::new();
        let mut code_block_start = None;
        for (event, range) in MdParser::new_ext(text, options).into_offset_iter() {
            match event {
                MdEvent::Start(MdTag::CodeBlock(_)) => code_block_start = Some(range.start),
                MdEvent::End(MdTagEnd::CodeBlock) => {
                    if let Some(start) = code_block_start.take() {
                        code_ranges.push((start, range.end));
                    }
                }
                MdEvent::Code(_) => code_ranges.push((range.start, range.end)),
                _ => {}
            }
        }
        if let Some(start) = code_block_start {
            code_ranges.push((start, text.len()));
        }
        code_ranges.sort_unstable();

        let mut spans = Vec::new();
        let mut pos = 0;
        for (start, end) in code_ranges {
            if pos < start {
                find_raw_latex_spans_in_range(text, pos, start, &mut spans);
            }
            pos = pos.max(end);
        }
        if pos < text.len() {
            find_raw_latex_spans_in_range(text, pos, text.len(), &mut spans);
        }
        spans
    }

    fn find_raw_latex_spans_in_range(
        text: &str,
        start: usize,
        end: usize,
        spans: &mut Vec<RawLatexSpan>,
    ) {
        let mut pos = start;
        while pos < end {
            let inline_dollar = find_inline_dollar(text, pos).filter(|at| *at < end);
            let display_dollar = find_unescaped(text, "$$", pos).filter(|at| *at < end);
            let inline_slash = find_unescaped(text, r"\(", pos).filter(|at| *at < end);
            let display_slash = find_unescaped(text, r"\[", pos).filter(|at| *at < end);
            let Some((open, close, display)) = [
                inline_dollar.map(|at| (at, "$", false)),
                display_dollar.map(|at| (at, "$$", true)),
                inline_slash.map(|at| (at, r"\)", false)),
                display_slash.map(|at| (at, r"\]", true)),
            ]
            .into_iter()
            .flatten()
            .min_by_key(|(at, delimiter, _)| (*at, usize::MAX - delimiter.len())) else {
                break;
            };
            let source_start = open + if close == "$" { 1 } else { 2 };
            let close_at = if close == "$" {
                find_inline_dollar(text, source_start)
            } else {
                find_unescaped(text, close, source_start)
            };
            let Some(close_at) = close_at.filter(|at| *at < end) else {
                pos = source_start;
                continue;
            };
            let source = text[source_start..close_at].trim();
            if !source.is_empty() {
                spans.push(RawLatexSpan {
                    source: source.to_string(),
                    display,
                    byte_start: open,
                    byte_end: close_at + close.len(),
                });
            }
            pos = close_at + close.len();
        }
    }

    fn find_latex_spans(lines: &[WireLine]) -> Vec<LocatedLatexSpan> {
        let mut spans = Vec::new();
        find_dollar_latex_spans(lines, &mut spans);
        find_backslash_latex_spans(lines, &mut spans);
        spans.retain(|span| !latex_span_overlaps_code(lines, span));
        spans.sort_by_key(|span| (span.line_start, span.col_start));
        spans
    }

    fn find_dollar_latex_spans(lines: &[WireLine], spans: &mut Vec<LocatedLatexSpan>) {
        let mut open: Option<(usize, usize, String, &'static str, bool)> = None;
        for (line_idx, line) in lines.iter().enumerate() {
            if matches!(line.face, "zs-code" | "zs-code-block") {
                open = None;
                continue;
            }
            let text = line.text.as_str();
            let mut pos = 0;
            if let Some((start_line, start_col, mut source, close, display)) = open.take() {
                let end = if display {
                    find_unescaped(text, close, 0)
                } else {
                    find_inline_dollar(text, 0)
                };
                if let Some(end) = end {
                    source.push('\n');
                    source.push_str(&text[..end]);
                    push_latex_span(
                        spans,
                        source,
                        display,
                        start_line,
                        start_col,
                        line_idx,
                        byte_to_char_idx(text, end + close.len()),
                    );
                    pos = end + close.len();
                } else {
                    source.push('\n');
                    source.push_str(text);
                    open = Some((start_line, start_col, source, close, display));
                    continue;
                }
            }
            while pos < text.len() {
                let inline = find_inline_dollar(text, pos);
                let display = find_unescaped(text, "$$", pos);
                let (start, close, is_display) = match (inline, display) {
                    (Some(a), Some(b)) if a < b => (a, "$", false),
                    (_, Some(b)) => (b, "$$", true),
                    (Some(a), None) => (a, "$", false),
                    (None, None) => break,
                };
                let source_start = start + close.len();
                let end = if is_display {
                    find_unescaped(text, close, source_start)
                } else {
                    find_inline_dollar(text, source_start)
                };
                if let Some(end) = end {
                    push_latex_span(
                        spans,
                        text[source_start..end].to_string(),
                        is_display,
                        line_idx,
                        byte_to_char_idx(text, start),
                        line_idx,
                        byte_to_char_idx(text, end + close.len()),
                    );
                    pos = end + close.len();
                } else {
                    open = Some((
                        line_idx,
                        byte_to_char_idx(text, start),
                        text[source_start..].to_string(),
                        close,
                        is_display,
                    ));
                    break;
                }
            }
        }
    }

    fn latex_span_overlaps_code(lines: &[WireLine], span: &LocatedLatexSpan) -> bool {
        (span.line_start..=span.line_end).any(|line_idx| {
            let Some(line) = lines.get(line_idx) else {
                return false;
            };
            if matches!(line.face, "zs-code" | "zs-code-block") {
                return true;
            }
            let range_start = if line_idx == span.line_start {
                span.col_start
            } else {
                0
            };
            let range_end = if line_idx == span.line_end {
                span.col_end
            } else {
                line.text.chars().count()
            };
            let mut col = 0;
            line.spans.iter().any(|wire_span| {
                let start = col;
                col += wire_span.text.chars().count();
                wire_span.face == "zs-code" && start < range_end && col > range_start
            })
        })
    }

    fn find_backslash_latex_spans(lines: &[WireLine], spans: &mut Vec<LocatedLatexSpan>) {
        let mut open: Option<(usize, usize, String, &str, bool)> = None;
        for (line_idx, line) in lines.iter().enumerate() {
            if matches!(line.face, "zs-code" | "zs-code-block") {
                continue;
            }
            let text = line.text.as_str();
            let mut pos = 0;
            if let Some((start_line, start_col, mut source, close, display)) = open.take() {
                if let Some(end) = find_unescaped(text, close, 0) {
                    if !source.is_empty() {
                        source.push('\n');
                    }
                    source.push_str(&text[..end]);
                    push_latex_span(
                        spans,
                        source,
                        display,
                        start_line,
                        start_col,
                        line_idx,
                        byte_to_char_idx(text, end + close.len()),
                    );
                    pos = end + close.len();
                } else {
                    if !source.is_empty() {
                        source.push('\n');
                    }
                    source.push_str(text);
                    open = Some((start_line, start_col, source, close, display));
                    continue;
                }
            }
            while pos < text.len() {
                let inline = find_unescaped(text, r"\(", pos);
                let display = find_unescaped(text, r"\[", pos);
                let (start, close, is_display) = match (inline, display) {
                    (Some(a), Some(b)) if a < b => (a, r"\)", false),
                    (_, Some(b)) => (b, r"\]", true),
                    (Some(a), None) => (a, r"\)", false),
                    (None, None) => break,
                };
                let source_start = start + 2;
                if let Some(end) = find_unescaped(text, close, source_start) {
                    push_latex_span(
                        spans,
                        text[source_start..end].to_string(),
                        is_display,
                        line_idx,
                        byte_to_char_idx(text, start),
                        line_idx,
                        byte_to_char_idx(text, end + 2),
                    );
                    pos = end + 2;
                } else {
                    open = Some((
                        line_idx,
                        byte_to_char_idx(text, start),
                        text[source_start..].to_string(),
                        close,
                        is_display,
                    ));
                    break;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_latex_span(
        spans: &mut Vec<LocatedLatexSpan>,
        source: String,
        display: bool,
        line_start: usize,
        col_start: usize,
        line_end: usize,
        col_end: usize,
    ) {
        let source = source.trim().to_string();
        if source.is_empty() {
            return;
        }
        spans.push(LocatedLatexSpan {
            source,
            display,
            line_start,
            col_start,
            line_end,
            col_end,
        });
    }

    fn find_inline_dollar(text: &str, start: usize) -> Option<usize> {
        let mut pos = start;
        while let Some(found) = find_unescaped(text, "$", pos) {
            let next = found + 1;
            let is_double_before = found > 0 && text[..found].ends_with('$');
            let is_double_after = text[next..].starts_with('$');
            if !is_double_before && !is_double_after {
                return Some(found);
            }
            pos = next;
        }
        None
    }

    fn find_unescaped(text: &str, needle: &str, start: usize) -> Option<usize> {
        let mut search_from = start;
        while search_from <= text.len() {
            let rel = text[search_from..].find(needle)?;
            let idx = search_from + rel;
            if !is_escaped(text, idx) {
                return Some(idx);
            }
            search_from = idx + needle.len();
        }
        None
    }

    fn is_escaped(text: &str, byte_idx: usize) -> bool {
        let mut slash_count = 0;
        for ch in text[..byte_idx].chars().rev() {
            if ch == '\\' {
                slash_count += 1;
            } else {
                break;
            }
        }
        slash_count % 2 == 1
    }

    fn byte_to_char_idx(text: &str, byte_idx: usize) -> usize {
        text[..byte_idx].chars().count()
    }

    fn normalized_latex_source(source: &str) -> String {
        source.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn latex_document(source: &str, display: bool) -> String {
        let body = if display {
            format!("\\[\n{}\n\\]", source.trim())
        } else {
            format!("\\({}\\)", source.trim())
        };
        format!(
            "\\documentclass{{article}}\n\\usepackage{{amsmath,amssymb}}\n\\usepackage[active,tightpage,displaymath,textmath]{{preview}}\n\\pagestyle{{empty}}\n\\begin{{document}}\n\\begin{{preview}}\n{}\n\\end{{preview}}\n\\end{{document}}\n",
            body,
        )
    }

    fn blank_line() -> WireLine {
        WireLine::new(String::new(), "zs-normal")
    }

    fn reasoning_artifact_filename(segment: usize) -> String {
        format!("thinking-{segment}.txt")
    }

    fn advance_reasoning_render_segment(
        reasoning_buf: &mut String,
        reasoning_segment: &mut usize,
        thinking_recorded_at: &mut Option<Instant>,
    ) {
        reasoning_buf.clear();
        *thinking_recorded_at = None;
        *reasoning_segment = reasoning_segment.saturating_add(1);
    }

    fn runtime_root() -> PathBuf {
        if let Some(dir) = std::env::var_os("ZS_RUNTIME_DIR") {
            return PathBuf::from(dir);
        }
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
            return PathBuf::from(dir).join("zerostack");
        }
        crate::session::storage::data_dir().join("runtime")
    }

    fn sessions_root() -> PathBuf {
        runtime_root().join("sessions")
    }

    fn ensure_private_dir(path: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(path)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    fn write_meta_atomic(dir: &Path, meta: &SessionMeta) -> anyhow::Result<()> {
        let temp = dir.join(format!("meta.json.tmp.{}", std::process::id()));
        let path = dir.join("meta.json");
        std::fs::write(&temp, serde_json::to_string_pretty(meta)?)?;
        std::fs::rename(temp, path)?;
        Ok(())
    }

    fn list_registered_sessions() -> anyhow::Result<Vec<SessionMeta>> {
        list_sessions_in(&sessions_root(), true)
    }

    fn list_sessions_in(root: &Path, cleanup: bool) -> anyhow::Result<Vec<SessionMeta>> {
        if !root.exists() {
            return Ok(Vec::new());
        }
        let mut sessions = Vec::new();
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let socket_path = path.join("sock");
            if !socket_alive(&socket_path) {
                if cleanup {
                    let _ = std::fs::remove_dir_all(&path);
                }
                continue;
            }
            let Ok(json) = std::fs::read_to_string(path.join("meta.json")) else {
                continue;
            };
            let Ok(meta) = serde_json::from_str::<SessionMeta>(&json) else {
                continue;
            };
            sessions.push(meta);
        }
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(sessions)
    }

    fn socket_alive(path: &Path) -> bool {
        if !path.exists() {
            return false;
        }
        std::os::unix::net::UnixStream::connect(path).is_ok()
    }

    fn short_id(id: &str) -> &str {
        id.get(..8).unwrap_or(id)
    }

    fn thinking_label(enabled: bool) -> &'static str {
        if enabled { "on" } else { "off" }
    }

    fn initial_reasoning_effort(session: &Session, cli: &Cli) -> Option<CompactString> {
        session.reasoning_effort.clone().or_else(|| {
            let effort = cli.reasoning_effort.as_deref()?;
            crate::provider::normalize_reasoning_effort_value(
                &session.provider,
                &session.model,
                effort,
            )
            .map(CompactString::new)
        })
    }

    fn apply_reasoning_effort_meta(
        meta: &mut SessionMeta,
        cli: &Cli,
        cfg: &Config,
        mutable: &MutableState,
    ) {
        meta.reasoning_efforts =
            crate::provider::supported_reasoning_efforts(&meta.provider, &meta.model);
        meta.reasoning_effort_supported = !meta.reasoning_efforts.is_empty();
        meta.reasoning_effort = if meta.reasoning_effort_supported {
            mutable
                .reasoning_effort
                .as_ref()
                .map(ToString::to_string)
                .or_else(|| {
                    crate::config::resolve_reasoning_effort(cli, cfg, &meta.provider, &meta.model)
                        .map(|s| s.to_string())
                })
        } else {
            None
        };
    }

    async fn current_provider_model(server: &Arc<Server>) -> (String, String) {
        let session = server.session.lock().await;
        (session.provider.to_string(), session.model.to_string())
    }

    async fn clear_unsupported_reasoning_effort(server: &Arc<Server>) {
        let (provider, model) = current_provider_model(server).await;
        let effort = server.mutable.lock().await.reasoning_effort.clone();
        let unsupported = effort.as_deref().is_some_and(|effort| {
            !crate::provider::supports_reasoning_effort_value(&provider, &model, effort)
        });
        if !crate::provider::supports_reasoning_effort(&provider, &model) || unsupported {
            server.mutable.lock().await.reasoning_effort = None;
            let mut session = server.session.lock().await;
            session.reasoning_effort = None;
            if !server.cli.no_session
                && let Err(e) = crate::session::storage::save_session(&session)
            {
                tracing::warn!("failed to save session reasoning effort: {e}");
            }
        }
    }

    fn meta_to_sexp(meta: &SessionMeta) -> String {
        format!(
            "(:session {} :pid {} :cwd {} :model {} :provider {} :created-at {} :updated-at {} :title {} :tokens {} :reasoning-tokens {} :context-window {} :protocol {} :socket {} :thinking {} :reasoning-effort-supported {} :reasoning-effort {} :reasoning-efforts {} :fast-mode-available {} :fast-mode {} :activity {} :memory {})",
            sexp_quote(&meta.session_id),
            meta.pid,
            sexp_quote(&meta.cwd),
            sexp_quote(&meta.model),
            sexp_quote(&meta.provider),
            sexp_quote(&meta.created_at),
            sexp_quote(&meta.updated_at),
            sexp_quote(&meta.title),
            meta.tokens,
            meta.reasoning_tokens,
            meta.context_window,
            meta.protocol,
            sexp_quote(&meta.socket),
            sexp_quote(&meta.thinking),
            if meta.reasoning_effort_supported {
                "t"
            } else {
                "nil"
            },
            meta.reasoning_effort
                .as_deref()
                .map(sexp_quote)
                .unwrap_or_else(|| "nil".to_string()),
            string_list_to_sexp(&meta.reasoning_efforts),
            if meta.fast_mode_available { "t" } else { "nil" },
            if meta.fast_mode { "t" } else { "nil" },
            meta.activity
                .as_deref()
                .map(sexp_quote)
                .unwrap_or_else(|| "nil".to_string()),
            string_list_to_sexp(&meta.memory),
        )
    }

    fn parse_command(input: &str) -> anyhow::Result<Command> {
        let sexp = parse_sexp(input)?;
        let Sexp::List(items) = sexp else {
            anyhow::bail!("command must be a list");
        };
        let Some(Sexp::Atom(name)) = items.first() else {
            anyhow::bail!("command list must start with an atom");
        };
        let mut args = HashMap::new();
        let mut idx = 1;
        while idx < items.len() {
            let Sexp::Atom(key) = &items[idx] else {
                anyhow::bail!("expected keyword at argument {}", idx);
            };
            if !key.starts_with(':') {
                anyhow::bail!("expected keyword, got '{}'", key);
            }
            let Some(value) = items.get(idx + 1) else {
                anyhow::bail!("missing value for {}", key);
            };
            args.insert(key.trim_start_matches(':').to_string(), value.clone());
            idx += 2;
        }
        Ok(Command {
            name: name.clone(),
            args,
        })
    }

    fn parse_sexp(input: &str) -> anyhow::Result<Sexp> {
        let mut parser = Parser::new(input);
        let value = parser.parse_expr()?;
        parser.skip_ws();
        if parser.peek().is_some() {
            anyhow::bail!("trailing data after S-expression");
        }
        Ok(value)
    }

    struct Parser<'a> {
        input: &'a str,
        pos: usize,
    }

    impl<'a> Parser<'a> {
        fn new(input: &'a str) -> Self {
            Self { input, pos: 0 }
        }

        fn parse_expr(&mut self) -> anyhow::Result<Sexp> {
            self.skip_ws();
            match self.peek() {
                Some('(') => self.parse_list(),
                Some('"') => self.parse_string().map(Sexp::Str),
                Some(')') => anyhow::bail!("unexpected ')'"),
                Some(_) => self.parse_atom().map(Sexp::Atom),
                None => anyhow::bail!("unexpected end of input"),
            }
        }

        fn parse_list(&mut self) -> anyhow::Result<Sexp> {
            self.bump();
            let mut items = Vec::new();
            loop {
                self.skip_ws();
                match self.peek() {
                    Some(')') => {
                        self.bump();
                        return Ok(Sexp::List(items));
                    }
                    Some(_) => items.push(self.parse_expr()?),
                    None => anyhow::bail!("unterminated list"),
                }
            }
        }

        fn parse_string(&mut self) -> anyhow::Result<String> {
            self.bump();
            let mut out = String::new();
            while let Some(ch) = self.bump() {
                match ch {
                    '"' => return Ok(out),
                    '\\' => {
                        let escaped = self.bump().context("unterminated string escape")?;
                        match escaped {
                            'n' => out.push('\n'),
                            'r' => out.push('\r'),
                            't' => out.push('\t'),
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            other => out.push(other),
                        }
                    }
                    other => out.push(other),
                }
            }
            anyhow::bail!("unterminated string")
        }

        fn parse_atom(&mut self) -> anyhow::Result<String> {
            let start = self.pos;
            while let Some(ch) = self.peek() {
                if ch.is_whitespace() || matches!(ch, '(' | ')' | '"') {
                    break;
                }
                self.bump();
            }
            if self.pos == start {
                anyhow::bail!("expected atom");
            }
            Ok(self.input[start..self.pos].to_string())
        }

        fn skip_ws(&mut self) {
            while self.peek().is_some_and(char::is_whitespace) {
                self.bump();
            }
        }

        fn peek(&self) -> Option<char> {
            self.input[self.pos..].chars().next()
        }

        fn bump(&mut self) -> Option<char> {
            let ch = self.peek()?;
            self.pos += ch.len_utf8();
            Some(ch)
        }
    }

    fn request_arg(cmd: &Command) -> Option<String> {
        cmd.args.get("request").map(sexp_value_to_wire)
    }

    fn string_arg(cmd: &Command, key: &str) -> Option<String> {
        match cmd.args.get(key)? {
            Sexp::Str(s) => Some(s.clone()),
            Sexp::Atom(s) if s != "nil" => Some(s.clone()),
            _ => None,
        }
    }

    fn string_list_arg(cmd: &Command, key: &str) -> Option<Vec<String>> {
        match cmd.args.get(key)? {
            Sexp::List(values) => values
                .iter()
                .map(|value| match value {
                    Sexp::Str(value) | Sexp::Atom(value) if value != "nil" => Some(value.clone()),
                    _ => None,
                })
                .collect(),
            _ => None,
        }
    }

    fn atom_arg(cmd: &Command, key: &str) -> Option<String> {
        match cmd.args.get(key)? {
            Sexp::Atom(s) if s != "nil" => Some(s.clone()),
            Sexp::Str(s) => Some(s.clone()),
            _ => None,
        }
    }

    fn usize_arg(cmd: &Command, key: &str) -> Option<usize> {
        atom_arg(cmd, key)?.parse().ok()
    }

    fn u64_arg(cmd: &Command, key: &str) -> Option<u64> {
        atom_arg(cmd, key)?.parse().ok()
    }

    fn sexp_value_to_wire(value: &Sexp) -> String {
        match value {
            Sexp::Atom(atom) => atom.clone(),
            Sexp::Str(s) => sexp_quote(s),
            Sexp::List(items) => format!(
                "({})",
                items
                    .iter()
                    .map(sexp_value_to_wire)
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
        }
    }

    async fn send_ok(out: &mpsc::Sender<String>, request: Option<String>, fields: String) {
        let request = request.unwrap_or_else(|| "nil".to_string());
        let _ = out
            .send(format!("(ok :request {}{})", request, fields))
            .await;
    }

    async fn send_error(out: &mpsc::Sender<String>, request: Option<String>, message: &str) {
        let request = request.unwrap_or_else(|| "nil".to_string());
        let _ = out
            .send(format!(
                "(error :request {} :message {})",
                request,
                sexp_quote(message),
            ))
            .await;
    }

    fn bool_atom(value: bool) -> &'static str {
        if value { "t" } else { "nil" }
    }

    #[cfg(feature = "loop")]
    fn loop_fields(loop_state: &crate::extras::r#loop::LoopState) -> String {
        format!(
            " :active {} :iteration {} :label {} :max {} :plan {} :prompt {}",
            bool_atom(loop_state.active),
            loop_state.iteration,
            sexp_quote(&loop_state.iteration_label()),
            loop_state
                .max_iterations
                .map(|max| max.to_string())
                .unwrap_or_else(|| "nil".to_string()),
            sexp_quote(loop_state.plan_file.to_string_lossy().as_ref()),
            sexp_quote(&loop_state.prompt),
        )
    }

    fn artifact_to_sexp(artifact: &ArtifactInfo) -> String {
        format!(
            "(:kind {} :path {} :mime {} :bytes {} :preview {} :ephemeral {} :expires {})",
            artifact.kind,
            sexp_quote(artifact.path.to_string_lossy().as_ref()),
            sexp_quote(artifact.mime),
            artifact.bytes,
            sexp_quote(&artifact.preview),
            bool_atom(artifact.ephemeral),
            if artifact.ephemeral {
                "process-exit"
            } else {
                "nil"
            },
        )
    }

    fn artifact_field(artifact: Option<&ArtifactInfo>) -> String {
        match artifact {
            Some(artifact) => format!(" :artifact {}", artifact_to_sexp(artifact)),
            None => " :artifact nil".to_string(),
        }
    }

    fn latex_to_sexp(latex: &LatexInfo) -> String {
        let svg_artifact = latex
            .svg_artifact
            .as_ref()
            .map(|artifact| artifact_to_sexp(artifact))
            .unwrap_or_else(|| "nil".to_string());
        let error = latex
            .error
            .as_deref()
            .map(sexp_quote)
            .unwrap_or_else(|| "nil".to_string());
        format!(
            "(:id {} :display {} :source {} :line-start {} :col-start {} :line-end {} :col-end {} :artifact {} :svg-artifact {} :error {})",
            sexp_quote(&latex.id),
            bool_atom(latex.display),
            sexp_quote(&latex.source),
            latex.line_start,
            latex.col_start,
            latex.line_end,
            latex.col_end,
            artifact_to_sexp(&latex.artifact),
            svg_artifact,
            error,
        )
    }

    fn latex_items_to_sexp(items: &[LatexInfo]) -> String {
        format!(
            "({})",
            items
                .iter()
                .map(latex_to_sexp)
                .collect::<Vec<_>>()
                .join(" ")
        )
    }

    fn attachment_items_to_sexp(items: &[AttachmentItem]) -> String {
        format!(
            "({})",
            items
                .iter()
                .map(|item| {
                    format!(
                        "(:index {} :kind {} :path {} :bytes {}{})",
                        item.index,
                        item.kind,
                        sexp_quote(item.path.to_string_lossy().as_ref()),
                        item.bytes,
                        item.mime
                            .as_deref()
                            .map(|mime| format!(" :mime {}", sexp_quote(mime)))
                            .unwrap_or_default(),
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        )
    }

    fn lines_to_sexp(lines: &[WireLine]) -> String {
        format!(
            "({})",
            lines
                .iter()
                .map(|line| {
                    let artifact = line
                        .artifact
                        .as_ref()
                        .map(|artifact| format!(" :artifact {}", artifact_to_sexp(artifact)))
                        .unwrap_or_default();
                    let latex = if line.latex.is_empty() {
                        String::new()
                    } else {
                        format!(" :latex {}", latex_items_to_sexp(&line.latex))
                    };
                    let spans = if line.spans.is_empty() {
                        String::new()
                    } else {
                        format!(" :spans {}", spans_to_sexp(&line.spans))
                    };
                    let source = match (line.message_index, line.role) {
                        (Some(index), Some(role)) => {
                            format!(" :message-index {} :role {}", index, role_atom(role))
                        }
                        _ => String::new(),
                    };
                    let html = line
                        .html
                        .as_deref()
                        .map(|(src, title)| {
                            format!(
                                " :html {} :title {}",
                                sexp_quote(src),
                                title
                                    .as_deref()
                                    .map(sexp_quote)
                                    .unwrap_or_else(|| "nil".into())
                            )
                        })
                        .unwrap_or_default();
                    let wrap = if line.soft_wrap { " :soft-wrap t" } else { "" };
                    let plan = line.plan.as_deref().unwrap_or_default();
                    format!(
                        "(:text {} :face {}{}{}{}{}{html}{plan}{wrap})",
                        sexp_quote(&line.text),
                        line.face,
                        spans,
                        artifact,
                        latex,
                        source,
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        )
    }

    fn spans_to_sexp(spans: &[WireSpan]) -> String {
        format!(
            "({})",
            spans
                .iter()
                .map(|span| {
                    let url = span
                        .url
                        .as_deref()
                        .map(|url| format!(" :url {}", sexp_quote(url)))
                        .unwrap_or_default();
                    let image = span
                        .image
                        .as_deref()
                        .map(|path| format!(" :image {}", sexp_quote(path)))
                        .unwrap_or_default();
                    format!(
                        "(:text {} :face {}{}{})",
                        sexp_quote(&span.text),
                        span.face,
                        url,
                        image
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        )
    }

    fn preview_text(input: &str) -> String {
        let mut out = String::new();
        let mut last_space = false;
        let mut count = 0;

        for ch in input.chars() {
            if count >= ARTIFACT_PREVIEW_CHARS {
                out.push_str("...");
                break;
            }

            let ch = match ch {
                '\n' | '\r' | '\t' => ' ',
                ch if ch.is_control() => continue,
                ch => ch,
            };

            if ch.is_whitespace() {
                if !last_space && !out.is_empty() {
                    out.push(' ');
                    count += 1;
                }
                last_space = true;
            } else {
                out.push(ch);
                count += 1;
                last_space = false;
            }
        }

        out.trim_end().to_string()
    }

    fn safe_filename(input: &str) -> String {
        let mut out = String::new();
        let mut last_dash = false;

        for ch in input.chars().take(64) {
            let ch = if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else if matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            };
            if ch == '-' {
                if last_dash {
                    continue;
                }
                last_dash = true;
            } else {
                last_dash = false;
            }
            out.push(ch);
        }

        let trimmed = out.trim_matches(|ch| matches!(ch, '-' | '.')).to_string();
        if trimmed.is_empty() {
            "artifact".to_string()
        } else {
            trimmed
        }
    }

    fn format_bytes(bytes: usize) -> String {
        const KB: f64 = 1024.0;
        const MB: f64 = 1024.0 * 1024.0;
        if bytes < 1024 {
            format!("{} B", bytes)
        } else if bytes < 1024 * 1024 {
            format!("{:.1} KB", bytes as f64 / KB)
        } else {
            format!("{:.1} MB", bytes as f64 / MB)
        }
    }

    fn live_output_line_text(_command: &str) -> String {
        "  live output".to_string()
    }

    fn sexp_quote(input: &str) -> String {
        let mut out = String::with_capacity(input.len() + 2);
        out.push('"');
        for ch in input.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                ch if ch.is_control() => out.push(' '),
                ch => out.push(ch),
            }
        }
        out.push('"');
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn quote_escapes_strings_for_one_line_read() {
            assert_eq!(sexp_quote("a \"b\"\\c\n"), "\"a \\\"b\\\"\\\\c\\n\"");
        }

        #[test]
        fn calibration_anchor_matches_the_route_usage_shape() {
            // opencode-go reports OpenAI-shaped usage: the cached subset is part
            // of `input_tokens`, so adding it would double the anchor.
            let openai_shaped = crate::event::TokenUsage {
                input_tokens: 326_512,
                output_tokens: 4_757,
                total_tokens: 331_269,
                cached_input_tokens: 325_632,
                cache_creation_input_tokens: 0,
                reasoning_tokens: 18_529,
            };
            assert_eq!(calibration_input_tokens(false, &openai_shaped), 326_512);
            // Anthropic-native routes report the cache tiers outside
            // `input_tokens`, so they still occupy the window.
            let anthropic_native = crate::event::TokenUsage {
                input_tokens: 5_000,
                cached_input_tokens: 300_000,
                cache_creation_input_tokens: 4_000,
                ..openai_shaped
            };
            assert_eq!(calibration_input_tokens(true, &anthropic_native), 309_000);
        }

        #[test]
        fn parse_command_reads_keywords_and_strings() {
            let cmd =
                parse_command("(prompt :request 7 :text \"hello\\nworld\" :cols 80)").unwrap();
            assert_eq!(cmd.name, "prompt");
            assert_eq!(request_arg(&cmd).as_deref(), Some("7"));
            assert_eq!(string_arg(&cmd, "text").as_deref(), Some("hello\nworld"));
            assert_eq!(usize_arg(&cmd, "cols"), Some(80));
        }

        #[test]
        fn builtin_tools_include_task_tracking_but_not_persistent_notes() {
            let tools = builtin_tool_names(&Config::default());
            assert!(tools.contains(&"goal_update"));
            assert!(tools.contains(&"todo_write"));
            assert!(!tools.iter().any(|name| name.starts_with("memory_")));
            assert!(string_list_to_sexp(&["goal_update", "todo_write"]).contains("goal_update"));
        }

        #[test]
        fn initial_reasoning_effort_keeps_saved_choice_and_validates_startup_choice() {
            let cli = Cli {
                reasoning_effort: Some("high".into()),
                ..Cli::default()
            };
            crate::model_discovery::seed_test_discovery();
            let mut session = Session::new("openai-codex", "test-discovered", 1_000);
            assert_eq!(
                initial_reasoning_effort(&session, &cli).as_deref(),
                Some("high")
            );
            session.reasoning_effort = Some("low".into());
            assert_eq!(
                initial_reasoning_effort(&session, &cli).as_deref(),
                Some("low")
            );
            let unsupported = Session::new("openai", "gpt-4o", 1_000);
            assert_eq!(initial_reasoning_effort(&unsupported, &cli), None);
            assert_eq!(
                initial_reasoning_effort(&session, &Cli::default()).as_deref(),
                Some("low")
            );
        }
        #[test]
        fn reasoning_effort_fields_advertise_model_specific_choices() {
            crate::model_discovery::seed_test_discovery();
            let fields =
                reasoning_effort_fields("openai-codex", "test-discovered", Some("persistent"));
            assert!(fields.contains(":reasoning-effort-supported t"));
            assert!(fields.contains(":reasoning-effort \"persistent\""));
            assert!(fields.contains(":reasoning-efforts (\"low\" \"high\" \"persistent\")"));
        }

        #[test]
        fn goal_update_result_renders_evaluator_summary_inline() {
            let lines = render_tool_result_lines(
                Some("goal_update"),
                "goal_update:\nGoal:\n  [x] [high] Ship it\n      evaluator: PASS — verified files\n",
                None,
                None,
                &[],
                0,
            );
            let text = lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(text.contains("evaluator: PASS — verified files"));
            assert!(!text.contains("◈ result"));
        }

        #[test]
        fn compact_command_reads_instructions_and_serializes_outcome() {
            let cmd = parse_command(
                "(compact :request 12 :instructions \"preserve test failure details\")",
            )
            .unwrap();
            assert_eq!(cmd.name, "compact");
            assert_eq!(request_arg(&cmd).as_deref(), Some("12"));
            assert_eq!(
                string_arg(&cmd, "instructions").as_deref(),
                Some("preserve test failure details"),
            );

            let rewind = parse_command("(rewind :request 13 :index 2)").unwrap();
            assert_eq!(rewind.name, "rewind");
            assert_eq!(request_arg(&rewind).as_deref(), Some("13"));
            assert_eq!(usize_arg(&rewind, "index"), Some(2));

            let outcome = CompactionOutcome {
                compacted: true,
                messages: 3,
                saved_tokens: 1200,
                tokens: 4200,
                context_window: 128000,
                message: "compressed \"old\" context".to_string(),
            };
            assert_eq!(
                compact_outcome_fields(&outcome),
                " :compacted t :messages 3 :saved-tokens 1200 :tokens 4200 :context-window 128000 :message \"compressed \\\"old\\\" context\"",
            );
        }

        #[tokio::test]
        async fn compact_command_forces_compression_below_context_limit() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, _listener) = test_server(prompts);
            {
                let mut session = server.session.lock().await;
                session.context_window = 1_000_000;
                session.add_message(MessageRole::User, "oldest prompt");
                session.add_message(MessageRole::Assistant, &"old ".repeat(300_000));
                session.add_message(MessageRole::User, "recent prompt");
            }

            let outcome = compact_session(&server, None).await.unwrap();

            assert!(outcome.compacted);
            assert!(outcome.messages > 0);
            let session = server.session.lock().await;
            assert_eq!(session.messages[0].role, MessageRole::System);
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[test]
        fn file_commands_read_paths_and_serialize_items() {
            let cmd = parse_command("(file-add :request 4 :path \"/tmp/photo.png\")").unwrap();
            assert_eq!(cmd.name, "file-add");
            assert_eq!(request_arg(&cmd).as_deref(), Some("4"));
            assert_eq!(string_arg(&cmd, "path").as_deref(), Some("/tmp/photo.png"));

            let outcome = AttachmentOutcome {
                kind: "image",
                path: PathBuf::from("/tmp/photo.png"),
                bytes: 128,
                mime: Some("image/png".to_string()),
                message: "attached image: /tmp/photo.png (128 B)".to_string(),
            };
            assert!(outcome.fields().contains(" :kind image"));
            assert!(outcome.fields().contains(" :mime \"image/png\""));

            let items = vec![AttachmentItem {
                index: 0,
                kind: "context-file",
                path: PathBuf::from("/tmp/notes.txt"),
                bytes: 12,
                mime: None,
            }];
            assert_eq!(
                attachment_items_to_sexp(&items),
                "((:index 0 :kind context-file :path \"/tmp/notes.txt\" :bytes 12))",
            );
        }

        #[tokio::test]
        async fn compaction_archive_renders_recursive_predecessor_links() {
            struct TestDataDir(Option<std::path::PathBuf>, std::path::PathBuf);
            impl Drop for TestDataDir {
                fn drop(&mut self) {
                    crate::session::storage::set_test_data_dir(self.0.take());
                    let _ = std::fs::remove_dir_all(&self.1);
                }
            }
            let root =
                std::env::temp_dir().join(format!("zs-render-archive-{}", uuid::Uuid::new_v4()));
            let _guard = TestDataDir(
                crate::session::storage::set_test_data_dir(Some(root.clone())),
                root,
            );
            let mut session = Session::new("test", "model", 1000);
            session.add_message(MessageRole::User, "original question");
            session.add_message(MessageRole::Assistant, "original answer");
            let first = crate::session::storage::archive_pre_compaction(&session).unwrap();
            session.compress("first summary".into(), 2, 10);
            session.add_message(MessageRole::User, "later question");
            let second = crate::session::storage::archive_pre_compaction(&session).unwrap();
            session.compress("second summary".into(), 2, 10);
            let cli = Cli::default();
            let cfg = Config::default();
            let context = crate::context::load(true);
            let current = render_session_lines_for(
                &session,
                &cli,
                &cfg,
                &context,
                100,
                None,
                SessionRenderView::Compact,
            )
            .await;
            assert_eq!(
                current[0].spans[0].url.as_deref(),
                Some(format!("zerostack-archive:{}", second.display()).as_str())
            );
            let previous: Session =
                serde_json::from_str(&std::fs::read_to_string(second).unwrap()).unwrap();
            let lines = render_session_lines_for(
                &previous,
                &cli,
                &cfg,
                &context,
                100,
                None,
                SessionRenderView::Compact,
            )
            .await;
            assert_eq!(
                lines[0].spans[0].url.as_deref(),
                Some(format!("zerostack-archive:{}", first.display()).as_str())
            );
            assert!(lines_to_sexp(&lines).contains("later question"));
            let original: Session =
                serde_json::from_str(&std::fs::read_to_string(first).unwrap()).unwrap();
            let lines = render_session_lines_for(
                &original,
                &cli,
                &cfg,
                &context,
                100,
                None,
                SessionRenderView::Compact,
            )
            .await;
            let encoded = lines_to_sexp(&lines);
            assert!(!encoded.contains("zerostack-archive:"));
            assert!(encoded.contains("original answer"));
        }

        #[tokio::test]
        async fn session_render_lines_include_message_source_metadata() {
            let mut session = Session::new("openai", "gpt", 1000);
            session.add_message(MessageRole::User, "hello");
            session.add_message(MessageRole::Assistant, "world");
            let cli = Cli::default();
            let cfg = Config::default();
            let context = crate::context::load(true);
            let lines = render_session_lines_for(
                &session,
                &cli,
                &cfg,
                &context,
                100,
                None,
                SessionRenderView::Compact,
            )
            .await;
            let encoded = lines_to_sexp(&lines);

            assert!(encoded.contains(":message-index 0 :role user"));
            assert!(encoded.contains(":message-index 1 :role assistant"));
        }

        #[tokio::test]
        async fn resumed_session_initial_render_does_not_wait_for_latex() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, _listener) = test_server(prompts);
            server
                .session
                .lock()
                .await
                .add_message(MessageRole::Assistant, "Euler: $e^{i\\pi}+1=0$");

            let lines = render_session_lines(&server, 100).await;

            assert!(lines.iter().any(|line| line.text.contains("Euler:")));
            assert!(lines.iter().all(|line| line.latex.is_empty()));
        }

        #[tokio::test]
        async fn a_tool_call_joins_the_log_that_holds_the_reasoning() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, _listener) = test_server(prompts);
            {
                let mut session = server.session.lock().await;
                session.add_message(MessageRole::User, "go");
            }

            // Reasoning streams in, creating the turn's activity log.
            let artifact = server
                .write_artifact_file(1, "thinking", "thinking-0.txt", "thinking text")
                .await
                .unwrap();
            let bytes = artifact.bytes;
            let key = {
                // Production syncs first; a group created before the session
                // identity is recorded is wiped by the next sync.
                let session = server.session.lock().await;
                let mut activity = server.activity.lock().await;
                activity.sync_session(&session);
                drop(session);
                attach_thinking_record(
                    &server,
                    &mut activity,
                    1,
                    "turn-1".to_string(),
                    1,
                    0,
                    bytes,
                    Some(artifact),
                )
                .await
                .unwrap()
            };
            assert_eq!(key, "turn-1");
            // The sync that follows must keep the log, not treat it as another
            // session's state.
            {
                let session = server.session.lock().await;
                let mut activity = server.activity.lock().await;
                activity.sync_session(&session);
                assert!(activity.groups.contains_key("turn-1"));
            }

            // The call that follows must land in the same log.
            start_activity_call(
                &server,
                1,
                1,
                "call-1",
                "bash \"echo hi\"",
                &serde_json::json!({}),
            )
            .await
            .unwrap();

            let (groups, calls, thinking, log_path) = {
                let activity = server.activity.lock().await;
                let log = activity.groups.get("turn-1").expect("turn log");
                (
                    activity.groups.len(),
                    log.calls,
                    log.thinking.len(),
                    log.artifact.path.clone(),
                )
            };
            assert_eq!(groups, 1, "one log for reasoning and the call");
            assert_eq!(calls, 1);
            assert_eq!(thinking, 1);

            let log_text = std::fs::read_to_string(&log_path).unwrap();
            assert!(log_text.contains("thinking (13 B)"), "{log_text}");
            assert!(
                log_text.contains(":summary \"bash \"echo hi\"\"") || log_text.contains("call-1")
            );
            let _ = std::fs::remove_dir_all(&registration.dir);
        }
        #[tokio::test]
        async fn resumed_html_by_id_needs_both_completed_calls_in_order() {
            use crate::session::ToolResultStatus::{Complete, Failed};
            use serde_json::json;
            let (server, registration, _listener) = test_server(Arc::default());
            let mut session = server.session.lock().await;
            let source = "<svg>first preview</svg>";
            let id = html::preview_id(source);
            for (key, tool, args, status) in [
                ("early", "html_render", json!({"preview_id":id}), Complete),
                ("first", "html_preview", json!({"html":source}), Complete),
                (
                    "second",
                    "html_preview",
                    json!({"html":"private"}),
                    Complete,
                ),
                ("failed", "html_preview", json!({"html":"rejected"}), Failed),
                (
                    "bad",
                    "html_render",
                    json!({"preview_id":html::preview_id("rejected")}),
                    Complete,
                ),
                (
                    "hidden",
                    "html_render",
                    json!({"preview_id":html::preview_id("private")}),
                    Failed,
                ),
                (
                    "shown",
                    "html_render",
                    json!({"preview_id":id,"title":"Chart"}),
                    Complete,
                ),
            ] {
                if key == "shown" {
                    session.add_message(MessageRole::User, "Go");
                }
                session.add_tool_call_structured(tool, &args, key, None);
                session.add_tool_result_structured(tool, "ok", key, None);
                session
                    .messages
                    .last_mut()
                    .unwrap()
                    .tool_result
                    .as_mut()
                    .unwrap()
                    .status = Some(status);
            }
            session.add_message(MessageRole::Assistant, "After");
            drop(session);
            let wire = lines_to_sexp(&render_session_lines(&server, 100).await);
            assert_eq!(wire.matches(" :html ").count(), 1);
            assert!(wire.contains(":html \"<svg>first preview</svg>\" :title \"Chart\""));
            assert!(wire.find(":html ").unwrap() < wire.find("After").unwrap());
            let _ = std::fs::remove_dir_all(&registration.dir);
        }
        #[tokio::test]
        async fn resumed_session_restores_only_completed_html_renders() {
            use crate::session::ToolResultStatus::*;
            let (server, registration, _listener) = test_server(Arc::default());
            let mut session = server.session.lock().await;
            for (id, name, status) in [
                ("preview", "html_preview", Some(Complete)),
                ("failed", "html_render", Some(Failed)),
                ("aborted", "html_render", Some(Interrupted)),
                ("missing", "html_render", None),
                ("final", "html_render", Some(Complete)),
            ] {
                session.add_tool_call_structured(
                    name,
                    &serde_json::json!({"html":format!("<p>{id}</p>"),"title":"Chart"}),
                    id,
                    None,
                );
                if let Some(status) = status {
                    session.add_tool_result_structured(name, "ok", id, None);
                    session
                        .messages
                        .last_mut()
                        .unwrap()
                        .tool_result
                        .as_mut()
                        .unwrap()
                        .status = Some(status);
                }
            }
            session.add_message(MessageRole::Assistant, "After");
            drop(session);
            let lines = render_session_lines(&server, 100).await;
            let wire = lines_to_sexp(&lines);
            assert_eq!(wire.matches(" :html ").count(), 1);
            assert!(wire.contains(":html \"<p>final</p>\" :title \"Chart\""));
            assert!(wire.find(":html ").unwrap() < wire.find("After").unwrap());
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn resumed_session_render_restores_reasoning_trace_artifact() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, _listener) = test_server(prompts);
            server
                .session
                .lock()
                .await
                .add_message_with_reasoning_and_usage(
                    MessageRole::Assistant,
                    "",
                    vec![crate::session::ProviderReasoning {
                        id: String::new(),
                        content: vec![crate::session::ProviderReasoningContent::Summary(
                            "persisted trace".to_string(),
                        )],
                    }],
                    None,
                );

            let lines = render_session_lines(&server, 100).await;
            let activity_row = lines
                .iter()
                .find(|line| line.text.contains("[activity]"))
                .expect("activity row for the restored reasoning");
            assert_eq!(activity_row.text, "◇ thinking (15 B)  [activity]");
            assert_eq!(activity_row.face, "zs-muted");
            assert_eq!(activity_row.message_index, Some(0));
            assert_eq!(activity_row.role, Some(MessageRole::ToolCall));

            // Opening the row must reach the activity log, and that log must name a
            // thinking entry that opens the reasoning text itself.
            let log =
                std::fs::read_to_string(&activity_row.artifact.as_ref().unwrap().path).unwrap();
            assert!(log.contains(":summary \"thinking (15 B)\""), "{log}");
            let record = log.trim();
            let path = record
                .split(":path \"")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .expect("thinking artifact path in the record");
            assert_eq!(std::fs::read_to_string(path).unwrap(), "persisted trace");
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn session_render_lines_include_persisted_thinking_tokens() {
            let mut session = Session::new("openai", "gpt", 1000);
            session.add_message_with_reasoning_and_usage(
                MessageRole::Assistant,
                "world",
                Vec::new(),
                Some(crate::session::SessionTokenUsage {
                    reasoning_tokens: 12_000,
                    ..Default::default()
                }),
            );
            let cli = Cli::default();
            let cfg = Config::default();
            let context = crate::context::load(true);
            let encoded = lines_to_sexp(
                &render_session_lines_for(
                    &session,
                    &cli,
                    &cfg,
                    &context,
                    100,
                    None,
                    SessionRenderView::Compact,
                )
                .await,
            );

            assert!(encoded.contains("thinking:12k"));
            assert!(encoded.contains("zs-reasoning"));
        }

        #[tokio::test]
        async fn compacted_session_summary_is_rendered_as_section_not_system_noise() {
            let mut session = Session::new("openai", "gpt", 1000);
            session.add_message(MessageRole::User, "old");
            session.add_message(MessageRole::Assistant, "kept");
            session.compress("summary line\nmore".to_string(), 1, 10);
            let cli = Cli::default();
            let cfg = Config::default();
            let context = crate::context::load(true);
            let encoded = lines_to_sexp(
                &render_session_lines_for(
                    &session,
                    &cli,
                    &cfg,
                    &context,
                    100,
                    None,
                    SessionRenderView::Compact,
                )
                .await,
            );

            assert!(encoded.contains("── compacted history ──"));
            assert!(encoded.contains("summary line"));
            assert!(!encoded.contains("# summary line"));
            assert!(!encoded.contains("compacted 1 times"));
        }

        #[tokio::test]
        async fn archive_and_live_transcripts_share_compact_rendering() {
            let (server, registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            let mut session = server.session.lock().await.clone();
            session.add_message(MessageRole::User, "question");
            for id in ["call_a", "call_b"] {
                session.add_tool_call_structured(
                    "bash",
                    &serde_json::json!({"command":"echo hi"}),
                    id,
                    None,
                );
            }
            session.add_tool_result_structured("bash", "hi", "call_b", None);
            session.add_tool_result_structured("bash", "error", "call_a", None);
            session
                .messages
                .last_mut()
                .unwrap()
                .tool_result
                .as_mut()
                .unwrap()
                .status = Some(crate::session::ToolResultStatus::Failed);
            session.add_message(
                MessageRole::Assistant,
                "**Answer** with a [link](https://example.com)",
            );
            let context = crate::context::load(true);
            let live = render_session_lines_for(
                &session,
                &server.cli,
                &server.cfg,
                &context,
                72,
                Some(&server),
                SessionRenderView::Compact,
            )
            .await;
            let offline = render_session_lines_for(
                &session,
                &server.cli,
                &server.cfg,
                &context,
                72,
                None,
                SessionRenderView::Compact,
            )
            .await;
            assert_eq!(live.len(), offline.len());
            for (live, offline) in live.iter().zip(&offline) {
                assert_eq!(live.text, offline.text);
                assert_eq!(live.face, offline.face);
                assert_eq!(live.spans, offline.spans);
                assert_eq!(live.message_index, offline.message_index);
                assert_eq!(live.role, offline.role);
                assert_eq!(
                    live.artifact.as_ref().map(|a| a.kind),
                    offline.artifact.as_ref().map(|a| a.kind)
                );
            }
            let rows: Vec<_> = offline
                .iter()
                .filter(|line| line.text.contains("[activity]"))
                .collect();
            assert_eq!(rows.len(), 1);
            let details =
                std::fs::read_to_string(&rows[0].artifact.as_ref().unwrap().path).unwrap();
            assert!(details.contains("call_a") && details.contains("call_b"));
            for line in offline {
                if let Some(artifact) = line.artifact.filter(|a| a.kind == "activity-log") {
                    let _ = std::fs::remove_file(artifact.path);
                }
            }
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn session_render_lines_include_persisted_tool_events() {
            let mut session = Session::new("openai", "gpt", 1000);
            session.add_tool_call("bash", &serde_json::json!({ "command": "echo hi" }));
            session.add_tool_result("bash", "hi\n");
            session.add_subagent_tool_call(
                "session",
                &serde_json::json!({
                    "session_id": "12345678-1234-1234-1234-123456789abc",
                    "workspace": "/tmp/subagent workspace"
                }),
            );
            let cli = Cli::default();
            let cfg = Config::default();
            let context = crate::context::load(true);
            let encoded = lines_to_sexp(
                &render_session_lines_for(
                    &session,
                    &cli,
                    &cfg,
                    &context,
                    100,
                    None,
                    SessionRenderView::Compact,
                )
                .await,
            );

            assert!(encoded.contains(":role tool-call"));
            assert!(encoded.contains("◈"));
            assert!(encoded.contains("[activity]"));
            assert!(!encoded.contains(":role tool-result"));
            assert!(encoded.contains(":role subagent-tool-call"));
            assert!(encoded.contains("zerostack-session:12345678-1234-1234-1234-123456789abc"));
            assert!(encoded.contains(":url"));
        }

        #[tokio::test]
        async fn initial_and_live_tool_result_rendering_share_persistent_artifacts() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, _listener) = test_server(prompts);
            let output_path = registration.dir.join("full-output.txt");
            let display_path = registration.dir.join("patch.diff");
            std::fs::write(&output_path, "complete output").unwrap();
            std::fs::write(&display_path, "--- old\n+++ new\n").unwrap();
            let message = {
                let mut session = server.session.lock().await;
                session.add_tool_result("bash", "partial output");
                let message = session.messages.last_mut().unwrap();
                let result = message.tool_result.as_mut().unwrap();
                result.output_path = Some(output_path.to_string_lossy().into_owned().into());
                result.display_path = Some(display_path.to_string_lossy().into_owned().into());
                message.clone()
            };

            let live = render_tool_result_message(&message, Some(&server), 1).await;
            let initial = render_session_lines(&server, 100).await;
            let live_output = live
                .lines
                .iter()
                .find(|line| line.text.contains("output:"))
                .unwrap();
            let initial_output = initial
                .iter()
                .find(|line| line.text.contains("output:"))
                .unwrap();

            assert_eq!(initial_output.text, live_output.text);
            assert_eq!(initial_output.artifact, live_output.artifact);
            assert_eq!(initial_output.artifact.as_ref().unwrap().path, output_path);
            assert!(!initial_output.artifact.as_ref().unwrap().ephemeral);
            let encoded = lines_to_sexp(&initial);
            assert!(encoded.contains("patch: bash"));
            assert!(encoded.contains(":ephemeral nil :expires nil"));
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn legacy_truncated_tool_result_reuses_saved_full_output() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, _listener) = test_server(prompts);
            let output_path = registration.dir.join("legacy-full-output.txt");
            std::fs::write(&output_path, "complete legacy output").unwrap();
            let message = {
                let mut session = server.session.lock().await;
                session.add_tool_result("bash", "partial");
                let message = session.messages.last_mut().unwrap();
                message.content = format!(
                    "bash:\npartial\n\n[full output saved to: {}; use the read tool]",
                    output_path.display()
                )
                .into();
                message.clone()
            };

            let rendered = render_tool_result_message(&message, Some(&server), 0).await;

            assert_eq!(rendered.artifact.as_ref().unwrap().path, output_path);
            assert!(!rendered.artifact.as_ref().unwrap().ephemeral);
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[test]
        fn tool_result_lines_use_artifact_summary_when_available() {
            let artifact = ArtifactInfo {
                kind: "tool-output",
                path: PathBuf::from("/tmp/zs/artifacts/turn-0/0001-bash.txt"),
                mime: "text/plain; charset=utf-8",
                bytes: 8,
                preview: "bash: hi".to_string(),
                ephemeral: true,
            };
            let lines = render_tool_result_lines(
                Some("bash"),
                "bash:\nhi\n",
                Some(artifact),
                None,
                &[],
                1250,
            );
            let encoded = lines_to_sexp(&lines);

            assert!(encoded.contains("  output: bash (8 B) [1.2s]"));
            assert!(encoded.contains(":artifact"));
            assert!(!encoded.contains("◈ result hi"));
        }

        #[test]
        fn tool_result_lines_fall_back_to_inline_output_without_artifact() {
            let lines = render_tool_result_lines(None, "bash:\nhi\n", None, None, &[], 0);
            let encoded = lines_to_sexp(&lines);

            assert!(encoded.contains("◈ result hi"));
            assert!(!encoded.contains(":artifact"));
        }

        #[test]
        fn tool_output_artifact_content_matches_session_transcript() {
            let mut session = Session::new("openai", "gpt", 1000);

            let content = sanitize_output(&session.add_tool_result("bash", "hi\n"));

            assert_eq!(content, "bash:\nhi\n");
            assert_eq!(session.messages[0].content.as_str(), content);
        }

        #[test]
        fn with_source_lines_adds_message_source_metadata() {
            let encoded = lines_to_sexp(&with_source_lines(
                render_user_lines("hello", &[]),
                3,
                MessageRole::User,
            ));

            assert!(encoded.contains(":message-index 3 :role user"));
        }

        #[test]
        fn user_lines_render_persisted_attachments() {
            let attachment = crate::session::SessionAttachment::from_stored(
                "clipboard.png",
                "stored.png",
                "image/png",
                1024,
            );

            let encoded = lines_to_sexp(&render_user_lines("describe this", &[attachment]));

            assert!(encoded.contains("attachment: clipboard.png (image/png, 1.0 KB)"));
        }

        #[test]
        fn mid_turn_continue_prompt_requests_continuation_without_repetition() {
            let prompt = mid_turn_continue_prompt();

            assert!(prompt.contains("Continue the current turn"));
            assert!(prompt.contains("Do not repeat"));
        }

        #[test]
        fn successful_auto_compaction_continues_without_attention() {
            let mut outcome = CompactionOutcome {
                compacted: true,
                messages: 3,
                saved_tokens: 100,
                tokens: 900,
                context_window: 1_000,
                message: "compacted".to_string(),
            };

            assert!(continues_after_auto_compact(&outcome));
            outcome.compacted = false;
            assert!(!continues_after_auto_compact(&outcome));
        }

        #[test]
        fn agent_ended_error_is_only_for_current_running_turn() {
            let mutable = MutableState {
                queue: None,
                seq: 0,
                cols: DEFAULT_COLS,
                line_count: 0,
                running: true,
                reasoning_enabled: true,
                reasoning_effort: None,
                abort_handle: None,
                driver_abort_handle: None,
                turn: 2,
                #[cfg(feature = "loop")]
                loop_state: None,
                next_artifact_id: 1,
                next_permission_id: 1,
                pending_permissions: HashMap::new(),
                permission_wait: None,
                last_event_at: None,
                last_title: "untitled".to_string(),
                active_live_output: HashMap::new(),
                active_response: None,
                last_error: None,
                finalizing: false,
                hindsight_notice: None,
            };

            assert!(!should_report_agent_ended(&mutable, 1));
            assert!(should_report_agent_ended(&mutable, 2));

            let stopped = MutableState {
                running: false,
                ..mutable
            };
            assert!(!should_report_agent_ended(&stopped, 2));
        }

        #[test]
        fn emacs_auto_compact_gate_uses_session_threshold() {
            let cfg = Config::default();
            let mut session = Session::new("openai", "gpt", 1_000);
            session.add_message(MessageRole::User, &"x".repeat(900 * 4));
            assert!(should_auto_compact(&session, &cfg));
        }

        #[test]
        fn emacs_mid_turn_gate_uses_config_threshold() {
            let cfg = Config {
                mid_turn_compact_threshold: Some(0.90),
                ..Config::default()
            };
            let mut awaiting_relief = false;
            assert_eq!(
                should_mid_turn_compact(900, 1_000, &cfg, &mut awaiting_relief),
                Ok(None)
            );
            assert_eq!(
                should_mid_turn_compact(901, 1_000, &cfg, &mut awaiting_relief),
                Ok(Some(0.901))
            );
            assert!(awaiting_relief);
            assert_eq!(
                should_mid_turn_compact(0, 1_000, &cfg, &mut awaiting_relief),
                Ok(None)
            );
            assert!(
                awaiting_relief,
                "missing usage cannot prove compaction relief"
            );
            assert!(should_mid_turn_compact(901, 1_000, &cfg, &mut awaiting_relief).is_err());
            assert_eq!(
                should_mid_turn_compact(500, 1_000, &cfg, &mut awaiting_relief),
                Ok(None)
            );
            assert!(!awaiting_relief);
            assert_eq!(
                should_mid_turn_compact(950, 1_000, &cfg, &mut awaiting_relief),
                Ok(Some(0.95))
            );
        }

        #[test]
        fn emacs_mid_turn_gate_respects_disabled_compaction_and_unknown_window() {
            let disabled = Config {
                compact_enabled: Some(false),
                ..Config::default()
            };
            let invalid = Config {
                mid_turn_compact_threshold: Some(0.0),
                ..Config::default()
            };
            for (cfg, window) in [(disabled, 1000), (invalid, 1000), (Config::default(), 0)] {
                let mut awaiting = false;
                assert_eq!(
                    should_mid_turn_compact(9999, window, &cfg, &mut awaiting),
                    Ok(None)
                );
                assert!(!awaiting);
            }
            let mut awaiting = false;
            assert_eq!(
                should_mid_turn_compact(801, 1000, &Config::default(), &mut awaiting),
                Ok(Some(0.801))
            );
        }

        #[test]
        fn emacs_context_limit_recovery_is_bounded_until_pressure_falls() {
            let cfg = Config::default();
            let error = "ProviderResponseError: context_length_exceeded";
            assert!(should_recover_context_limit(error, &cfg, false, false));
            assert!(!should_recover_context_limit(error, &cfg, true, false));
            assert!(!should_recover_context_limit(
                "invalid_request_error",
                &cfg,
                false,
                false
            ));
            let disabled = Config {
                compact_enabled: Some(false),
                ..Config::default()
            };
            assert!(!should_recover_context_limit(
                error, &disabled, false, false
            ));
            // A failed retry must stop. Only a successful call under the ceiling
            // permits another recovery later in the same turn.
            let mut awaiting = true;
            assert!(!should_recover_context_limit(error, &cfg, false, awaiting));
            assert_eq!(
                should_mid_turn_compact(400, 1000, &cfg, &mut awaiting),
                Ok(None)
            );
            assert!(should_recover_context_limit(error, &cfg, false, awaiting));
        }

        #[test]
        fn provider_and_model_commands_read_values() {
            let provider =
                parse_command("(provider :request 5 :provider \"openai-codex\")").unwrap();
            assert_eq!(provider.name, "provider");
            assert_eq!(request_arg(&provider).as_deref(), Some("5"));
            assert_eq!(
                string_arg(&provider, "provider").as_deref(),
                Some("openai-codex")
            );

            let model = parse_command("(model :request 6 :model \"gpt-5.5\")").unwrap();
            assert_eq!(model.name, "model");
            assert_eq!(request_arg(&model).as_deref(), Some("6"));
            assert_eq!(string_arg(&model, "model").as_deref(), Some("gpt-5.5"));

            let subagent_provider =
                parse_command("(subagent-provider :request 7 :provider \"openrouter\")").unwrap();
            assert_eq!(subagent_provider.name, "subagent-provider");
            assert_eq!(request_arg(&subagent_provider).as_deref(), Some("7"));
            assert_eq!(
                string_arg(&subagent_provider, "provider").as_deref(),
                Some("openrouter")
            );

            let subagent_model =
                parse_command("(subagent-model :request 8 :model \"deepseek/deepseek-chat-v3.1\")")
                    .unwrap();
            assert_eq!(subagent_model.name, "subagent-model");
            assert_eq!(request_arg(&subagent_model).as_deref(), Some("8"));
            assert_eq!(
                string_arg(&subagent_model, "model").as_deref(),
                Some("deepseek/deepseek-chat-v3.1")
            );

            let subagent_models = parse_command(
                "(subagent-models :request 9 :models (\"deepseek-v4-pro\" \"gpt-5.5\"))",
            )
            .unwrap();
            assert_eq!(subagent_models.name, "subagent-models");
            assert_eq!(
                string_list_arg(&subagent_models, "models"),
                Some(vec!["deepseek-v4-pro".to_string(), "gpt-5.5".to_string()])
            );

            let thinking = parse_command("(thinking :request 10 :level off)").unwrap();
            assert_eq!(thinking.name, "thinking");
            assert_eq!(request_arg(&thinking).as_deref(), Some("10"));
            assert_eq!(atom_arg(&thinking, "level").as_deref(), Some("off"));
        }

        #[cfg(feature = "loop")]
        #[test]
        fn loop_start_command_reads_settings_and_serializes_status() {
            let cmd = parse_command(
                "(loop-start :request 8 :prompt \"fix bugs\" :max 3 :plan \"PLAN.md\" :run \"cargo test\")",
            )
		.unwrap();
            assert_eq!(cmd.name, "loop-start");
            assert_eq!(request_arg(&cmd).as_deref(), Some("8"));
            assert_eq!(string_arg(&cmd, "prompt").as_deref(), Some("fix bugs"));
            assert_eq!(u64_arg(&cmd, "max"), Some(3));
            assert_eq!(string_arg(&cmd, "plan").as_deref(), Some("PLAN.md"));
            assert_eq!(string_arg(&cmd, "run").as_deref(), Some("cargo test"));

            let mut loop_state = crate::extras::r#loop::LoopState::new(
                "fix bugs".to_string(),
                PathBuf::from("PLAN.md"),
                Some(3),
                Some("cargo test".to_string()),
            );
            loop_state.iteration = 2;
            let fields = loop_fields(&loop_state);
            assert!(fields.contains(" :active t"));
            assert!(fields.contains(" :iteration 2"));
            assert!(fields.contains(" :label \"LOOP 2/3\""));
            assert!(fields.contains(" :max 3"));
            assert!(fields.contains(" :plan \"PLAN.md\""));
            assert!(fields.contains(" :prompt \"fix bugs\""));
        }

        #[test]
        fn rendered_lines_are_plists() {
            let lines = vec![WireLine::new("< hi", "zs-normal")];
            assert_eq!(lines_to_sexp(&lines), "((:text \"< hi\" :face zs-normal))");
        }

        #[test]
        fn assistant_markdown_includes_line_local_spans() {
            let lines = render_assistant_lines(
                "# Head\n\n**bold** *italic* `code` [link](https://example.invalid)\n\n> quote\n\n- [x] task\n\n```rust\nfn main() {}\n```",
                100,
                false,
            );
            let rendered = lines_to_sexp(&lines);
            assert!(rendered.contains(":spans"));
            assert!(rendered.contains(":face zs-heading"));
            assert!(rendered.contains(":face zs-bold"));
            assert!(rendered.contains(":face zs-italic"));
            assert!(rendered.contains(":face zs-code"));
            assert!(rendered.contains(":face zs-link"));
            assert!(rendered.contains(":face zs-quote"));
            assert!(rendered.contains(":face zs-list-marker"));
            assert!(rendered.contains(":face zs-code-block"));
        }

        #[test]
        fn assistant_markdown_tables_are_boxed_and_aligned() {
            let lines = render_assistant_lines(
                "| Left | Center | Right |\n| :--- | :----: | ----: |\n| a | bb | 3 |\n| longer | c | 400 |",
                100,
                false,
            );
            let rendered = lines_to_sexp(&lines);
            assert!(rendered.contains(":face zs-table-border"));
            assert!(rendered.contains(":face zs-table"));
            assert!(rendered.contains("┌"));
            assert!(rendered.contains("├"));
            assert!(rendered.contains("└"));
            assert!(rendered.contains("│ a      │   bb   │     3 │"));
            assert!(rendered.contains("│ longer │   c    │   400 │"));
        }

        #[test]
        fn rendered_lines_can_link_ephemeral_artifacts() {
            let artifact = ArtifactInfo {
                kind: "tool-output",
                path: PathBuf::from("/tmp/zs/artifacts/turn-1/0001-bash.txt"),
                mime: "text/plain; charset=utf-8",
                bytes: 12,
                preview: "hello world".to_string(),
                ephemeral: true,
            };
            let lines = vec![WireLine::with_artifact(
                "  output: bash (12 B)",
                "zs-link",
                artifact,
            )];
            assert_eq!(
                lines_to_sexp(&lines),
                "((:text \"  output: bash (12 B)\" :face zs-link :artifact (:kind tool-output :path \"/tmp/zs/artifacts/turn-1/0001-bash.txt\" :mime \"text/plain; charset=utf-8\" :bytes 12 :preview \"hello world\" :ephemeral t :expires process-exit)))"
            );
        }

        #[test]
        fn stream_render_updates_only_the_changed_suffix() {
            let now = Instant::now();
            let mut state = StreamRenderState::new(now);
            let first = vec![
                WireLine::new("first", "zs-normal"),
                WireLine::new("second", "zs-normal"),
            ];
            assert_eq!(state.replace(first, now).unwrap().0, 0);

            let changed = vec![
                WireLine::new("first", "zs-normal"),
                WireLine::new("changed", "zs-normal"),
                WireLine::new("third", "zs-normal"),
            ];
            let (offset, suffix) = state.replace(changed, now).unwrap();
            assert_eq!(offset, 1);
            assert_eq!(suffix.len(), 2);
            assert_eq!(suffix[0].text, "changed");

            let (offset, suffix) = state
                .replace(vec![WireLine::new("first", "zs-normal")], now)
                .unwrap();
            assert_eq!(offset, 1);
            assert!(suffix.is_empty());
        }

        #[test]
        fn stream_render_coalesces_updates_until_the_deadline() {
            let now = Instant::now();
            let mut state = StreamRenderState::new(now);
            state.mark_dirty();
            assert!(state.flush_due(now));
            state.replace(vec![WireLine::new("first", "zs-normal")], now);
            state.mark_dirty();
            assert!(!state.flush_due(now + STREAM_RENDER_INTERVAL / 2));
            assert!(state.flush_due(now + STREAM_RENDER_INTERVAL));
        }

        #[test]
        fn tool_calls_start_a_fresh_reasoning_segment() {
            let mut reasoning_buf = "prior trace".to_string();
            let mut reasoning_segment = 0;
            let mut recorded_at = Some(Instant::now());
            advance_reasoning_render_segment(
                &mut reasoning_buf,
                &mut reasoning_segment,
                &mut recorded_at,
            );
            assert!(reasoning_buf.is_empty());
            assert_eq!(reasoning_segment, 1);
            // The next segment records its entry at once instead of waiting for
            // the cadence to elapse.
            assert!(recorded_at.is_none());
            // The new segment writes its own text file, so the previous trace is
            // neither repeated nor overwritten.
            assert_ne!(
                reasoning_artifact_filename(0),
                reasoning_artifact_filename(reasoning_segment)
            );
        }
        fn thinking_group(calls: usize, thinking: Vec<ThinkingEntry>) -> ActivityLog {
            ActivityLog {
                artifact: ArtifactInfo {
                    kind: "activity-log",
                    path: std::path::PathBuf::from("/tmp/activity.txt"),
                    mime: "text/plain",
                    bytes: 0,
                    preview: String::new(),
                    ephemeral: false,
                },
                message_index: 7,
                calls,
                pending: Default::default(),
                results: Default::default(),
                failed: 0,
                unknown: 0,
                interrupted: Default::default(),
                exceptions: Default::default(),
                thinking,
            }
        }

        fn thinking_entry(bytes: usize) -> ThinkingEntry {
            ThinkingEntry {
                id: "thinking-3-0".to_string(),
                bytes,
                artifact: Some(ArtifactInfo {
                    kind: "thinking",
                    path: std::path::PathBuf::from("/tmp/thinking-0.txt"),
                    mime: "text/plain",
                    bytes,
                    preview: String::new(),
                    ephemeral: false,
                }),
            }
        }

        #[test]
        fn a_thinking_only_row_names_the_thinking_and_opens_its_log() {
            let log = thinking_group(0, vec![thinking_entry(1600)]);
            let row = log.row();
            assert_eq!(row.text, "◇ thinking (1.6 KB)  [activity]");
            assert_eq!(row.face, "zs-muted");
            // The row must open the activity log, not the reasoning text: the log
            // holds the thinking entry that opens the text.
            assert_eq!(row.artifact.as_ref().map(|a| a.kind), Some("activity-log"));
            assert_eq!(row.message_index, Some(7));
            assert_eq!(row.role, Some(MessageRole::ToolCall));
        }

        #[test]
        fn a_row_with_calls_and_thinking_reports_both() {
            let log = thinking_group(3, vec![thinking_entry(2048)]);
            let row = log.row();
            assert!(row.text.starts_with("◈ 3 calls · complete"));
            assert!(row.text.contains("· thinking 2.0 KB"), "{}", row.text);
            assert_eq!(log.thinking_bytes(), 2048);
        }

        #[test]
        fn thinking_bytes_add_up_over_segments() {
            let log = thinking_group(1, vec![thinking_entry(1000), thinking_entry(24)]);
            assert_eq!(log.thinking_bytes(), 1024);
            assert!(log.row().text.contains("· thinking 1.0 KB"));
        }

        #[test]
        fn parallel_calls_share_one_group_per_message() {
            // Reasoning creates the group for a message; the calls that follow must
            // land in that same log rather than creating a second activity row.
            let mut state = ActivityState::default();
            state.groups.insert(
                "message-7".to_string(),
                thinking_group(0, vec![thinking_entry(10)]),
            );
            assert_eq!(state.group_for_message(7), Some("message-7".to_string()));
            assert_eq!(state.group_for_message(8), None);
        }
        #[test]
        fn latex_spans_detect_inline_and_display_math() {
            let lines = vec![
                WireLine::new("< Inline $x^2$ here", "zs-normal"),
                WireLine::new("$$", "zs-normal"),
                WireLine::new("y = mx + b", "zs-normal"),
                WireLine::new("$$", "zs-normal"),
            ];

            let spans = find_latex_spans(&lines);
            assert_eq!(spans.len(), 2);
            assert_eq!(spans[0].source, "x^2");
            assert!(!spans[0].display);
            assert_eq!(spans[1].source, "y = mx + b");
            assert!(spans[1].display);
            assert_eq!(spans[1].line_start, 1);
            assert_eq!(spans[1].line_end, 3);
        }

        #[test]
        fn latex_spans_detect_parenthesis_and_bracket_delimiters() {
            let lines = vec![
                WireLine::new(r"< Inline \(x^2\) here", "zs-normal"),
                WireLine::new(r"\[", "zs-normal"),
                WireLine::new("y = mx + b", "zs-normal"),
                WireLine::new(r"\]", "zs-normal"),
            ];

            let spans = find_latex_spans(&lines);
            assert_eq!(spans.len(), 2);
            assert_eq!(spans[0].source, "x^2");
            assert!(!spans[0].display);
            assert_eq!(spans[1].source, "y = mx + b");
            assert!(spans[1].display);
            assert_eq!((spans[1].line_start, spans[1].line_end), (1, 3));
        }

        #[test]
        fn latex_spans_ignore_escaped_delimiters_and_code() {
            let lines = vec![
                WireLine::new(r"< Escaped \\(not math\\)", "zs-normal"),
                WireLine::new(r"\(also not math\)", "zs-code"),
            ];

            assert!(find_latex_spans(&lines).is_empty());
        }

        #[test]
        fn backslash_latex_survives_markdown_rendering() {
            let lines =
                render_assistant_lines("\\[\nX_i = X_i^{nominal}+\\delta_i\n\\]", 100, false);

            assert!(lines.iter().any(|line| line.text.contains(r"\[")));
            let spans = find_latex_spans(&lines);
            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].source, "X_i = X_i^{nominal}+\\delta_i");
            assert!(spans[0].display);
        }

        #[test]
        fn latex_spans_require_math_delimiters_and_ignore_inline_code() {
            let plain = render_assistant_lines("[ X_i = X_i^{nominal} ]", 100, false);
            assert!(find_latex_spans(&plain).is_empty());

            let code = render_assistant_lines(r"Code `\(not math\)`", 100, false);
            assert!(find_latex_spans(&code).is_empty());
        }

        #[test]
        fn rendered_markdown_images_include_path_and_alt_text() {
            let lines = render_assistant_lines(
                "Before ![Denied calibration](artifacts/calibration.png) after.",
                100,
                false,
            );
            let images: Vec<_> = lines
                .iter()
                .flat_map(|line| &line.spans)
                .filter(|span| span.image.is_some())
                .collect();

            assert_eq!(images.len(), 1);
            assert_eq!(images[0].text, "Denied calibration");
            assert_eq!(
                images[0].image.as_deref(),
                Some("artifacts/calibration.png")
            );
            assert!(lines_to_sexp(&lines).contains(
                ":text \"Denied calibration\" :face zs-normal :image \"artifacts/calibration.png\""
            ));
        }

        #[test]
        fn rendered_markdown_links_include_destination() {
            let lines = render_assistant_lines(
                "Read [the docs](https://example.com/docs) now.",
                100,
                false,
            );
            let links: Vec<_> = lines
                .iter()
                .flat_map(|line| &line.spans)
                .filter(|span| span.url.is_some())
                .collect();

            assert_eq!(
                links
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>(),
                "the docs"
            );
            assert!(links.iter().all(|span| span.face == "zs-link"));
            assert!(
                links
                    .iter()
                    .all(|span| span.url.as_deref() == Some("https://example.com/docs"))
            );
            assert!(lines_to_sexp(&lines).contains(":url \"https://example.com/docs\""));
        }

        #[test]
        fn rendered_lines_include_latex_metadata() {
            let artifact = ArtifactInfo {
                kind: "latex-source",
                path: PathBuf::from("/tmp/zs/artifacts/turn-2/latex-0001.tex"),
                mime: "text/x-tex; charset=utf-8",
                bytes: 120,
                preview: "\\documentclass{article}".to_string(),
                ephemeral: true,
            };
            let svg_artifact = ArtifactInfo {
                kind: "latex-svg",
                path: PathBuf::from("/tmp/zs/artifacts/turn-2/latex-0001.svg"),
                mime: "image/svg+xml",
                bytes: 240,
                preview: "<svg".to_string(),
                ephemeral: true,
            };
            let latex = LatexInfo {
                id: "turn-2-latex-1".to_string(),
                source: "x^2".to_string(),
                display: false,
                artifact,
                svg_artifact: Some(svg_artifact),
                error: None,
                line_start: 42,
                col_start: 9,
                line_end: 42,
                col_end: 14,
            };
            let mut line = WireLine::new("< Inline $x^2$", "zs-normal");
            line.push_latex(latex.clone());

            let rendered = lines_to_sexp(&[line]);
            assert!(rendered.contains(":latex ((:id \"turn-2-latex-1\""));
            assert!(rendered.contains(":display nil"));
            assert!(rendered.contains(":source \"x^2\""));
            assert!(rendered.contains(":line-start 42 :col-start 9 :line-end 42 :col-end 14"));
            let latex_sexp = latex_items_to_sexp(&[latex]);
            assert!(latex_sexp.contains(":artifact (:kind latex-source"));
            assert!(latex_sexp.contains(":svg-artifact (:kind latex-svg"));
            assert!(latex_sexp.contains(":mime \"image/svg+xml\""));
            assert!(latex_sexp.contains(":error nil"));
        }

        #[test]
        fn raw_latex_detection_handles_all_delimiters_and_skips_code() {
            let options = MdOptions::ENABLE_STRIKETHROUGH
                | MdOptions::ENABLE_TABLES
                | MdOptions::ENABLE_TASKLISTS;
            let text =
                "`$code$` $inline$ $$display$$ \\(paren\\) \\[bracket\\]\n```tex\n$also_code$\n```";
            let spans = find_raw_latex_spans(text, options);
            assert_eq!(
                spans
                    .iter()
                    .map(|span| (span.source.as_str(), span.display))
                    .collect::<Vec<_>>(),
                vec![
                    ("inline", false),
                    ("display", true),
                    ("paren", false),
                    ("bracket", true),
                ]
            );
        }

        #[test]
        fn only_width_breaks_are_soft_wraps() {
            let span = |text: &str| WireSpan {
                text: text.into(),
                face: "zs-normal",
                url: None,
                image: None,
            };
            let lines = wrap_spans(
                vec![span("one two three four five"), span("suffix\n  next")],
                "zs-normal",
                20,
            );
            assert_eq!(
                lines
                    .iter()
                    .map(|l| (l.text.as_str(), l.soft_wrap))
                    .collect::<Vec<_>>(),
                [
                    ("one two three four ", true),
                    ("fivesuffix", false),
                    ("  next", false)
                ]
            );
            assert!(lines_to_sexp(&lines[..1]).contains(" :soft-wrap t"));
            assert!(!lines_to_sexp(&lines[1..]).contains(":soft-wrap"));
        }

        #[test]
        fn wrapped_inline_dollar_math_survives_markdown_rendering() {
            let markdown = "prefix words that fill the line $a + b = c + d$ suffix";
            let lines = render_assistant_lines(markdown, 24, false);
            let spans = map_raw_latex_spans(markdown, &lines);
            assert_eq!(spans.len(), 1);
            assert_eq!(normalized_latex_source(&spans[0].source), "a + b = c + d");
            assert!(!spans[0].display);
            assert!(spans[0].line_start < spans[0].line_end);
        }

        #[test]
        fn multiline_product_display_maps_to_rendered_lines() {
            let markdown = "$$\n\\prod_{k=1}^{n}\\left(1+\\frac{x}{k}\\right)\n=\n\\frac{\\Gamma(n+x+1)}\n     {\\Gamma(1+x)\\Gamma(n+1)}\n$$";
            let lines = render_assistant_lines(markdown, 80, false);
            let spans = map_raw_latex_spans(markdown, &lines);
            assert_eq!(spans.len(), 1);
            assert!(spans[0].display);
        }

        #[test]
        fn multiline_and_markdown_sensitive_latex_survive_rendering() {
            let lines = render_assistant_lines(
                "Before $$\na [link](target) + b\n$$ and \\(x * y\\)",
                80,
                false,
            );
            let spans = find_latex_spans(&lines);
            assert_eq!(spans.len(), 2);
            assert_eq!(
                normalized_latex_source(&spans[0].source),
                "a [link](target) + b"
            );
            assert!(spans[0].display);
            assert_eq!(normalized_latex_source(&spans[1].source), "x * y");
            assert!(!spans[1].display);
        }

        #[tokio::test]
        async fn latex_command_errors_report_missing_binary_and_compilation_failure() {
            let dir = std::env::temp_dir();
            let missing = run_latex_command_with(
                &dir,
                "missing.tex",
                "/definitely-not-a-zerostack-latex-binary",
            )
            .await
            .unwrap_err();
            assert!(format!("{missing:#}").contains("run latex"));

            let failed = run_latex_command_with(&dir, "invalid.tex", "false")
                .await
                .unwrap_err();
            assert!(failed.to_string().contains("latex exited with"));

            let conversion = run_dvisvgm_command_with(&dir, "invalid.dvi", "invalid.svg", "false")
                .await
                .unwrap_err();
            assert!(conversion.to_string().contains("dvisvgm exited with"));
        }

        #[test]
        fn latex_render_error_is_serialized() {
            let latex = LatexInfo {
                id: "latex-1".to_string(),
                source: "broken".to_string(),
                display: true,
                artifact: ArtifactInfo {
                    kind: "latex-source",
                    path: PathBuf::from("/tmp/broken.tex"),
                    mime: "text/x-tex; charset=utf-8",
                    bytes: 1,
                    preview: String::new(),
                    ephemeral: true,
                },
                svg_artifact: None,
                error: Some("latex exited with status 1".to_string()),
                line_start: 1,
                col_start: 0,
                line_end: 1,
                col_end: 8,
            };
            assert!(latex_to_sexp(&latex).contains(":error \"latex exited with status 1\""));
        }

        #[test]
        fn latex_document_wraps_for_auctex_preview() {
            let inline = latex_document("x^2", false);
            assert!(
                inline.contains("\\usepackage[active,tightpage,displaymath,textmath]{preview}")
            );
            assert!(inline.contains("\\(x^2\\)"));

            let display = latex_document("y = mx + b", true);
            assert!(display.contains("\\[\ny = mx + b\n\\]"));
        }

        #[test]
        fn artifact_helpers_keep_preview_and_filename_small() {
            assert_eq!(preview_text("hello\n\tworld"), "hello world");
            assert_eq!(safe_filename("Bash Tool/Output!"), "bash-tool-output");
            assert_eq!(format_bytes(1536), "1.5 KB");
            let live_label = live_output_line_text("cargo test --workspace -- --nocapture");
            assert_eq!(live_label, "  live output");
            assert!(!live_label.contains("cargo test"));
        }

        #[test]
        fn stale_session_dirs_are_removed_when_listing() {
            let root =
                std::env::temp_dir().join(format!("zs_emacs_test_{}_stale", std::process::id()));
            let dir = root.join("session-id");
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("meta.json"), "{}").unwrap();

            let sessions = list_sessions_in(&root, true).unwrap();
            assert!(sessions.is_empty());
            assert!(!dir.exists());

            let _ = std::fs::remove_dir_all(&root);
        }

        #[test]
        fn permission_attention_clears_only_after_last_pending_answer() {
            let mut pending = HashMap::new();
            for request in [1, 2] {
                let (reply, _receiver) = tokio::sync::oneshot::channel();
                pending.insert(
                    request,
                    AskRequest {
                        options: None,
                        tool: CompactString::new("bash"),
                        input: "pwd".to_string(),
                        reply,
                    },
                );
            }

            let (_, last) = remove_pending_permission(&mut pending, 1).unwrap();
            assert!(!last);
            let (_, last) = remove_pending_permission(&mut pending, 2).unwrap();
            assert!(last);
        }

        #[tokio::test]
        async fn abort_cancels_prompt_driver_before_agent_runner_starts() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server(prompts);
            drop(listener);
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                let _ = started_tx.send(());
                std::future::pending::<()>().await;
            });
            {
                let mut mutable = server.mutable.lock().await;
                mutable.running = true;
                mutable.turn = 1;
            }
            set_driver_abort_handle(&server, 1, task.abort_handle()).await;
            started_rx.await.unwrap();

            assert!(interrupt_running_prompt(&server, false).await.unwrap());
            assert!(task.await.unwrap_err().is_cancelled());
            assert!(!server.mutable.lock().await.running);
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn followups_are_fifo_and_opt_in_and_pop_restores_draft() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (mut server, _registration, _listener) = test_server(prompts.clone());
            Arc::get_mut(&mut server).unwrap().cli.emacs = true;
            server.context.lock().await.agents = Some("private repository instructions".into());
            let (tx, mut rx) = mpsc::channel(20);
            // Hold the agent builder until all prompts have reached the same driver.
            let lock = server.context.lock().await;
            for (i, text) in ["first", "second", "third", "draft"].iter().enumerate() {
                let request =
                    parse_command(&format!("(prompt :queue t :text \"{text}\")")).unwrap();
                handle_prompt(server.clone(), &request, &tx).await.unwrap();
                let reply = rx.recv().await.unwrap();
                assert_eq!(reply.contains(":queued"), i > 0);
            }
            let plain = parse_command("(prompt :text \"no queue\")").unwrap();
            assert!(handle_prompt(server.clone(), &plain, &tx).await.is_err());
            handle_command(
                server.clone(),
                parse_command("(queue :action pop)").unwrap(),
                &tx,
            )
            .await;
            assert!(rx.recv().await.unwrap().contains(":draft \"draft\""));
            drop(lock);
            wait_for_prompt(&prompts, "third").await;
            wait_for_not_running(&server).await;
            assert_eq!(
                prompts.lock().unwrap().as_slice(),
                ["first", "second", "third"]
            );
            let session = server.session.lock().await;
            assert_eq!(
                session
                    .messages
                    .iter()
                    .filter(|msg| msg.content.contains("private repository instructions"))
                    .count(),
                1
            );
            drop(session);
            let lines = render_session_lines(&server, 80).await;
            assert!(
                !lines
                    .iter()
                    .any(|line| line.text.contains("private repository instructions"))
            );
        }

        #[tokio::test]
        async fn compact_restores_repository_context_before_a_mid_turn_retry() {
            let (mut server, _registration, _listener) = test_server(Default::default());
            let owner = Arc::get_mut(&mut server).unwrap();
            owner.cli.emacs = true;
            owner.cfg.keep_recent_tokens = Some(1);
            server.context.lock().await.agents = Some("test context for continuation".into());
            let sections = session_sections(&server).await.unwrap();
            {
                let mut session = server.session.lock().await;
                session.apply_world_state(&sections);
                session.add_message(MessageRole::User, "some earlier conversation");
                session.add_message(MessageRole::Assistant, "last message");
            }
            assert!(compact_session(&server, None).await.unwrap().compacted);
            let mut session = server.session.lock().await;
            assert!(
                session
                    .messages
                    .iter()
                    .any(|message| message.content.contains("test context for continuation"))
            );
            assert_eq!(session.apply_world_state(&sections), 0);
        }

        // A server's handshake instructions reach the model as a versioned
        // section, so the cached prefix is only disturbed when they change.
        #[cfg(feature = "mcp")]
        #[tokio::test]
        async fn session_sections_carry_mcp_server_instructions() {
            let (mut server, _registration, _listener) = test_server(Default::default());
            {
                let owner = Arc::get_mut(&mut server).unwrap();
                owner.cli.emacs = true;
                *owner.mcp_manager.lock().await = Some(crate::extras::mcp::McpClientManager {
                    handles: vec![
                        crate::extras::mcp::fixtures::handle_with_instructions(
                            "easi",
                            Some("call wait_for_control"),
                        )
                        .await,
                    ],
                    notices: Vec::new(),
                });
            }

            let sections = session_sections(&server).await.unwrap();
            let instructions = sections
                .iter()
                .find(|section| section.id == crate::extras::mcp::INSTRUCTIONS_SECTION_ID)
                .expect("the server's handshake instructions are a section");
            assert!(instructions.body.contains("## easi\ncall wait_for_control"));

            let mut session = server.session.lock().await;
            assert!(session.apply_world_state(&sections) > 0);
            assert_eq!(session.apply_world_state(&sections), 0);
        }

        #[tokio::test]
        async fn abort_discards_queue_and_never_queues_during_compaction() {
            let (server, _registration, _listener) = test_server(Default::default());
            let (tx, _rx) = mpsc::channel(10);
            let cmd = parse_command("(prompt :queue t :text \"pending\")").unwrap();
            server.mutable.lock().await.running = true;
            assert!(handle_prompt(server.clone(), &cmd, &tx).await.is_err());
            server.mutable.lock().await.queue = Some(Default::default());
            handle_prompt(server.clone(), &cmd, &tx).await.unwrap();
            interrupt_running_prompt(&server, false).await.unwrap();
            assert!(server.mutable.lock().await.queue.is_none());
        }

        #[tokio::test]
        async fn security_mode_changes_require_idle() {
            let (mut server, _registration, _listener) = test_server(Default::default());
            let (permission, _, _) = crate::build_permission_checker(&server.cli, &server.cfg, &[]);
            Arc::get_mut(&mut server).unwrap().permission = permission;
            let (tx, mut rx) = mpsc::channel(10);
            let mode = "(mode :request 1 :mode readonly)";
            handle_command(server.clone(), parse_command(mode).unwrap(), &tx).await;
            assert!(rx.recv().await.unwrap().starts_with("(ok "));
            server.mutable.lock().await.running = true;
            handle_command(
                server.clone(),
                parse_command("(mode :request 2 :mode standard)").unwrap(),
                &tx,
            )
            .await;
            assert!(rx.recv().await.unwrap().starts_with("(error "));
            assert_eq!(
                server.permission.as_ref().unwrap().lock().unwrap().mode(),
                crate::permission::SecurityMode::ReadOnly
            );
        }

        #[tokio::test]
        async fn session_actions_keep_drafts_out_of_history() {
            let (server, _registration, _listener) = test_server(Default::default());
            let (tx, mut rx) = mpsc::channel(10);
            {
                let mut s = server.session.lock().await;
                s.add_message(MessageRole::User, "try again");
                s.add_message(MessageRole::Assistant, "answer");
            }
            for (name, count) in [("retry", 2), ("undo", 0), ("redo", 2), ("clear", 0)] {
                handle_command(
                    server.clone(),
                    parse_command(&format!("({name})")).unwrap(),
                    &tx,
                )
                .await;
                let reply = rx.recv().await.unwrap();
                assert!(reply.starts_with("(ok "), "{reply}");
                if name == "retry" {
                    assert!(reply.contains(":draft \"try again\""));
                }
                assert_eq!(server.session.lock().await.messages.len(), count);
            }
        }

        #[tokio::test]
        async fn abort_allows_provider_to_receive_next_prompt() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server(prompts.clone());
            drop(listener);
            let (out_tx, mut out_rx) = mpsc::channel(16);
            let sleep_cmd = parse_command("(prompt :request 1 :text \"sleep\")").unwrap();
            handle_prompt(server.clone(), &sleep_cmd, &out_tx)
                .await
                .unwrap();
            wait_for_prompt(&prompts, "sleep").await;
            wait_for_active_command(&server).await;
            let abort_cmd = parse_command("(abort :request 2)").unwrap();
            handle_abort(&server, &abort_cmd, &out_tx).await.unwrap();
            wait_for_not_running(&server).await;
            let after_cmd = parse_command("(prompt :request 3 :text \"after\")").unwrap();
            handle_prompt(server.clone(), &after_cmd, &out_tx)
                .await
                .unwrap();
            wait_for_prompt(&prompts, "after").await;
            let seen = prompts.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_eq!(seen, vec!["sleep".to_string(), "after".to_string()]);
            while out_rx.try_recv().is_ok() {}
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn abort_persists_partial_assistant_response() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server(prompts);
            drop(listener);
            {
                let mut session = server.session.lock().await;
                session.add_message(MessageRole::User, "question");
            }
            {
                let mut mutable = server.mutable.lock().await;
                mutable.running = true;
                mutable.turn = 7;
                mutable.active_response = Some((7, "partial answer".to_string()));
            }
            let (out_tx, mut out_rx) = mpsc::channel(4);
            let abort_cmd = parse_command("(abort :request 2)").unwrap();

            handle_abort(&server, &abort_cmd, &out_tx).await.unwrap();

            assert!(out_rx.recv().await.unwrap().contains(":aborted t"));
            let session = server.session.lock().await;
            assert_eq!(
                session.messages.last().unwrap().role,
                MessageRole::Assistant
            );
            assert_eq!(session.messages.last().unwrap().content, "partial answer");
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn compact_activity_appends_details_and_updates_one_row() {
            let (server, registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            let mut events = server.events.subscribe();
            start_activity_call(
                &server,
                1,
                7,
                "a",
                "read file.rs",
                &serde_json::json!({"path":"file.rs"}),
            )
            .await
            .unwrap();
            assert!(events.recv().await.unwrap().contains(":type tool-render"));
            start_activity_call(
                &server,
                1,
                8,
                "b",
                "grep timeout",
                &serde_json::json!({"pattern":"timeout"}),
            )
            .await
            .unwrap();
            assert!(events.try_recv().is_err());
            flush_activity_rows(&server, 1, true).await;
            let event = events.recv().await.unwrap();
            assert!(event.contains(":type activity-row"));
            assert!(event.contains(":message-index 7"));
            assert!(event.contains("2 calls · 2 running"));
            assert_eq!(server.mutable.lock().await.line_count, 1);
            let mut activity = server.activity.lock().await;
            let log = activity.groups.get_mut("turn-1").unwrap();
            log.append_record(lines_to_sexp(&[WireLine::new("finished b", "zs-muted")]))
                .await
                .unwrap();
            log.pending.remove("b");
            log.pending.remove("a");
            update_activity_row(&server, 1, log).await;
            assert!(events.recv().await.unwrap().contains("2 calls · complete"));
            let text = tokio::fs::read_to_string(&log.artifact.path).await.unwrap();
            assert!(text.contains("read file.rs"));
            assert!(text.contains("grep timeout"));
            assert!(text.contains("finished b"));
            assert_eq!(log.artifact.bytes, text.len());
            log.artifact.path = registration.dir.join("missing").join("log");
            assert!(
                log.append_record(lines_to_sexp(&[blank_line()]))
                    .await
                    .is_err()
            );
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[test]
        fn compact_activity_keeps_progress_and_subagent_tools_inline() {
            for name in [
                "read",
                "grep",
                "find_files",
                "list_dir",
                "code_search",
                "bash",
                "write",
                "edit",
                "mcp_tool",
            ] {
                assert!(compact_activity_tool(name));
            }
            for name in ["task", "goal_update", "todo_write"] {
                assert!(!compact_activity_tool(name));
            }
        }

        #[tokio::test]
        async fn plan_updates_across_turns_and_preserves_completed_history() {
            let (server, registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            for (id, status) in [("a", "in_progress"), ("b", "completed"), ("c", "pending")] {
                let mut session = server.session.lock().await;
                session.add_message(MessageRole::User, "continue");
                session.add_tool_call_structured("todo_write", &serde_json::json!({"todos":[{"content":"test plan", "status":status,"priority":"high"}]}), id, None);
                session.add_tool_result_structured("todo_write", "ok", id, None);
                session
                    .messages
                    .last_mut()
                    .unwrap()
                    .tool_result
                    .as_mut()
                    .unwrap()
                    .status = Some(crate::session::ToolResultStatus::Complete);
            }
            let lines = render_session_lines(&server, 100).await;
            let plans = lines
                .iter()
                .filter(|l| l.plan.is_some())
                .collect::<Vec<_>>();
            assert_eq!(plans.len(), 2);
            assert_eq!(plans[0].message_index, Some(2));
            assert!(plans[0].plan.as_ref().unwrap().contains("completed"));
            assert!(plans[1].plan.as_ref().unwrap().contains("pending"));
            assert!(!lines_to_sexp(&lines).contains("todo_write"));
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn compact_activity_history_keeps_edits_prose_and_missing_results() {
            let (server, registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            let patch = registration.dir.join("change.diff");
            tokio::fs::write(&patch, "@@\n-old\n+new\n").await.unwrap();
            {
                let mut session = server.session.lock().await;
                session.add_tool_call_structured(
                    "edit",
                    &serde_json::json!({"path":"file.rs", "file_crc":"00000000", "content":"full edit arguments"}),
                    "edit-a",
                    None,
                );
                session.add_tool_result_structured("edit", "edited", "edit-a", None);
                let result = session
                    .messages
                    .last_mut()
                    .unwrap()
                    .tool_result
                    .as_mut()
                    .unwrap();
                result.status = Some(crate::session::ToolResultStatus::Complete);
                result.display_path = Some(patch.to_string_lossy().as_ref().into());
                session.add_message(MessageRole::Assistant, "Between phases");
                session.add_tool_call_structured(
                    "bash",
                    &serde_json::json!({"command":"cargo test"}),
                    "bash-b",
                    None,
                );
            }
            let lines = render_session_lines(&server, 100).await;
            let rows: Vec<_> = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| {
                    line.artifact
                        .as_ref()
                        .is_some_and(|artifact| artifact.kind == "activity-log")
                })
                .collect();
            assert_eq!(rows.len(), 2);
            let prose = lines
                .iter()
                .position(|line| line.text.contains("Between phases"))
                .unwrap();
            assert!(rows[0].0 < prose && prose < rows[1].0);
            assert!(rows[0].1.text.contains("complete"));
            assert!(rows[1].1.text.contains("1 interrupted"));
            assert_ne!(rows[0].1.artifact, rows[1].1.artifact);
            let path = &rows[0].1.artifact.as_ref().unwrap().path;
            let original = tokio::fs::read_to_string(path).await.unwrap();
            assert!(original.contains("full edit arguments"));
            assert!(original.contains(patch.to_str().unwrap()));
            assert!(original.contains(":status complete"));
            assert_eq!(render_session_lines(&server, 100).await, lines);
            assert_eq!(tokio::fs::read_to_string(path).await.unwrap(), original);
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn compact_activity_socket_roundtrip_keeps_failures_visible_and_reuses_log() {
            let (server, registration, listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            let connection_server = server.clone();
            let task = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                handle_client(connection_server, stream).await;
            });
            let stream = tokio::net::UnixStream::connect(&registration.socket_path)
                .await
                .unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader).lines();
            read_until(&mut reader, "ready", Duration::from_secs(5)).await;
            writer
                .write_all(b"(prompt :request 1 :text \"activity\")\n")
                .await
                .unwrap();
            let mut events = Vec::new();
            loop {
                let event = timeout(Duration::from_secs(5), reader.next_line())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let done = event.contains(":type done");
                events.push(event);
                if done {
                    break;
                }
            }
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.contains(":type activity-row"))
                    .count(),
                1
            );
            assert!(
                events
                    .iter()
                    .any(|event| event.contains("2 calls · complete · 1 failed"))
            );
            assert!(events.iter().any(|event| event.contains("✗ bash · failed")));
            assert!(!events.iter().any(|event| event.contains("(:text \"◈ read")));
            // One log per turn now holds both calls, so it is keyed by the turn.
            let path = server.activity.lock().await.groups["turn-1"]
                .artifact
                .path
                .clone();
            let original = tokio::fs::read(&path).await.unwrap();
            writer.write_all(b"(attach :request 2)\n").await.unwrap();
            let restored =
                read_until(&mut reader, ":type session-render", Duration::from_secs(5)).await;
            assert!(restored.contains("2 calls · complete · 1 failed"));
            assert!(restored.contains("✗ bash · failed"));
            assert_eq!(tokio::fs::read(&path).await.unwrap(), original);
            let session = server.session.lock().await;
            assert_eq!(
                session
                    .messages
                    .iter()
                    .filter_map(|msg| msg.tool_result.as_ref())
                    .find(|result| result.name == "bash")
                    .unwrap()
                    .status,
                Some(crate::session::ToolResultStatus::Failed)
            );
            drop(session);
            task.abort();
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn parallel_tool_outputs_update_their_own_call_rows() {
            let (server, registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            {
                let mut session = server.session.lock().await;
                session.add_tool_call_structured(
                    "bash",
                    &serde_json::json!({"command":"same command"}),
                    "call_a",
                    None,
                );
                session.add_tool_call_structured(
                    "bash",
                    &serde_json::json!({"command":"same command"}),
                    "call_b",
                    None,
                );
            }
            let mut events = server.events.subscribe();
            let artifact = server
                .create_artifact(1, "live-tool-output", "bash", "")
                .await
                .unwrap();
            assert!(
                update_tool_call_row(&server, 1, "call_b", Some(artifact), "live output").await
            );
            let event = events.recv().await.unwrap();
            assert!(event.contains(":type tool-row"));
            assert!(event.contains(":message-index 1"));
            assert!(event.contains("bash(live output) same command"));
            assert!(!update_tool_call_row(&server, 1, "missing", None, "live output").await);
            {
                let mut session = server.session.lock().await;
                session.add_tool_result_structured("bash", "second", "call_b", None);
                session.add_tool_result_structured("bash", "first", "call_a", None);
            }
            let session = server.session.lock().await.clone();
            let context = server.context.lock().await.clone();
            let lines = render_session_lines_for(
                &session,
                &server.cli,
                &server.cfg,
                &context,
                100,
                Some(&server),
                SessionRenderView::Compact,
            )
            .await;
            let rows: Vec<_> = lines
                .iter()
                .filter(|line| line.role == Some(MessageRole::ToolCall))
                .collect();
            assert_eq!(rows.len(), 1);
            assert!(rows[0].text.contains("[activity]"));
            let details =
                std::fs::read_to_string(&rows[0].artifact.as_ref().unwrap().path).unwrap();
            assert!(details.contains("call_a"));
            assert!(details.contains("call_b"));
            assert!(details.contains("first"));
            assert!(details.contains("second"));
            assert!(!lines.iter().any(|line| line.text.starts_with("  output:")));
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn interrupted_parallel_bash_outputs_keep_call_identity() {
            let (server, registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            for id in ["first", "second", "unknown"] {
                let path = registration.dir.join(format!("{id}.txt"));
                tokio::fs::write(&path, id).await.unwrap();
                if id != "unknown" {
                    server.session.lock().await.add_tool_call_structured(
                        "bash",
                        &serde_json::json!({"command":"same"}),
                        id,
                        None,
                    );
                }
                let artifact = persistent_artifact("live-tool-output", &path, id).unwrap();
                server.mutable.lock().await.active_live_output.insert(
                    id.into(),
                    ActiveLiveOutput {
                        artifact,
                        path,
                        started_at: Instant::now(),
                    },
                );
            }
            assert!(persist_interrupted_live_output(&server).await.unwrap());
            let session = server.session.lock().await;
            let results: Vec<_> = session
                .messages
                .iter()
                .filter(|msg| msg.tool_result.is_some())
                .collect();
            assert_eq!(results.len(), 2);
            for msg in results {
                let id = &msg.tool_result.as_ref().unwrap().id;
                assert!(msg.content.ends_with(id.as_str()));
                assert_ne!(id, "unknown");
            }
            assert!(server.mutable.lock().await.active_live_output.is_empty());
            drop(session);
            assert!(!persist_interrupted_live_output(&server).await.unwrap());
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn interrupted_live_output_persists_tool_result() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server(prompts);
            drop(listener);
            let path = registration.dir.join("partial.txt");
            tokio::fs::write(&path, "hello\nhello\n").await.unwrap();
            {
                let mut session = server.session.lock().await;
                session.add_tool_call_structured(
                    "bash",
                    &serde_json::json!({"command": "loop"}),
                    "call_1",
                    Some("provider_1"),
                );
            }
            let artifact = persistent_artifact("live-tool-output", &path, "hello").unwrap();
            server.mutable.lock().await.active_live_output.insert(
                "call_1".into(),
                ActiveLiveOutput {
                    artifact,
                    path,
                    started_at: Instant::now(),
                },
            );

            assert!(persist_interrupted_live_output(&server).await.unwrap());

            let session = server.session.lock().await;
            let result = session.messages.last().unwrap();
            assert_eq!(result.role, MessageRole::ToolResult);
            assert!(result.content.contains("partial bash output"));
            assert!(result.content.contains("hello\nhello"));
            assert_eq!(result.tool_result.as_ref().unwrap().id, "call_1");
            assert!(server.mutable.lock().await.active_live_output.is_empty());
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn abort_over_socket_allows_provider_to_receive_next_prompt() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server(prompts.clone());
            let socket_path = registration.socket_path.clone();
            let accept_task = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                handle_client(server, stream).await;
            });

            let stream = tokio::net::UnixStream::connect(&socket_path).await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader).lines();
            let _ = read_until(&mut reader, "ready", Duration::from_secs(1)).await;

            writer
                .write_all(b"(prompt :request 1 :text \"sleep\")\n")
                .await
                .unwrap();
            wait_for_prompt(&prompts, "sleep").await;
            let _ = read_until(&mut reader, "tool-call", Duration::from_secs(2)).await;

            writer.write_all(b"(abort :request 2)\n").await.unwrap();
            let _ = read_until(&mut reader, "aborted", Duration::from_secs(2)).await;

            writer
                .write_all(b"(prompt :request 3 :text \"after\")\n")
                .await
                .unwrap();
            wait_for_prompt(&prompts, "after").await;
            let seen = prompts.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_eq!(seen, vec!["sleep".to_string(), "after".to_string()]);
            drop(writer);
            let _ = timeout(Duration::from_secs(1), accept_task).await;
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn resumed_task_result_uses_shared_artifact_renderer() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, _listener) = test_server(prompts);
            server.session.lock().await.add_tool_result(
                "task",
                "Implemented the fix.\n\nSession: child-id\nWorkspace: /tmp/work\n",
            );

            let lines = render_session_lines(&server, 100).await;
            let response = lines
                .iter()
                .find(|line| line.text.contains("subagent response"))
                .unwrap();

            assert_eq!(
                response.artifact.as_ref().unwrap().kind,
                "subagent-response"
            );
            assert_eq!(
                std::fs::read_to_string(&response.artifact.as_ref().unwrap().path).unwrap(),
                "Implemented the fix."
            );
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[test]
        fn task_result_extracts_and_renders_response_artifact() {
            let output = "Implemented the fix.\n\nSession: child-id\nWorkspace: /tmp/work\nTranscript: /tmp/session.json\nSocket: /tmp/sock\n";
            assert_eq!(task_response_from_output(output), "Implemented the fix.");

            let artifact = ArtifactInfo {
                kind: "subagent-response",
                path: PathBuf::from("/tmp/subagent-response.txt"),
                mime: "text/plain; charset=utf-8",
                bytes: 20,
                preview: "Implemented the fix.".to_string(),
                ephemeral: true,
            };
            let lines = render_subagent_response_lines("Implemented the fix.", Some(artifact), 42);
            assert_eq!(lines[0].text, "  subagent response (20 B) [42ms]");
            assert_eq!(
                lines[0].artifact.as_ref().map(|item| item.kind),
                Some("subagent-response")
            );
        }

        #[test]
        fn task_result_without_metadata_keeps_full_response() {
            assert_eq!(
                task_response_from_output("plain response"),
                "plain response"
            );
        }

        #[test]
        fn subagent_link_contains_live_socket() {
            let line = subagent_session_link(
                "session",
                &serde_json::json!({
                    "session_id": "child-id",
                    "workspace": "/tmp/workspace",
                    "socket": "/tmp/runtime/child-id/sock",
                    "model": "fast",
                    "provider": "openrouter",
                    "resolved_model": "vendor/fast",
                    "reasoning": "high",
                    "access": "write",
                    "timeout": 120,
                }),
            )
            .unwrap();
            assert_eq!(
                line.spans[0].url.as_deref(),
                Some(
                    "zerostack-session:child-id?workspace=/tmp/workspace&socket=/tmp/runtime/child-id/sock"
                )
            );
            assert_eq!(
                line.text,
                "subagent session child-id [model=fast->vendor/fast, provider=openrouter, thinking=high, access=write, finalize-after=120s]"
            );
        }

        #[tokio::test]
        async fn patch_snapshot_keeps_extension_after_session_serialization() {
            let (server, registration, _listener) = test_server(Arc::default());
            let patch = "--- a/main.rs\n+++ b/main.rs\n@@ -1 +1 @@\n-old\n+new\n";
            let message = {
                let mut session = server.session.lock().await;
                session.add_tool_result("edit", "Applied 1 edit");
                let display = crate::event::DisplayArtifact {
                    kind: "patch".into(),
                    label: "src/main.rs".into(),
                    extension: "patch".into(),
                    contents: patch.to_string(),
                };
                let path = crate::session::storage::save_named_tool_output(
                    &session.id,
                    &format!("{}.{}", display.label, display.extension),
                    &display.contents,
                )
                .unwrap();
                assert_eq!(path.extension().unwrap(), "patch");
                assert_eq!(path.file_name().unwrap(), "main.rs.patch");
                session
                    .messages
                    .last_mut()
                    .unwrap()
                    .tool_result
                    .as_mut()
                    .unwrap()
                    .display_path = Some(path.to_string_lossy().as_ref().into());
                let resumed: Session =
                    serde_json::from_str(&serde_json::to_string(&*session).unwrap()).unwrap();
                resumed.messages.last().unwrap().clone()
            };
            let rendered = render_tool_result_message(&message, Some(&server), 0).await;
            let artifact = rendered
                .lines
                .iter()
                .filter_map(|line| line.artifact.as_ref())
                .find(|artifact| artifact.kind == "display-artifact")
                .unwrap();
            assert_eq!(artifact.path.extension().unwrap(), "patch");
            assert_eq!(std::fs::read_to_string(&artifact.path).unwrap(), patch);
            std::fs::remove_dir_all(artifact.path.parent().unwrap()).unwrap();
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn read_source_links_survive_session_serialization() {
            let (server, registration, _listener) = test_server(Arc::default());
            for filename in ["main.rs", "Makefile", ".gitignore"] {
                let message = {
                    let mut session = server.session.lock().await;
                    session.add_tool_result("read", "File: source\n\nformatted output");
                    let path = crate::session::storage::save_named_tool_output(
                        &session.id,
                        filename,
                        "source snapshot\n",
                    )
                    .unwrap();
                    assert_eq!(path.file_name().unwrap(), filename);
                    let result = session
                        .messages
                        .last_mut()
                        .unwrap()
                        .tool_result
                        .as_mut()
                        .unwrap();
                    result.display_path = Some(path.to_string_lossy().as_ref().into());
                    let encoded = serde_json::to_string(&*session).unwrap();
                    let resumed: Session = serde_json::from_str(&encoded).unwrap();
                    resumed.messages.last().unwrap().clone()
                };
                let rendered = render_tool_result_message(&message, Some(&server), 0).await;
                let artifact = rendered.artifact.unwrap();
                assert_eq!(artifact.kind, "read-source");
                assert_eq!(artifact.path.file_name().unwrap(), filename);
                assert_eq!(
                    std::fs::read_to_string(&artifact.path).unwrap(),
                    "source snapshot\n"
                );
                assert!(!artifact.ephemeral);
                assert!(rendered.lines.iter().any(|line| {
                    line.artifact
                        .as_ref()
                        .is_some_and(|link| link.path == artifact.path)
                }));
                std::fs::remove_dir_all(artifact.path.parent().unwrap()).unwrap();
            }
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn attaching_mid_turn_includes_existing_streamed_response() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server_mode(prompts, true);
            drop(listener);
            server
                .session
                .lock()
                .await
                .add_message(MessageRole::User, "question");
            {
                let mut mutable = server.mutable.lock().await;
                mutable.running = true;
                mutable.active_response = Some((1, "already streamed".to_string()));
            }
            let (out_tx, mut out_rx) = mpsc::channel(4);
            let cmd = parse_command("(attach :request 1 :cols 80)").unwrap();

            handle_attach(&server, &cmd, &out_tx).await.unwrap();

            assert!(out_rx.recv().await.unwrap().contains("already streamed"));
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn question_replay_and_answer_are_not_permission_decisions() {
            let (server, registration, _listener) = test_server(Arc::default());
            let (out, mut rx) = mpsc::channel(16);
            for id in 1..=2 {
                let (reply, received) = tokio::sync::oneshot::channel();
                server.mutable.lock().await.pending_permissions.insert(
                    id,
                    AskRequest {
                        options: Some(vec!["a | b".into()]),
                        tool: "request_user_input".into(),
                        input: "Which?".into(),
                        reply,
                    },
                );
                let (_, fields) =
                    ask_event(id, &server.mutable.lock().await.pending_permissions[&id]);
                assert!(fields.contains(":options (\"a | b\")"));
                let bad = parse_command(&format!(
                    "(permission-answer :request {id} :decision allow-always)"
                ))
                .unwrap();
                assert!(handle_permission_answer(&server, &bad, &out).await.is_err());
                let decision = if id == 1 {
                    "answer :text \"custom\""
                } else {
                    "cancel"
                };
                let cmd = parse_command(&format!(
                    "(question-answer :request {id} :decision {decision})"
                ))
                .unwrap();
                handle_question_answer(&server, &cmd, &out).await.unwrap();
                assert!(rx.recv().await.is_some());
                assert!(handle_question_answer(&server, &cmd, &out).await.is_err());
                match received.await.unwrap() {
                    UserDecision::Answer(text) => assert_eq!((id, text.as_str()), (1, "custom")),
                    UserDecision::Deny => assert_eq!(id, 2),
                    _ => panic!("permission decision"),
                }
            }
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn memory_notice_is_announced_once_until_it_changes() {
            let (server, registration, listener) = test_server(Arc::default());
            drop(listener);
            let mut events = server.events.subscribe();

            announce_memory_notice(&server, 1, "Hindsight memory: off".to_string()).await;
            let event = timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(event.contains(":type notice-render"), "{event}");
            assert!(event.contains("Hindsight memory: off"), "{event}");
            assert!(event.contains(":face zs-muted"), "{event}");

            // The same notice is not repeated on the next prompt.
            announce_memory_notice(&server, 2, "Hindsight memory: off".to_string()).await;
            assert!(
                timeout(Duration::from_millis(100), events.recv())
                    .await
                    .is_err()
            );

            // A changed reason is shown.
            announce_memory_notice(&server, 3, "Hindsight memory: other".to_string()).await;
            let event = timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(event.contains("Hindsight memory: other"), "{event}");
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn memory_activity_is_published_while_an_operation_runs() {
            let (server, registration, listener) = test_server(Arc::default());
            drop(listener);
            let mut events = server.events.subscribe();

            let activity = MemoryOp::start(&server, "reflect").await;
            let started = timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(started.contains(":type memory-activity"), "{started}");
            assert!(started.contains(":ops (\"reflect\")"), "{started}");

            // A second operation joins the list instead of replacing it.
            let saving = MemoryOp::start(&server, "saving").await;
            let both = timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(both.contains(":ops (\"reflect\" \"saving\")"), "{both}");

            // Each guard clears only its own operation, so a dropped turn
            // still takes its operation off the status line.
            drop(activity);
            let left = timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(left.contains(":ops (\"saving\")"), "{left}");
            drop(saving);
            let finished = timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(finished.contains(":ops nil"), "{finished}");
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn status_reports_the_memory_operations_in_flight() {
            let (server, registration, listener) = test_server(Arc::default());
            drop(listener);
            let activity = MemoryOp::start(&server, "reflect").await;
            let (out, mut input) = mpsc::channel(4);
            let command = Command {
                name: "status".to_string(),
                args: HashMap::new(),
            };
            handle_status(&server, &command, &out).await.unwrap();
            let response = input.recv().await.unwrap();
            assert!(response.contains(":memory (\"reflect\")"), "{response}");
            drop(activity);
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[test]
        fn memory_write_trace_lists_what_was_sent() {
            let root =
                std::env::temp_dir().join(format!("zs-hindsight-write-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            let config = root.join("coding-agent.json");
            std::fs::write(
                &config,
                r#"{"apiUrl":"http://127.0.0.1:1","apiToken":"t","bankId":"test-bank"}"#,
            )
            .unwrap();
            let config_path = config.display().to_string();
            let memory =
                crate::extras::memory::Memory::resolve_with(&root.display().to_string(), &|key| {
                    match key {
                        "HINDSIGHT_CONFIG" => Some(config_path.clone()),
                        _ => None,
                    }
                })
                .expect("memory resolves");
            let pending = vec![
                crate::extras::memory::MemoryMessage {
                    id: "zs-1".to_string(),
                    role: "user".to_string(),
                    content: "fix the retry loop".to_string(),
                    timestamp: None,
                },
                crate::extras::memory::MemoryMessage {
                    id: "zs-2".to_string(),
                    role: "assistant".to_string(),
                    content: "Done.".to_string(),
                    timestamp: None,
                },
            ];
            let ok = crate::extras::memory::WriteOutcome {
                delivered: vec!["zs-1".to_string(), "zs-2".to_string()],
                sessions_unsupported: false,
            };
            let draft = memory_write_trace(&memory, "sess-1", &pending, 36, &Ok(ok));
            assert_eq!(draft.summary, "save → 2 messages, 40 B");
            assert!(draft.detail.contains("document: conversation:sess-1"));
            assert!(draft.detail.contains("[user] fix the retry loop"));
            assert!(draft.detail.contains("[assistant] Done."));
            assert!(
                draft.detail.contains("appended 2 messages"),
                "{}",
                draft.detail
            );

            let draft = memory_write_trace(
                &memory,
                "sess-1",
                &pending,
                15_000,
                &Err("session append 500: oops".to_string()),
            );
            assert_eq!(draft.summary, "save → failed: session append 500: oops");
            assert!(
                draft
                    .detail
                    .contains("outcome: failed: session append 500: oops")
            );
            let _ = std::fs::remove_dir_all(&root);
        }
        #[tokio::test]
        async fn hindsight_traces_render_as_tool_rows_and_rebuild_from_the_session() {
            struct TestData(PathBuf, Option<PathBuf>);
            impl Drop for TestData {
                fn drop(&mut self) {
                    crate::session::storage::set_test_data_dir(self.1.take());
                    let _ = std::fs::remove_dir_all(&self.0);
                }
            }
            let root =
                std::env::temp_dir().join(format!("zs-hindsight-trace-{}", uuid::Uuid::new_v4()));
            let _data = TestData(
                root.clone(),
                crate::session::storage::set_test_data_dir(Some(root)),
            );
            let (server, registration, listener) = test_server(Arc::default());
            drop(listener);
            let mut events = server.events.subscribe();
            {
                let mut session = server.session.lock().await;
                session.add_message(MessageRole::User, "first prompt");
                session.add_message(MessageRole::Assistant, "first answer");
            }

            let draft = MemoryTraceDraft {
                label: "hindsight-reflect",
                summary: "reflect → 1.0 KB in context".to_string(),
                ms: 1_500,
                detail: "hindsight reflect\noutcome: answered\n".to_string(),
            };
            let row = push_memory_trace(&server, 0, draft)
                .await
                .expect("the trace row");
            assert!(row.text.starts_with("◈ hindsight("), "{}", row.text);
            assert!(
                row.text.contains("reflect → 1.0 KB in context"),
                "{}",
                row.text
            );
            let artifact = row.artifact.as_ref().expect("a detail artifact");
            assert!(artifact.path.exists(), "{}", artifact.path.display());
            assert_eq!(artifact.kind, "hindsight");

            server.append_lines("hindsight-render", 1, vec![row]).await;
            let event = timeout(Duration::from_secs(2), async {
                loop {
                    let form = events.recv().await.unwrap();
                    if form.contains(":type hindsight-render") {
                        return form;
                    }
                }
            })
            .await
            .expect("a hindsight-render event");
            assert!(event.contains("hindsight("), "{event}");

            // A transcript rebuilt from the session draws the same row before
            // the message it was recorded for.
            let session = server.session.lock().await;
            let stored = session.hindsight.as_ref().expect("memory state");
            assert_eq!(stored.traces.len(), 1);
            assert_eq!(stored.traces[0].message_index, 0);
            let cli = Cli::default();
            let cfg = Config::default();
            let context = crate::context::load(true);
            let lines = render_session_lines_for(
                &session,
                &cli,
                &cfg,
                &context,
                100,
                None,
                SessionRenderView::Compact,
            )
            .await;
            let row_index = lines
                .iter()
                .position(|line| line.text.contains("reflect → 1.0 KB"))
                .expect("the rebuilt transcript draws the trace");
            let prompt_index = lines
                .iter()
                .position(|line| line.role == Some(MessageRole::User))
                .expect("the prompt line");
            assert!(row_index < prompt_index, "the row sits before its prompt");
            let _ = std::fs::remove_dir_all(&registration.dir);
        }
        #[tokio::test]
        async fn question_request_marks_attention_until_answered() {
            let (server, registration, listener) = test_server(Arc::default());
            drop(listener);
            let (ask_tx, ask_rx) = mpsc::channel(4);
            let pump = tokio::spawn(permission_pump(server.clone(), ask_rx));
            let mut events = server.events.subscribe();
            let (reply, _answer) = tokio::sync::oneshot::channel();
            ask_tx
                .send(AskRequest {
                    options: Some(vec!["Red".into(), "Blue".into()]),
                    tool: "request_user_input".into(),
                    input: "Which color?".into(),
                    reply,
                })
                .await
                .unwrap();
            let event = timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(event.contains(":type question-request"));
            let session_id = server.current_session_id().await;
            assert!(
                crate::extras::emacs_attention::list_in(&server.attention_root)
                    .unwrap()
                    .contains(&session_id)
            );

            let (out, _out_rx) = mpsc::channel(4);
            let cmd = parse_command("(question-answer :request 1 :decision answer :text \"Blue\")")
                .unwrap();
            handle_question_answer(&server, &cmd, &out).await.unwrap();
            assert!(
                crate::extras::emacs_attention::list_in(&server.attention_root)
                    .unwrap()
                    .is_empty()
            );
            pump.abort();
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn user_compaction_marks_attention_and_render_keeps_it() {
            let (server, registration, listener) = test_server(Arc::default());
            drop(listener);
            let session_id = server.current_session_id().await;
            let (out, _out_rx) = mpsc::channel(8);

            let compact = parse_command("(compact :request 1)").unwrap();
            handle_command(server.clone(), compact, &out).await;
            assert!(
                crate::extras::emacs_attention::list_in(&server.attention_root)
                    .unwrap()
                    .contains(&session_id)
            );

            let render = parse_command("(render :request 2 :cols 80)").unwrap();
            handle_command(server.clone(), render, &out).await;
            assert!(
                crate::extras::emacs_attention::list_in(&server.attention_root)
                    .unwrap()
                    .contains(&session_id)
            );

            let attach = parse_command("(attach :request 3 :cols 80)").unwrap();
            handle_command(server.clone(), attach, &out).await;
            assert!(
                crate::extras::emacs_attention::list_in(&server.attention_root)
                    .unwrap()
                    .is_empty()
            );
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn session_title_changes_broadcast_the_latest_name() {
            let (server, registration, listener) = test_server(Arc::default());
            drop(listener);
            let mut events = server.events.subscribe();
            server
                .session
                .lock()
                .await
                .add_message(MessageRole::User, "rename me");
            server.update_meta_from_session().await;
            let event = timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(event.contains(":type session-title"));
            assert!(event.contains(":title \"rename me\""));

            server.update_meta_from_session().await;
            assert!(
                timeout(Duration::from_millis(100), events.recv())
                    .await
                    .is_err()
            );
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn attaching_replays_pending_permissions_only_to_attaching_client() {
            let (server, registration, listener) = test_server(Arc::default());
            drop(listener);
            let mut events = server.events.subscribe();
            let mut replies = Vec::new();
            for id in [2, 1] {
                let (reply, receiver) = tokio::sync::oneshot::channel();
                replies.push(receiver);
                server.mutable.lock().await.pending_permissions.insert(
                    id,
                    AskRequest {
                        options: None,
                        tool: "bash".into(),
                        input: "echo \"permission\"".into(),
                        reply,
                    },
                );
            }
            let (out_tx, mut out_rx) = mpsc::channel(8);
            let attach = parse_command("(attach :request 10 :cols 80)").unwrap();
            handle_attach(&server, &attach, &out_tx).await.unwrap();
            assert!(
                out_rx
                    .recv()
                    .await
                    .unwrap()
                    .contains(":type session-render")
            );
            for id in [1, 2] {
                let event = out_rx.recv().await.unwrap();
                assert!(event.contains(":type permission-request"));
                assert!(event.contains(&permission_request_fields(
                    id,
                    "bash",
                    "echo \"permission\"",
                )));
            }
            assert!(matches!(
                events.try_recv(),
                Err(broadcast::error::TryRecvError::Empty)
            ));

            let answer =
                parse_command("(permission-answer :request 1 :decision allow-once)").unwrap();
            handle_permission_answer(&server, &answer, &out_tx)
                .await
                .unwrap();
            assert!(matches!(
                replies.remove(1).await.unwrap(),
                UserDecision::AllowOnce
            ));
            let _ = out_rx.recv().await.unwrap();

            handle_attach(&server, &attach, &out_tx).await.unwrap();
            assert!(
                out_rx
                    .recv()
                    .await
                    .unwrap()
                    .contains(":type session-render")
            );
            let event = out_rx.recv().await.unwrap();
            assert!(event.contains(":type permission-request :request 2"));
            assert!(out_rx.try_recv().is_err());
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn live_subagent_socket_streams_same_process_turn() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server_mode(prompts, true);
            let socket_path = registration.socket_path.clone();
            let accept_server = server.clone();
            let accept_task = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                handle_client(accept_server, stream).await;
            });
            let stream = tokio::net::UnixStream::connect(&socket_path).await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader).lines();
            let ready = read_until(&mut reader, "ready", Duration::from_secs(1)).await;
            assert!(ready.contains(&format!(":pid {}", std::process::id())));
            writer
                .write_all(b"(attach :request 1 :cols 80)\n")
                .await
                .unwrap();
            let _ = read_until(&mut reader, "session-render", Duration::from_secs(1)).await;
            {
                let mut mutable = server.mutable.lock().await;
                mutable.running = true;
                mutable.turn = 1;
            }
            let prompt_server = server.clone();
            let prompt_task = tokio::spawn(async move {
                run_prompt_once(prompt_server, "live".to_string(), 1, false).await
            });

            let done = read_until(&mut reader, ":type done", Duration::from_secs(1)).await;
            assert!(done.contains(":turn 1"));
            assert_eq!(
                prompt_task.await.unwrap().1.as_deref(),
                Some("received live")
            );
            drop(writer);
            accept_task.abort();
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn subagent_force_finalizes_at_soft_deadline() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server_mode(prompts.clone(), true);
            drop(listener);
            {
                let mut mutable = server.mutable.lock().await;
                mutable.running = true;
                mutable.turn = 1;
            }

            let response = run_subagent_prompt(
                server.clone(),
                "sleep".to_string(),
                Some(Duration::from_millis(10)),
            )
            .await
            .unwrap();

            assert_eq!(
                response,
                Some(format!("received {SUBAGENT_FINALIZE_PROMPT}"))
            );
            assert_eq!(
                prompts.lock().unwrap_or_else(|e| e.into_inner()).as_slice(),
                &["sleep".to_string(), SUBAGENT_FINALIZE_PROMPT.to_string()]
            );
            let session = server.session.lock().await;
            assert!(
                session
                    .messages
                    .iter()
                    .any(|message| message.content == SUBAGENT_FINALIZE_PROMPT)
            );
            drop(session);
            assert!(server.mutable.lock().await.finalizing);
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn subagent_does_not_finalize_when_work_finishes_early() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server_mode(prompts.clone(), true);
            drop(listener);
            {
                let mut mutable = server.mutable.lock().await;
                mutable.running = true;
                mutable.turn = 1;
            }

            let response =
                run_subagent_prompt(server, "quick".to_string(), Some(Duration::from_secs(1)))
                    .await
                    .unwrap();

            assert_eq!(response.as_deref(), Some("received quick"));
            assert_eq!(
                prompts.lock().unwrap_or_else(|e| e.into_inner()).as_slice(),
                &["quick".to_string()]
            );
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn live_subagent_preserves_provider_error() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server_mode(prompts, true);
            drop(listener);
            {
                let mut mutable = server.mutable.lock().await;
                mutable.running = true;
                mutable.turn = 1;
            }

            let (_, response) =
                run_prompt_once(server.clone(), "error".to_string(), 1, false).await;

            assert!(response.is_none());
            assert_eq!(
                server.mutable.lock().await.last_error.as_deref(),
                Some("test provider error")
            );
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn lagged_client_resyncs_with_a_full_session_render() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server(prompts);
            drop(listener);
            {
                let mut session = server.session.lock().await;
                session.add_message(MessageRole::User, "question");
                session.add_message(MessageRole::Assistant, "answer");
            }
            let (out_tx, mut out_rx) = mpsc::channel(1);

            resync_client_render(&server, &out_tx).await.unwrap();

            let render = out_rx.recv().await.unwrap();
            assert!(render.contains(":type session-render :replace-from 0"));
            assert!(render.contains("question"));
            assert!(render.contains("answer"));
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn track_proposal_roundtrip_and_detached_replay() {
            use crate::extras::tracks::{handoff, tests::Isolated};
            let _dir = Isolated::new();
            let (server, _registration, _listener) = test_server(Arc::default());
            assert!(tracks::proposer(&server).is_some());
            let id = server.current_session_id().await;
            let args = serde_json::json!({"title":"Review", "instructions":"Watch https://example.org/review/1\nDo not send messages", "at":"2h"});
            let detached = tracks::propose(&server, args.clone()).await.unwrap();
            assert_eq!(detached["status"], "pending");
            let (tx, mut rx) = mpsc::channel(16);
            let attach = parse_command("(attach :request 1 :handoffs t)").unwrap();
            handle_command(server.clone(), attach, &tx).await;
            let read = |event: String| {
                let event = parse_command(&event).unwrap();
                assert_eq!(string_arg(&event, "session").unwrap(), id);
                let proposal: handoff::Proposal =
                    serde_json::from_str(&string_arg(&event, "proposal").unwrap()).unwrap();
                assert_eq!(proposal.session.to_string(), id);
                parse_command(&format!(
                    "(track-ack :id {})",
                    sexp_quote(&proposal.id.to_string())
                ))
                .unwrap()
            };
            let event = loop {
                let event = rx.try_recv().unwrap();
                if event.contains(":type track-handoff") {
                    break event;
                }
            };
            assert!(event.contains(detached["proposal_id"].as_str().unwrap()));
            handle_command(server.clone(), read(event), &tx).await;
            assert!(handoff::pending(id.parse().unwrap()).unwrap().is_empty());
            let (result, _) = tokio::join!(tracks::propose(&server, args), async {
                let event = rx.recv().await.unwrap();
                handle_command(server.clone(), read(event), &tx).await;
            });
            let created = result.unwrap();
            assert_eq!(created["status"], "created");
            assert!(created["track_id"].is_string());
            assert!(handoff::pending(id.parse().unwrap()).unwrap().is_empty());
            assert!(
                !crate::session::storage::data_dir()
                    .join("tracks.json")
                    .exists()
            );
            // No capabilities on subagent attachments or personal turns.
            let (mut other, _registration, _listener) = test_server_mode(Arc::default(), true);
            assert!(tracks::proposer(&other).is_none());
            let state = Arc::get_mut(&mut other).unwrap();
            state.read_only = false;
            state.cli.agent_role = crate::cli::AgentRole::Personal;
            assert!(tracks::proposer(&other).is_none());
        }

        #[tokio::test]
        async fn track_wakes_require_the_idle_owner_and_run_in_personal_chat() {
            use crate::cli::AgentRole;
            use crate::extras::tracks::{
                store::{Autonomy, Fields, Status, Store},
                tests::Isolated,
            };
            let _dir = Isolated::new();
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (mut server, _registration, _listener) = test_server(prompts.clone());
            let session_id = server.current_session_id().await;
            let track = Store::write(|s| {
                s.agent_session = Some(session_id);
                s.create(
                    &Fields {
                        title: Some("Review".to_owned()),
                        autonomy: Some(Autonomy::Investigate),
                        ..Default::default()
                    },
                    chrono::Utc::now(),
                )
            })
            .unwrap();
            let (out, mut replies) = mpsc::channel(4);
            let wake = || {
                parse_command(&format!(
                    "(track-check :request 1 :id {})",
                    sexp_quote(&track.id)
                ))
                .unwrap()
            };
            handle_command(server.clone(), wake(), &out).await;
            assert!(
                replies
                    .recv()
                    .await
                    .unwrap()
                    .contains("not the personal agent")
            );
            Arc::get_mut(&mut server).unwrap().cli.agent_role = AgentRole::Personal;
            server.mutable.lock().await.running = true;
            handle_command(server.clone(), wake(), &out).await;
            assert!(replies.recv().await.unwrap().contains("busy"));
            assert!(Store::read().unwrap().tracks[0].run_id.is_none());
            server.mutable.lock().await.running = false;
            // No client command: the daemon picks up the overdue check on startup.
            let scheduler = tokio::spawn(tracks::schedule(server.clone()));
            timeout(Duration::from_secs(3), async {
                while Store::read().unwrap().tracks[0].status == Status::Active {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            scheduler.abort();
            wait_for_not_running(&server).await;
            assert!(
                prompts
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|text| text.contains(&track.id))
            );
            let store = Store::read().unwrap();
            assert_eq!(store.tracks[0].status, Status::Completed);
            assert!(store.tracks[0].unread);
            assert!(!server.session.lock().await.messages.is_empty());
            handle_command(server.clone(), wake(), &out).await;
            assert!(replies.recv().await.unwrap().contains("skipped"));
        }

        #[tokio::test]
        async fn read_only_server_rejects_prompt() {
            let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (server, registration, listener) = test_server_mode(prompts.clone(), true);
            drop(listener);
            let (out_tx, mut out_rx) = mpsc::channel(4);
            let cmd = parse_command("(prompt :request 7 :text \"no\")").unwrap();

            handle_command(server, cmd, &out_tx).await;

            let response = out_rx.recv().await.unwrap();
            assert!(response.contains("read-only"));
            assert!(prompts.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        #[tokio::test]
        async fn activity_is_published_without_a_connected_client() {
            let (server, registration, _listener) = test_server(Arc::default());
            let read_activity = || {
                let meta: SessionMeta = serde_json::from_slice(
                    &std::fs::read(registration.dir.join("meta.json")).unwrap(),
                )
                .unwrap();
                meta.activity.unwrap()
            };
            server.update_meta_from_session().await;
            assert_eq!(read_activity(), "idle");
            server.mutable.lock().await.running = true;
            server.update_meta_from_session().await;
            assert_eq!(read_activity(), "running");
            let (reply, receiver) = tokio::sync::oneshot::channel();
            server.mutable.lock().await.pending_permissions.insert(
                1,
                AskRequest {
                    options: None,
                    tool: "bash".into(),
                    input: "command".into(),
                    reply,
                },
            );
            server
                .broadcast_event("permission-request", String::new())
                .await;
            assert_eq!(read_activity(), "waiting-permission");
            drop(receiver);
            server.mutable.lock().await.running = false;
            server.update_meta_from_session().await;
            assert_eq!(read_activity(), "idle");
            let driver = tokio::spawn(std::future::pending::<()>());
            server.mutable.lock().await.driver_abort_handle = Some(driver.abort_handle());
            server.update_meta_from_session().await;
            assert_eq!(read_activity(), "running");
            driver.abort();
            finish_driver(&server, 0).await;
            assert_eq!(read_activity(), "idle");
            #[cfg(feature = "loop")]
            {
                server.mutable.lock().await.loop_state =
                    Some(crate::extras::r#loop::LoopState::new(
                        "goal".into(),
                        PathBuf::from("plan.md"),
                        None,
                        None,
                    ));
                server.update_meta_from_session().await;
                assert_eq!(read_activity(), "running");
                server.mutable.lock().await.loop_state = None;
            }
            let legacy = serde_json::json!({"session_id":"old", "pid":1, "cwd":"/tmp", "model":"test", "provider":"test", "created_at":"now", "updated_at":"now", "title":"test", "tokens":0, "context_window":0, "protocol":1, "socket":"/tmp/sock"});
            let meta: SessionMeta = serde_json::from_value(legacy).unwrap();
            assert!(meta.activity.is_none());
        }

        #[tokio::test]
        async fn fast_mode_protocol_changes_state_broadcasts_and_restores_status() {
            let (server, _registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            server.session.lock().await.provider = "openai-codex".into();
            let mut events = server.events.subscribe();
            let (tx, mut rx) = mpsc::channel(8);
            for (action, expected) in [("on", true), ("status", true), ("off", false)] {
                let cmd = parse_command(&format!("(fast :request 1 :state {action})")).unwrap();
                handle_fast(&server, &cmd, &tx).await.unwrap();
                let response = rx.recv().await.unwrap();
                assert!(response.contains(":fast-mode-available t"), "{response}");
                assert!(
                    response.contains(if expected {
                        ":fast-mode t"
                    } else {
                        ":fast-mode nil"
                    }),
                    "{response}"
                );
                assert_eq!(
                    server.session.lock().await.service_tier,
                    Some(if expected {
                        crate::config::ServiceTier::Fast
                    } else {
                        crate::config::ServiceTier::Standard
                    })
                );
                if action == "status" {
                    assert!(events.try_recv().is_err());
                } else {
                    assert!(events.recv().await.unwrap().contains(":type fast-mode"));
                }
                handle_status(&server, &parse_command("(status :request 2)").unwrap(), &tx)
                    .await
                    .unwrap();
                let status = rx.recv().await.unwrap();
                assert!(
                    status.contains(if expected {
                        ":fast-mode t"
                    } else {
                        ":fast-mode nil"
                    }),
                    "{status}"
                );
            }
        }

        #[tokio::test]
        async fn fast_mode_protocol_rejects_busy_invalid_and_non_codex_changes() {
            let (server, _registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            let (tx, mut rx) = mpsc::channel(8);
            let on = parse_command("(fast :state on)").unwrap();
            assert!(handle_fast(&server, &on, &tx).await.is_err());
            server.session.lock().await.provider = "codex".into();
            server.mutable.lock().await.running = true;
            assert!(handle_fast(&server, &on, &tx).await.is_err());
            assert_eq!(server.session.lock().await.service_tier, None);
            handle_fast(
                &server,
                &parse_command("(fast :state status)").unwrap(),
                &tx,
            )
            .await
            .unwrap();
            assert!(rx.recv().await.unwrap().contains(":fast-mode nil"));
            server.mutable.lock().await.running = false;
            assert!(
                handle_fast(
                    &server,
                    &parse_command("(fast :state invalid)").unwrap(),
                    &tx
                )
                .await
                .is_err()
            );
            assert_eq!(server.session.lock().await.service_tier, None);
        }

        #[test]
        fn fast_mode_metadata_keeps_saved_preference_and_hides_it_for_other_providers() {
            let mut session = Session::new("codex", "gpt-5.5", 1000);
            session.service_tier = Some(crate::config::ServiceTier::Fast);
            let saved = serde_json::to_string(&session).unwrap();
            let mut session: Session = serde_json::from_str(&saved).unwrap();
            let meta = SessionMeta::from_session(&session, Path::new("/tmp/unused-socket"));
            assert!(meta.fast_mode);
            assert!(meta.fast_mode_available);
            let encoded = meta_to_sexp(&meta);
            assert!(encoded.contains(":fast-mode-available t :fast-mode t"));
            let mut legacy = serde_json::to_value(&meta).unwrap();
            legacy.as_object_mut().unwrap().remove("fast_mode");
            legacy
                .as_object_mut()
                .unwrap()
                .remove("fast_mode_available");
            let legacy: SessionMeta = serde_json::from_value(legacy).unwrap();
            assert!(!legacy.fast_mode);
            assert!(!legacy.fast_mode_available);
            session.provider = "anthropic".into();
            let meta = SessionMeta::from_session(&session, Path::new("/tmp/unused-socket"));
            assert!(!meta.fast_mode);
            assert!(!meta.fast_mode_available);
            assert_eq!(session.service_tier, Some(crate::config::ServiceTier::Fast));
        }

        #[tokio::test]
        async fn fork_protocol_saves_new_session_without_changing_source_or_broadcasting() {
            struct TestData(PathBuf, Option<PathBuf>);
            impl Drop for TestData {
                fn drop(&mut self) {
                    crate::session::storage::set_test_data_dir(self.1.take());
                    let _ = std::fs::remove_dir_all(&self.0);
                }
            }
            let root =
                std::env::temp_dir().join(format!("zs-fork-protocol-{}", uuid::Uuid::new_v4()));
            let _data = TestData(
                root.clone(),
                crate::session::storage::set_test_data_dir(Some(root)),
            );
            let (mut server, _registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            Arc::get_mut(&mut server).unwrap().cli.no_session = false;
            {
                let mut session = server.session.lock().await;
                session.add_message(MessageRole::User, "original prompt");
                session.add_message(MessageRole::Assistant, "original answer");
                session.add_message(MessageRole::User, "edit this prompt");
                session.messages[2].attachments.push(
                    crate::session::SessionAttachment::from_stored(
                        "draft.png",
                        "draft.png",
                        "image/png",
                        5,
                    ),
                );
                let media = crate::session::storage::media_dir(&session.id);
                std::fs::create_dir_all(&media).unwrap();
                std::fs::write(media.join("draft.png"), b"image").unwrap();
                session.service_tier = Some(crate::config::ServiceTier::Fast);
                crate::session::storage::save_session(&session).unwrap();
            }
            let original = server.session.lock().await.clone();
            let original_bytes =
                std::fs::read(crate::session::storage::session_path(&original.id)).unwrap();
            let mut events = server.events.subscribe();
            let (tx, mut rx) = mpsc::channel(8);
            handle_command(
                server.clone(),
                parse_command("(fork :request 12)").unwrap(),
                &tx,
            )
            .await;
            let response = parse_command(&rx.recv().await.unwrap()).unwrap();
            assert_eq!(response.name, "ok");
            assert_eq!(request_arg(&response).as_deref(), Some("12"));
            let id = string_arg(&response, "fork-session").unwrap();
            assert_ne!(id, original.id.as_str());
            assert_eq!(
                string_arg(&response, "fork-cwd").unwrap(),
                original.working_dir.as_str()
            );
            let saved: Session = serde_json::from_slice(
                &std::fs::read(crate::session::storage::session_path(&id)).unwrap(),
            )
            .unwrap();
            assert_eq!(saved.messages.len(), original.messages.len());
            assert_eq!(saved.service_tier, original.service_tier);
            assert_eq!(
                std::fs::read(crate::session::storage::session_path(&original.id)).unwrap(),
                original_bytes
            );
            assert_eq!(
                serde_json::to_value(&*server.session.lock().await).unwrap(),
                serde_json::to_value(&original).unwrap()
            );
            assert!(matches!(
                events.try_recv(),
                Err(broadcast::error::TryRecvError::Empty)
            ));
            for invalid in ["nil", "-1", "invalid", "1", "99"] {
                handle_command(
                    server.clone(),
                    parse_command(&format!("(fork :index {invalid})")).unwrap(),
                    &tx,
                )
                .await;
                assert_eq!(
                    parse_command(&rx.recv().await.unwrap()).unwrap().name,
                    "error"
                );
            }
            handle_command(
                server.clone(),
                parse_command("(fork :request 13 :index 2)").unwrap(),
                &tx,
            )
            .await;
            let response = parse_command(&rx.recv().await.unwrap()).unwrap();
            assert_eq!(response.name, "ok");
            assert_eq!(
                string_arg(&response, "fork-text").as_deref(),
                Some("edit this prompt")
            );
            let id = string_arg(&response, "fork-session").unwrap();
            let saved: Session = serde_json::from_slice(
                &std::fs::read(crate::session::storage::session_path(&id)).unwrap(),
            )
            .unwrap();
            assert_eq!(saved.messages.len(), 2);
            let files = string_list_arg(&response, "fork-files").unwrap();
            assert_eq!(files.len(), 1);
            assert!(Path::new(&files[0]).starts_with(crate::session::storage::media_dir(&id)));
            assert_eq!(std::fs::read(&files[0]).unwrap(), b"image");
            assert_eq!(
                std::fs::read(crate::session::storage::session_path(&original.id)).unwrap(),
                original_bytes
            );
        }

        #[tokio::test]
        async fn fork_protocol_rejects_no_session_busy_loop_and_read_only_requests() {
            let (mut server, _registration, _listener) =
                test_server(Arc::new(std::sync::Mutex::new(Vec::new())));
            let (tx, mut rx) = mpsc::channel(8);
            let cmd = parse_command("(fork :request 1)").unwrap();
            assert!(
                handle_fork(&server, &cmd, &tx)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("--no-session")
            );
            Arc::get_mut(&mut server).unwrap().cli.no_session = false;
            server.mutable.lock().await.running = true;
            assert!(
                handle_fork(&server, &cmd, &tx)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("running")
            );
            server.mutable.lock().await.running = false;
            #[cfg(feature = "loop")]
            {
                server.mutable.lock().await.loop_state =
                    Some(crate::extras::r#loop::LoopState::new(
                        "test".to_string(),
                        PathBuf::from("PLAN.md"),
                        None,
                        None,
                    ));
                assert!(
                    handle_fork(&server, &cmd, &tx)
                        .await
                        .unwrap_err()
                        .to_string()
                        .contains("loop")
                );
                server.mutable.lock().await.loop_state = None;
            }
            let indexed = parse_command("(fork :index -1)").unwrap();
            assert!(handle_fork(&server, &indexed, &tx).await.is_err());
            Arc::get_mut(&mut server).unwrap().read_only = true;
            handle_command(server.clone(), cmd, &tx).await;
            assert!(rx.recv().await.unwrap().contains("read-only"));
        }

        #[tokio::test]
        async fn html_preview_requires_attach_and_matching_reply() {
            use rig::tool::Tool;
            let (server, registration, listener) = test_server(Arc::default());
            drop(listener);
            let (socket, peer) = tokio::net::UnixStream::pair().unwrap();
            let task = tokio::spawn(handle_client(server.clone(), socket));
            let (reader, mut writer) = peer.into_split();
            let mut reader = BufReader::new(reader).lines();
            let wait = Duration::from_secs(5);
            read_until(&mut reader, "ready", wait).await;
            assert!(server.html_clients.lock().await.is_empty());
            writer
                .write_all(b"(attach :html t :cols 80)\n")
                .await
                .unwrap();
            read_until(&mut reader, ":type session-render", wait).await;
            let (tool, render) =
                html::tools(server.html_clients.lock().await[0].clone(), None, None);
            let call = tokio::spawn(async move {
                let args = serde_json::from_value(
                    serde_json::json!({"html":"<p>hello</p>","capture_after_ms":1200,"width":42}),
                )
                .unwrap();
                tool.call(&mut rig::tool::ToolContext::new(), args).await
            });
            let event = read_until(&mut reader, ":type html_preview", wait).await;
            assert!(event.contains("<p>hello</p>"));
            assert!(event.contains(":capture-after-ms 1200 :width 42"));
            writer.write_all(b"(html-result :request 2 :error \"stale\")\n(html-result :request 1 :result \"ok\")\n").await.unwrap();
            let output = call.await.unwrap().unwrap();
            let id = output
                .as_text()
                .unwrap()
                .strip_prefix("preview_id: ")
                .unwrap()
                .strip_suffix("\nok\nScreenshot unavailable")
                .unwrap()
                .to_string();
            assert_eq!(id, html::preview_id("<p>hello</p>"));
            let call = tokio::spawn(async move {
                let args =
                    serde_json::from_value(serde_json::json!({"preview_id":id,"title":"Test"}))
                        .unwrap();
                render.call(&mut rig::tool::ToolContext::new(), args).await
            });
            let event = read_until(&mut reader, ":type html_render", wait).await;
            assert!(event.contains(":title \"Test\" :html \"<p>hello</p>\""));
            assert!(!event.contains(":capture-after-ms") && !event.contains(":width"));
            writer
                .write_all(b"(html-result :request 2 :result \"shown\")\n")
                .await
                .unwrap();
            assert_eq!(call.await.unwrap().unwrap().as_text(), Some("shown"));
            drop(writer);
            timeout(wait, task).await.unwrap().unwrap();
            assert!(server.html_clients.lock().await.is_empty());
            let _ = std::fs::remove_dir_all(&registration.dir);
        }

        pub(super) fn test_server(
            prompts: Arc<std::sync::Mutex<Vec<String>>>,
        ) -> (Arc<Server>, Registration, UnixListener) {
            test_server_mode(prompts, false)
        }

        fn test_server_mode(
            prompts: Arc<std::sync::Mutex<Vec<String>>>,
            read_only: bool,
        ) -> (Arc<Server>, Registration, UnixListener) {
            let client = AnyClient::Test(crate::provider::TestClient { prompts });
            let session = Session::new("test", "test", 0);
            let (registration, listener) = Registration::create(&session).unwrap();
            let socket_path = registration.socket_path.clone();
            let server = Arc::new(Server {
                telegram: Default::default(),
                html_clients: Mutex::default(),
                track_clients: Mutex::default(),
                track_ack: tokio::sync::Notify::new(),
                tool_render_lock: Mutex::new(()),
                memory_writeback: Mutex::new(()),
                memory_ops: std::sync::Mutex::new(Vec::new()),
                activity: Mutex::new(ActivityState::default()),
                client: Mutex::new(client),
                cli: Cli {
                    no_session: true,
                    ..Cli::default()
                },
                cfg: Config {
                    goal_max_nudges: Some(0),
                    ..Config::default()
                },
                context: Mutex::new(crate::context::load(true)),
                session: Mutex::new(session),
                permission: None,
                ask_tx: None,
                sandbox: Sandbox::new(false, "bwrap"),
                shell: Default::default(),
                status_signals: None,
                #[cfg(feature = "mcp")]
                mcp_manager: Mutex::new(None),
                events: broadcast::channel(EVENT_BUFFER).0,
                mutable: Mutex::new(MutableState {
                    queue: None,
                    seq: 0,
                    cols: DEFAULT_COLS,
                    line_count: 0,
                    running: false,
                    reasoning_enabled: true,
                    reasoning_effort: None,
                    abort_handle: None,
                    driver_abort_handle: None,
                    turn: 0,
                    #[cfg(feature = "loop")]
                    loop_state: None,
                    next_artifact_id: 1,
                    next_permission_id: 1,
                    pending_permissions: HashMap::new(),
                    permission_wait: None,
                    last_event_at: None,
                    last_title: "untitled".to_string(),
                    active_live_output: HashMap::new(),
                    active_response: None,
                    last_error: None,
                    finalizing: false,
                    hindsight_notice: None,
                }),
                read_only,
                btw: false,
                attention_root: registration.dir.join("attention"),
                registry_dir: registration.dir.clone(),
                socket_path,
            });
            (server, registration, listener)
        }

        async fn read_until(
            reader: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
            needle: &str,
            duration: Duration,
        ) -> String {
            timeout(duration, async {
                loop {
                    let line = reader.next_line().await.unwrap().unwrap();
                    if line.contains(needle) {
                        return line;
                    }
                }
            })
            .await
            .unwrap()
        }

        async fn wait_for_prompt(prompts: &Arc<std::sync::Mutex<Vec<String>>>, prompt: &str) {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if prompts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .any(|p| p == prompt)
                {
                    return;
                }
                assert!(std::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        async fn wait_for_not_running(server: &Arc<Server>) {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if !server.mutable.lock().await.running {
                    return;
                }
                assert!(std::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        async fn wait_for_active_command(server: &Arc<Server>) {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if server.sandbox.active_group_count() == 1 {
                    return;
                }
                assert!(std::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
}

#[cfg(unix)]
pub use imp::{
    board_login, cli_request, print_archive, print_sessions, serve, serve_btw, serve_subagent,
    session_socket_path, wake_track,
};

#[cfg(not(unix))]
#[allow(clippy::too_many_arguments)]
pub async fn serve(
    _client: crate::provider::AnyClient,
    _cli: crate::cli::Cli,
    _cfg: crate::config::Config,
    _context: crate::context::ContextFiles,
    _session: crate::session::Session,
    _permission: Option<crate::permission::checker::PermCheck>,
    _ask_tx: Option<crate::permission::ask::AskSender>,
    _ask_rx: Option<crate::permission::ask::AskReceiver>,
    _sandbox: crate::sandbox::Sandbox,
    _status_signals: Option<crate::extras::status_signals::StatusSignals>,
) -> anyhow::Result<()> {
    anyhow::bail!("native Emacs protocol requires Unix sockets")
}

#[cfg(not(unix))]
#[allow(clippy::too_many_arguments)]
pub async fn serve_subagent(
    _client: crate::provider::AnyClient,
    _cli: crate::cli::Cli,
    _cfg: crate::config::Config,
    _context: crate::context::ContextFiles,
    _session: crate::session::Session,
    _permission: Option<crate::permission::checker::PermCheck>,
    _ask_tx: Option<crate::permission::ask::AskSender>,
    _ask_rx: Option<crate::permission::ask::AskReceiver>,
    _sandbox: crate::sandbox::Sandbox,
    _status_signals: Option<crate::extras::status_signals::StatusSignals>,
    _prompt: String,
) -> anyhow::Result<()> {
    anyhow::bail!("live subagent attachment requires Unix sockets")
}

#[cfg(not(unix))]
pub fn session_socket_path(_session_id: &str) -> std::path::PathBuf {
    std::path::PathBuf::new()
}

#[cfg(not(unix))]
pub fn print_sessions() -> anyhow::Result<()> {
    anyhow::bail!("native Emacs protocol requires Unix sockets")
}

#[cfg(not(unix))]
pub async fn print_archive(_path: &std::path::Path, _cols: usize) -> anyhow::Result<()> {
    anyhow::bail!("native Emacs protocol requires Unix sockets")
}
