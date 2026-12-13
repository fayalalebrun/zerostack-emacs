//! Report how much of the context window is left.
//!
//! Compaction is reactive: it runs when the window is already full. A model that
//! can ask for the remaining budget can plan instead — finish a file, defer a
//! wide search, or summarize its own state before the window resets. The
//! numbers come from the provider's last usage report, which is the only figure
//! that includes reasoning and cache traffic.

use std::sync::Mutex;

use rig::tool::Tool;
use serde::Deserialize;
use serde_json::json;

/// Snapshot of context pressure for the active session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    /// Total window the model accepts.
    pub window: u64,
    /// Tokens the provider reported for the most recent request.
    pub used: u64,
    /// Tokens held back so the reply has room.
    pub reserve: u64,
}

impl ContextUsage {
    pub fn remaining(&self) -> u64 {
        self.window
            .saturating_sub(self.used)
            .saturating_sub(self.reserve)
    }

    /// Share of the usable budget that is already spent, 0-100.
    pub fn percent_used(&self) -> u64 {
        let usable = self.window.saturating_sub(self.reserve);
        if usable == 0 {
            return 0;
        }
        (self.used.min(usable) * 100 / usable) as u64
    }
}

static CONTEXT_USAGE: Mutex<Option<ContextUsage>> = Mutex::new(None);

/// Record the current session's context pressure.
pub(crate) fn set_context_usage(usage: ContextUsage) {
    *CONTEXT_USAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(usage);
}

/// Forget the snapshot, for example when no session is active.
pub(crate) fn clear_context_usage() {
    *CONTEXT_USAGE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Latest recorded pressure, when a session has reported one.
pub fn context_usage() -> Option<ContextUsage> {
    *CONTEXT_USAGE.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Deserialize)]
pub struct ContextRemainingArgs {}

/// `get_context_remaining`: report the remaining context budget.
pub struct ContextRemainingTool;

impl ContextRemainingTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ContextRemainingTool {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for ContextRemainingTool {
    const NAME: &'static str = "get_context_remaining";

    type Error = crate::agent::tools::ToolError;
    crate::agent::tools::expose_tool_errors!();
    type Args = ContextRemainingArgs;
    type Output = String;

    fn description(&self) -> String {
        "Report how much context window is left before compaction. Use it before a wide search, a large file read, or a long tool loop when the session has been running for a while.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        _args: Self::Args,
    ) -> Result<Self::Output, Self::Error> {
        let Some(usage) = context_usage() else {
            return Ok("No context usage has been reported yet for this session. Assume a normal budget and keep tool calls narrow.".to_string());
        };
        let remaining = usage.remaining();
        let percent = usage.percent_used();
        let guidance = if percent >= 90 {
            "Nearly exhausted. Write down what you still need, prefer narrow reads, and expect an automatic context reset."
        } else if percent >= 75 {
            "Getting tight. Avoid wide searches and whole-file reads; summarize your state before continuing."
        } else {
            "Enough room to continue normally."
        };
        Ok(format!(
            "Context window: {} tokens\nUsed: {} tokens ({}% of usable)\nReserved for the reply: {} tokens\nRemaining: {} tokens{}\n\n{}",
            usage.window,
            usage.used,
            percent,
            usage.reserve,
            remaining,
            crate::session::audio::report(),
            guidance
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_never_underflows() {
        let usage = ContextUsage {
            window: 1_000,
            used: 2_000,
            reserve: 100,
        };
        assert_eq!(usage.remaining(), 0);
        assert_eq!(usage.percent_used(), 100);
    }

    #[test]
    fn percent_is_relative_to_the_usable_window() {
        let usage = ContextUsage {
            window: 1_000,
            used: 250,
            reserve: 200,
        };
        // 250 of 800 usable tokens.
        assert_eq!(usage.percent_used(), 31);
        assert_eq!(usage.remaining(), 550);
    }

    #[tokio::test]
    async fn tool_reports_the_recorded_snapshot() {
        set_context_usage(ContextUsage {
            window: 10_000,
            used: 8_500,
            reserve: 1_000,
        });
        let output = ContextRemainingTool::new()
            .call(&mut rig::tool::ToolContext::new(), ContextRemainingArgs {})
            .await
            .unwrap();
        assert!(output.contains("Remaining: 500 tokens"), "{output}");
        assert!(output.contains("Nearly exhausted"), "{output}");
        clear_context_usage();
    }

    #[tokio::test]
    async fn tool_says_so_when_nothing_is_recorded() {
        clear_context_usage();
        let output = ContextRemainingTool::new()
            .call(&mut rig::tool::ToolContext::new(), ContextRemainingArgs {})
            .await
            .unwrap();
        assert!(output.contains("No context usage"), "{output}");
    }
}
