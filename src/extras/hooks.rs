//! Command hooks: user-configured programs that observe or veto agent activity.
//!
//! A hook is a shell command bound to an event name. The command receives one
//! JSON object on stdin and may:
//!
//! - exit `0` to pass; its stdout is shown to the user as a notice,
//! - exit `2` to block; its stdout (or stderr) becomes the reason the model sees,
//! - exit with any other code to pass with a warning.
//!
//! Hooks are synchronous: the caller waits up to the rule's timeout. They are
//! meant for guards and logging, not for long running work.
//!
//! This module holds no global state that a test cannot avoid: [`Hooks::new`]
//! builds an instance, and [`install`] publishes one for the process.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The points at which a hook can run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookEvent {
    SessionStart,
    SessionEnd,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    PreCompact,
    PostCompact,
    Stop,
}

impl HookEvent {
    pub const ALL: [HookEvent; 8] = [
        HookEvent::SessionStart,
        HookEvent::SessionEnd,
        HookEvent::UserPromptSubmit,
        HookEvent::PreToolUse,
        HookEvent::PostToolUse,
        HookEvent::PreCompact,
        HookEvent::PostCompact,
        HookEvent::Stop,
    ];

    /// The name used in configuration.
    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::SessionStart => "session_start",
            HookEvent::SessionEnd => "session_end",
            HookEvent::UserPromptSubmit => "user_prompt_submit",
            HookEvent::PreToolUse => "pre_tool_use",
            HookEvent::PostToolUse => "post_tool_use",
            HookEvent::PreCompact => "pre_compact",
            HookEvent::PostCompact => "post_compact",
            HookEvent::Stop => "stop",
        }
    }

    /// Parse a configured name. `None` means the name is not an event.
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase().replace('-', "_");
        HookEvent::ALL
            .into_iter()
            .find(|event| event.as_str() == name)
    }

    /// Whether the event identifies a single tool call, and so honours `matcher`.
    pub fn is_tool_event(self) -> bool {
        matches!(self, HookEvent::PreToolUse | HookEvent::PostToolUse)
    }
}

/// One configured hook.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct HookConfig {
    /// Event name. See [`HookEvent::as_str`].
    pub event: String,
    /// Tool name filter for tool events. `None` matches every tool. `*` is a
    /// wildcard, so `task*` matches `task` and `task_output`.
    #[serde(default)]
    pub matcher: Option<String>,
    /// Shell command, run with `bash -lc`.
    pub command: String,
    /// Kill the hook after this many milliseconds. Defaults to 10000.
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

