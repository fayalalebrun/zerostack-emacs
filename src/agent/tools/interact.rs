//! Two tools about time and decisions: `sleep`, and `request_user_input`.
//!
//! The model's only way to ask a question today is to end its turn, which loses
//! the working plan and reads badly in the transcript. `request_user_input` asks
//! through the existing ask channel, so the turn pauses, the user answers, and
//! the answer comes back as a tool result.

use std::time::Duration;

use compact_str::CompactString;
use rig::tool::Tool;
use serde::Deserialize;

use crate::agent::tools::{AskSender, PermCheck, ToolError};
use crate::permission::ask::{AskRequest, UserDecision};

/// Longest single sleep. A model that wants to wait longer should say so rather
/// than block the session for minutes.
const MAX_SLEEP: Duration = Duration::from_secs(300);

/// How long a request of `seconds` actually waits, and whether it was capped.
///
/// Pure, so the clamp is testable without waiting three hundred seconds.
pub fn sleep_plan(seconds: u64) -> (Duration, bool) {
    let requested = Duration::from_secs(seconds);
    let waited = requested.min(MAX_SLEEP);
    (waited, waited < requested)
}

#[derive(Deserialize)]
pub struct SleepArgs {
    /// Seconds to sleep.
    pub seconds: u64,
    /// Why the wait is needed. Recorded in the tool output.
    pub reason: Option<String>,
}

pub struct SleepTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
}

impl SleepTool {
    pub fn new(permission: Option<PermCheck>, ask_tx: Option<AskSender>) -> Self {
        SleepTool { permission, ask_tx }
    }
}

impl Tool for SleepTool {
    const NAME: &'static str = "sleep";

    type Error = ToolError;
    crate::agent::tools::expose_tool_errors!();
    type Args = SleepArgs;
    type Output = String;

    fn description(&self) -> String {
        "Wait for a number of seconds, then continue. Use it to let a background job, a build, or a server reach a state instead of polling in a tight loop. Maximum 300 seconds."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "seconds": {
                    "type": "integer",
                    "description": "Seconds to wait. Clamped to 300."
                },
                "reason": {
                    "type": "string",
                    "description": "Why the wait is needed."
                }
            },
            "required": ["seconds"]
        })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: SleepArgs,
    ) -> Result<String, ToolError> {
        let requested = Duration::from_secs(args.seconds);
        let (waited, _capped) = sleep_plan(args.seconds);
        tokio::time::sleep(waited).await;
        let mut output = format!("waited {} s", waited.as_secs());
        if waited < requested {
            output.push_str(&format!(
                " (requested {} s, capped at {})",
                args.seconds,
                MAX_SLEEP.as_secs()
            ));
        }
        if let Some(reason) = args.reason.filter(|reason| !reason.trim().is_empty()) {
            output.push_str(&format!(": {reason}"));
        }
        Ok(output)
    }
}

#[derive(Deserialize)]
pub struct RequestUserInputArgs {
    /// The question. Be specific and self-contained.
    pub question: String,
    /// Optional choices to offer. The user may still answer in their own words.
    #[serde(default)]
    pub options: Vec<String>,
}

pub struct RequestUserInputTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
}

impl RequestUserInputTool {
    pub fn new(permission: Option<PermCheck>, ask_tx: Option<AskSender>) -> Self {
        RequestUserInputTool { permission, ask_tx }
    }
}

/// Map the user's decision to a tool result.
///
/// Only `Answer` carries content. `Deny` and the permission decisions mean the
/// question was cancelled, which the model must not read as an answer.
pub fn answer_from_decision(decision: UserDecision) -> Result<String, ToolError> {
    match decision {
        UserDecision::Answer(answer) if !answer.trim().is_empty() => Ok(answer),
        UserDecision::Answer(_) => Err(ToolError::Msg(
            "the user submitted an empty answer".to_string(),
        )),
        UserDecision::Deny => Err(ToolError::Msg(
            "the user cancelled the question without answering".to_string(),
        )),
        UserDecision::AllowOnce | UserDecision::AllowAlways(_) => Err(ToolError::Msg(
            "the question was answered with a permission decision".to_string(),
        )),
    }
}

impl Tool for RequestUserInputTool {
    const NAME: &'static str = "request_user_input";

    type Error = ToolError;
    crate::agent::tools::expose_tool_errors!();
    type Args = RequestUserInputArgs;
    type Output = String;

    fn description(&self) -> String {
        "Ask the user a question and wait for the answer, without ending the turn. Use it when a decision is genuinely the user's: which of two approaches, which file to change, whether to continue after a surprise. Ask one question at a time. Do not use it to ask permission for a tool call."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "description": "The question, stated so the user can answer without more context."
                },
                "options": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional choices to offer. The user can still answer in their own words."
                }
            },
            "required": ["question"]
        })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: RequestUserInputArgs,
    ) -> Result<String, ToolError> {
        let Some(tx) = &self.ask_tx else {
            return Err(ToolError::Msg(
                "no interactive user is available to answer".to_string(),
            ));
        };
        let mut prompt = args.question.trim().to_string();
        let options: Vec<String> = args
            .options
            .iter()
            .map(|option| option.trim().to_string())
            .filter(|option| !option.is_empty())
            .collect();
        if !options.is_empty() {
            prompt.push_str(" [options: ");
            prompt.push_str(&options.join(" | "));
            prompt.push(']');
        }
        let (reply, answer) = tokio::sync::oneshot::channel();
        tx.send(AskRequest {
            tool: CompactString::from("request_user_input"),
            input: prompt,
            reply,
        })
        .await
        .map_err(|_| ToolError::Msg("the user is no longer reachable".to_string()))?;
        let decision = answer
            .await
            .map_err(|_| ToolError::Msg("the question was dropped".to_string()))?;
        answer_from_decision(decision)
    }
}
