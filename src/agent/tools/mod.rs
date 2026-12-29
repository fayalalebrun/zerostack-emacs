pub(crate) mod bash;
pub(crate) mod context_remaining;
pub(crate) mod crc;
pub(crate) mod edit;
pub(crate) mod find_files;
pub(crate) mod goal;
pub(crate) mod grep;
pub(crate) mod html;
#[cfg(feature = "multimodal")]
pub(crate) mod image_gen;
pub(crate) mod interact;
pub(crate) mod list_dir;
pub(crate) mod read;
mod read_text;
pub(crate) mod shell;
pub(crate) mod todo;
#[cfg(feature = "veles")]
pub(crate) mod veles;
pub(crate) mod write;

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

static ACTIVE_SESSION_ID: Mutex<Option<String>> = Mutex::new(None);
static READ_LOADED_CONTEXT: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static READ_CONTEXT_METADATA: LazyLock<Mutex<HashMap<u64, Vec<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) type ContextTracker = Arc<Mutex<HashSet<PathBuf>>>;

pub(crate) fn new_context_tracker(paths: impl IntoIterator<Item = PathBuf>) -> ContextTracker {
    Arc::new(Mutex::new(paths.into_iter().collect()))
}

fn output_key(output: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    output.hash(&mut hasher);
    hasher.finish()
}

pub(crate) fn read_loaded_context() -> HashSet<PathBuf> {
    READ_LOADED_CONTEXT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub(crate) fn mark_read_context_loaded(paths: &[PathBuf]) {
    let mut loaded = READ_LOADED_CONTEXT
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    loaded.extend(paths.iter().cloned());
}

pub(crate) fn reset_read_context_loaded(paths: impl IntoIterator<Item = PathBuf>) {
    let mut loaded = READ_LOADED_CONTEXT
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    loaded.clear();
    loaded.extend(paths);
}

pub(crate) fn loaded_context_from(tracker: &Option<ContextTracker>) -> HashSet<PathBuf> {
    tracker
        .as_ref()
        .map(|t| t.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_else(read_loaded_context)
}

pub(crate) fn mark_context_loaded_in(tracker: &Option<ContextTracker>, paths: &[PathBuf]) {
    if let Some(t) = tracker {
        t.lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(paths.iter().cloned());
    } else {
        mark_read_context_loaded(paths);
    }
}

pub(crate) fn format_context_reminder(loaded: &[(PathBuf, String)]) -> Option<String> {
    if loaded.is_empty() {
        None
    } else {
        Some(format!(
            "<system-reminder>\n{}\n</system-reminder>",
            loaded
                .iter()
                .map(|(_, content)| content.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        ))
    }
}

pub(crate) fn set_active_session_id(id: impl Into<Option<String>>) {
    *ACTIVE_SESSION_ID.lock().unwrap_or_else(|e| e.into_inner()) = id.into();
}

pub(crate) fn truncate_live_tool_output(tool_name: &str, output: &str) -> String {
    let output_chars = output.chars().count();
    let (threshold, head_len, tail_len) = if matches!(tool_name, "bash" | "shell") {
        // Keep setup diagnostics, final status and a pointer to the full log.
        (4096, 1024, 2048)
    } else {
        (
            crate::session::TOOL_RESULT_SAVE_THRESHOLD,
            crate::session::TOOL_RESULT_HEAD_CHARS,
            crate::session::TOOL_RESULT_TAIL_CHARS,
        )
    };
    if output_chars <= threshold {
        return crate::extras::truncate::apply_tool_policy(output);
    }
    let head: String = output.chars().take(head_len).collect();
    let tail: String = output.chars().skip(output_chars - tail_len).collect();
    let omitted = output_chars - head_len - tail_len;
    let saved = ACTIVE_SESSION_ID
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .and_then(|id| crate::session::storage::save_tool_output(&id, tool_name, output).ok())
        .map(|path| {
            format!(
                "\n[full output saved to: {}; use the read tool on this path to inspect the complete output]",
                path.display()
            )
        })
        .unwrap_or_else(|| {
            "\n[full output was not saved; rerun a narrower command if more detail is needed]"
                .to_string()
        });

    // The char-based cap above bounds the live view; the model policy bounds
    // what the provider actually bills, so apply it last as a hard ceiling.
    let bounded = crate::extras::truncate::apply_tool_policy(&format!(
        "{head}\n\n[tool output truncated for live model context: {output_chars} characters; {omitted} omitted]{saved}\n\n{tail}"
    ));
    bounded
}

pub(crate) fn register_read_context_metadata(output: &str, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    READ_CONTEXT_METADATA
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(output_key(output), paths);
}

pub(crate) fn take_read_context_metadata(output: &str) -> Vec<String> {
    READ_CONTEXT_METADATA
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&output_key(output))
        .unwrap_or_default()
}
pub use bash::BashTool;
pub use edit::EditTool;
pub use find_files::FindFilesTool;
pub use goal::UpdateGoal;
pub use grep::GrepTool;
#[cfg(feature = "multimodal")]
pub use image_gen::GenerateImageTool;
pub use interact::{RequestUserInputTool, SleepTool};
pub use list_dir::ListDirTool;
pub use read::ReadTool;
pub use shell::{ShellArgs, ShellTool};
pub use todo::WriteTodoList;
#[cfg(feature = "veles")]
pub use veles::VelesTool;
pub use write::WriteTool;

/// Whether the active route can generate images on the ChatGPT subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageRoute {
    /// The Codex backend carries the subscription credential.
    Codex,
    /// Another provider; no image generation tool is registered.
    Unsupported,
}

use std::io;

use compact_str::CompactString;
use serde::Deserialize;

use crate::permission::ask::{AskRequest, AskSender, UserDecision};
use crate::permission::checker::{CheckResult, PermCheck};

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{0}")]
    Msg(String),
}