/// Remove terminal escape sequences from hook output.
///
/// `bash -lc` sources the user's profile, which may print a window title or
/// colour codes. Those bytes must not reach the model or the notices.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        match chars.peek() {
            Some(']') => {
                chars.next();
                let mut previous_escape = false;
                for next in chars.by_ref() {
                    if next == '\u{7}' || (previous_escape && next == '\\') {
                        break;
                    }
                    previous_escape = next == '\u{1b}';
                }
            }
            Some('[') => {
                chars.next();
                for next in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

fn default_timeout_ms() -> u64 {
    10_000
}

struct Rule {
    event: HookEvent,
    matcher: Option<String>,
    command: String,
    timeout: Duration,
}

/// The result of running every hook bound to one event.
#[derive(Clone, Debug, Default)]
pub struct HookOutcome {
    /// Set when a hook refused the action. The text is the reason to report.
    pub blocked: Option<String>,
    /// Notices from hooks that passed.
    pub notes: Vec<String>,
}

impl HookOutcome {
    pub fn is_blocked(&self) -> bool {
        self.blocked.is_some()
    }
}

/// A set of hooks, ready to dispatch.
pub struct Hooks {
    rules: Vec<Rule>,
}

impl Hooks {
    /// Build from configuration, dropping rules with unknown events or empty
    /// commands. A dropped rule is not an error: a typo should not stop a
    /// session from starting.
    pub fn new(configs: &[HookConfig]) -> Self {
        let mut rules = Vec::new();
        for config in configs {
            let Some(event) = HookEvent::parse(&config.event) else {
                continue;
            };
            let command = config.command.trim().to_string();
            if command.is_empty() {
                continue;
            }
            rules.push(Rule {
                event,
                matcher: config.matcher.clone().filter(|m| !m.trim().is_empty()),
                command,
                timeout: Duration::from_millis(config.timeout_ms.max(100)),
            });
        }
        Hooks { rules }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Run every hook bound to `event` for `target` (a tool name for tool
    /// events, unused otherwise). Stops at the first hook that blocks.
    pub fn dispatch(&self, event: HookEvent, target: Option<&str>, payload: &str) -> HookOutcome {
        let mut outcome = HookOutcome::default();
        for rule in self.rules.iter().filter(|rule| rule.event == event) {
            if !matcher_allows(rule.matcher.as_deref(), target) {
                continue;
            }
            let input = serde_json::json!({
                "event": event.as_str(),
                "tool": target,
                "payload": payload,
            })
            .to_string();
            let result = execute(&rule.command, &input, rule.timeout);
            if result.timed_out {
                outcome.notes.push(format!(
                    "hook `{}` timed out after {} ms",
                    rule.command,
                    rule.timeout.as_millis()
                ));
                continue;
            }
            if result.exit == Some(2) {
                let reason = if result.stdout.trim().is_empty() {
                    result.stderr.trim().to_string()
                } else {
                    result.stdout.trim().to_string()
                };
                outcome.blocked = Some(if reason.is_empty() {
                    format!("blocked by hook `{}`", rule.command)
                } else {
                    reason
                });
                return outcome;
            }
            if !result.stdout.trim().is_empty() {
                outcome.notes.push(result.stdout.trim().to_string());
            } else if result.exit != Some(0) && !result.stderr.trim().is_empty() {
                outcome.notes.push(format!(
                    "hook `{}` exited {}: {}",
                    rule.command,
                    result.exit.unwrap_or(-1),
                    result.stderr.trim()
                ));
            }
        }
        outcome
    }
}

/// `None` allows every target. Otherwise `*` is a wildcard over the whole name,
/// and matching is case sensitive.
fn matcher_allows(matcher: Option<&str>, target: Option<&str>) -> bool {
    let Some(matcher) = matcher else {
        return true;
    };
    let target = target.unwrap_or("");
    if !matcher.contains('*') {
        return matcher == target;
    }
    let parts: Vec<&str> = matcher.split('*').collect();
    let mut rest = target;
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        let Some(found) = rest.find(part) else {
            return false;
        };
        if index == 0 && !matcher.starts_with('*') && found != 0 {
            return false;
        }
        rest = &rest[found + part.len()..];
    }
    if !matcher.ends_with('*') {
        return target.ends_with(parts.last().copied().unwrap_or(""));
    }
    true
}

struct ExecResult {
    exit: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// Run one hook command, feeding it `input` on stdin.
fn execute(command: &str, input: &str, timeout: Duration) -> ExecResult {
    let mut child = match Command::new("bash")
        .arg("-lc")
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            return ExecResult {
                exit: None,
                stdout: String::new(),
                stderr: error.to_string(),
                timed_out: false,
            };
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_string();
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }

    let read_stream = |mut stream: Box<dyn Read + Send>,
                       sink: std::sync::Arc<std::sync::Mutex<String>>| {
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = stream.read_to_end(&mut buffer);
            if let Ok(mut sink) = sink.lock() {
                sink.push_str(&String::from_utf8_lossy(&buffer));
            }
        })
    };
    let stdout = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let stderr = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let stdout_reader = child
        .stdout
        .take()
        .map(|stream| read_stream(Box::new(stream), stdout.clone()));
    let stderr_reader = child
        .stderr
        .take()
        .map(|stream| read_stream(Box::new(stream), stderr.clone()));

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break None,
        }
    };

    if let Some(reader) = stdout_reader {
        let _ = reader.join();
    }
    if let Some(reader) = stderr_reader {
        let _ = reader.join();
    }

    let stdout = strip_ansi(&stdout.lock().map(|text| text.clone()).unwrap_or_default());
    let stderr = strip_ansi(&stderr.lock().map(|text| text.clone()).unwrap_or_default());
    ExecResult {
        exit,
        stdout,
        stderr,
        timed_out,
    }
}

static INSTALLED: OnceLock<Hooks> = OnceLock::new();

/// Publish the configured hooks for the whole process.
///
/// The first call wins: a later caller cannot replace the rules mid-session.
pub fn install(configs: Vec<HookConfig>) {
    let hooks = Hooks::new(&configs);
    if hooks.is_empty() {
        return;
    }
    let _ = INSTALLED.set(hooks);
}

/// Whether any hook is configured for this process.
pub fn enabled() -> bool {
    INSTALLED.get().is_some()
}

/// Run the configured hooks for `event`.
pub fn run(event: HookEvent, target: Option<&str>, payload: &str) -> HookOutcome {
    match INSTALLED.get() {
        Some(hooks) => hooks.dispatch(event, target, payload),
        None => HookOutcome::default(),
    }
}

/// Run the configured hooks for `event`, ignoring the outcome. For call sites
/// that only report.
pub fn run_notes(event: HookEvent, target: Option<&str>, payload: &str) -> Vec<String> {
    run(event, target, payload).notes
}