pub(crate) fn model_visible_tool_error(error: ToolError) -> rig::tool::ToolExecutionError {
    rig::tool::ToolExecutionError::other(error.to_string())
}

macro_rules! expose_tool_errors {
    () => {
        fn map_error(&self, error: Self::Error) -> rig::tool::ToolExecutionError {
            crate::agent::tools::model_visible_tool_error(error)
        }
    };
}
pub(crate) use expose_tool_errors;

impl From<io::Error> for ToolError {
    fn from(e: io::Error) -> Self {
        ToolError::Msg(e.to_string())
    }
}

impl From<serde_json::Error> for ToolError {
    fn from(e: serde_json::Error) -> Self {
        ToolError::Msg(e.to_string())
    }
}

pub fn is_skip_dir(name: &str) -> bool {
    matches!(name, "node_modules" | "target")
}

#[derive(Deserialize)]
pub struct ReadArgs {
    pub path: String,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Deserialize)]
pub struct WriteArgs {
    pub path: String,
    pub content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    pub path: String,
    #[serde(default)]
    pub file_crc: Option<String>,
    #[serde(default)]
    pub edits: Option<Vec<EditOp>>,
    #[serde(default)]
    pub content: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EditOperation {
    #[default]
    Replace,
    Delete,
    InsertBefore,
    InsertAfter,
    Append,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditOp {
    pub line: Option<String>,
    pub lines: Option<String>,
    pub text: String,
    #[serde(default)]
    pub operation: EditOperation,
}

#[derive(Deserialize)]
pub struct BashArgs {
    #[serde(default, rename = "__zerostack_call_id")]
    pub(crate) call_id: Option<String>,
    pub command: String,
    pub timeout: Option<u64>,
    #[cfg(feature = "rtk")]
    pub disable_rtk: Option<bool>,
}

#[derive(Deserialize)]
pub struct GrepArgs {
    pub pattern: String,
    pub path: Option<String>,
    pub include: Option<String>,
    pub context_lines: Option<usize>,
}

#[derive(Deserialize)]
pub struct FindFilesArgs {
    pub pattern: String,
    pub path: Option<String>,
}

#[derive(Deserialize)]
pub struct ListDirArgs {
    pub path: Option<String>,
}

async fn handle_ask_inner(
    ask_tx: &AskSender,
    permission: &PermCheck,
    tool: &str,
    input: &str,
) -> Result<(), ToolError> {
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    ask_tx
        .send(AskRequest {
            options: None,
            tool: CompactString::new(tool),
            input: input.to_string(),
            reply: reply_tx,
        })
        .await
        .map_err(|_| ToolError::Msg("Permission system unavailable".to_string()))?;
    match reply_rx.await {
        Ok(UserDecision::AllowOnce) => Ok(()),
        Ok(UserDecision::AllowAlways(pattern)) => {
            permission
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .add_session_allowlist(tool.to_string(), &pattern);
            Ok(())
        }
        _ => Err(ToolError::Msg("Permission denied by user".to_string())),
    }
}

pub async fn check_perm(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    input_key: &str,
) -> Result<Option<String>, ToolError> {
    let Some(perm) = permission else {
        return Ok(None);
    };
    let result = {
        let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
        guard.check(tool, input_key)
    };
    match result {
        CheckResult::Allowed => Ok(None),
        CheckResult::Denied(reason) => {
            Err(ToolError::Msg(format!("Permission denied: {}", reason)))
        }
        CheckResult::Ask => {
            let Some(tx) = ask_tx else {
                return Err(ToolError::Msg(
                    "Permission denied (non-interactive mode)".to_string(),
                ));
            };
            handle_ask_inner(tx, perm, tool, input_key).await?;
            Ok(None)
        }
    }
}

pub async fn check_perm_path(
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    tool: &str,
    path: &str,
) -> Result<Option<String>, ToolError> {
    let Some(perm) = permission else {
        return Ok(None);
    };
    let result = {
        let mut guard = perm.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_path(tool, path)
    };
    match result {
        CheckResult::Allowed => Ok(None),
        CheckResult::Denied(reason) => {
            Err(ToolError::Msg(format!("Permission denied: {}", reason)))
        }
        CheckResult::Ask => {
            let Some(tx) = ask_tx else {
                return Err(ToolError::Msg(
                    "Permission denied (non-interactive mode)".to_string(),
                ));
            };
            handle_ask_inner(tx, perm, tool, path).await?;
            Ok(None)
        }
    }
}
