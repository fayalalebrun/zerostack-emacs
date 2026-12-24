//! A shell that survives between tool calls.
//!
//! `bash` starts a process per call, so `cd`, `export`, `source`, background
//! jobs, and REPL state are all lost between calls. This tool keeps one shell
//! alive for the session and writes commands into it.
//!
//! The shell runs inside the sandbox wrapper: the sandboxed process is
//! `bash -c "exec bash 2>&1"`, so the long-lived shell inherits the sandbox
//! rather than escaping it. Permission checks stay per logical command.
//!
//! Output is framed with a per-shell nonce and a per-call counter. A command
//! that prints the nonce can still confuse the reader, so the nonce is random
//! per shell and never shown to the model.

use rig::tool::Tool;
use serde::Deserialize;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;

use crate::agent::tools::bash::request_live_tool_output;
use crate::agent::tools::{AskSender, PermCheck, ToolError, check_perm, truncate_live_tool_output};
use crate::sandbox::Sandbox;

/// Default ceiling for one command.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// Upper bound the model may request.
const MAX_TIMEOUT: Duration = Duration::from_secs(900);

#[derive(Deserialize)]
pub struct ShellArgs {
    #[serde(default, rename = "__zerostack_call_id")]
    pub(crate) call_id: Option<String>,
    /// Command to run in the persistent shell.
    pub command: String,
    /// Seconds to wait for the command to finish. Defaults to 120.
    pub timeout_s: Option<u64>,
    /// Throw away the current shell and start a clean one before running.
    pub reset: Option<bool>,
}

/// Per-shell marker, unique enough that a command would have to print it on
/// purpose.
fn nonce() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    format!("zs-{:x}-{:x}", std::process::id(), nanos)
}

/// Appends each command output line to a file while the command runs, so a
/// client can tail it. Write failures never fail the command.
struct LiveOutput(std::fs::File);

impl LiveOutput {
    fn open(path: &Path) -> Option<Self> {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()
            .map(Self)
    }

    fn line(&mut self, line: &str) {
        use std::io::Write;
        let _ = self.0.write_all(line.as_bytes());
        let _ = self.0.write_all(b"\n");
        let _ = self.0.flush();
    }
}

struct PersistentShell {
    child: Child,
    group: Option<u32>,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    nonce: String,
    next_id: u64,
}

impl Drop for PersistentShell {
    fn drop(&mut self) {
        // Child::kill_on_drop only stops bash. Its jobs share the private
        // process group created by Sandbox, even if bash already exited.
        if let Some(group) = self.group {
            crate::sandbox::kill_process_group(group);
        }
    }
}

impl PersistentShell {
    async fn spawn(sandbox: &Sandbox) -> std::io::Result<Self> {
        // `wrap_command` builds `shell -c <command>` inside the sandbox. Here the
        // wrapped command replaces itself with a long-lived shell, so the sandbox
        // applies to the shell rather than to each command. stderr is merged so
        // the reader needs one stream.
        let mut command = sandbox.wrap_command("exec bash 2>&1");
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("shell has no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("shell has no stdout"))?;
        Ok(PersistentShell {
            group: child.id(),
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            nonce: nonce(),
            next_id: 0,
        })
    }

    /// Run one command and read until its marker. Returns the output and the
    /// command's exit status.
    async fn exec(
        &mut self,
        command: &str,
        timeout: Duration,
        mut live: Option<LiveOutput>,
    ) -> Result<(String, i32), String> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        // The status is captured right after the command, then printed with the
        // nonce so the reader knows where the output ended.
        let framed = format!("{}\nprintf '\\n{}:{}:%d\\n' $?\n", command, self.nonce, id);
        self.stdin
            .write_all(framed.as_bytes())
            .await
            .map_err(|error| format!("failed to write to shell: {error}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|error| format!("failed to write to shell: {error}"))?;

        let marker = format!("{}:{}:", self.nonce, id);
        let deadline = Instant::now() + timeout;
        let mut output = String::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(timeout_message(timeout));
            }
            let line = match tokio::time::timeout(remaining, self.lines.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => {
                    return Err(
                        "the shell exited; a new shell will start on the next call".to_string()
                    );
                }
                Ok(Err(error)) => return Err(format!("failed to read shell output: {error}")),
                Err(_) => return Err(timeout_message(timeout)),
            };
            if let Some(status) = line.strip_prefix(&marker) {
                let status = status.trim().parse::<i32>().unwrap_or(-1);
                return Ok((output, status));
            }
            if let Some(live) = live.as_mut() {
                live.line(&line);
            }
            output.push_str(&line);
            output.push('\n');
        }
    }

    async fn kill(mut self) {
        let _ = self.stdin.write_all(b"exit\n").await;
        let _ = self.stdin.flush().await;
        // Give the shell a moment to leave, then make sure it is gone.
        if tokio::time::timeout(Duration::from_millis(300), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
    }
}

fn timeout_message(timeout: Duration) -> String {
    format!(
        "command timed out after {} s; the shell was reset",
        timeout.as_secs()
    )
}

#[derive(Default)]
pub(crate) struct ShellState {
    shell: Option<PersistentShell>,
    stale_reason: Option<String>,
}

// Interactive agents are rebuilt every turn. Share only the shell state with
// the next turn in this chat, never permissions or another buffer's shell.
pub(crate) type SharedShell = std::sync::Arc<Mutex<ShellState>>;
tokio::task_local! { pub(crate) static CHAT_SHELL: SharedShell; }

#[derive(Clone)]
pub struct ShellTool {
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub sandbox: Sandbox,
    state: SharedShell,
}

impl ShellTool {
    pub fn new(permission: Option<PermCheck>, ask_tx: Option<AskSender>, sandbox: Sandbox) -> Self {
        ShellTool {
            permission,
            ask_tx,
            sandbox,
            state: CHAT_SHELL.try_with(Clone::clone).unwrap_or_default(),
        }
    }

    /// Run one command in the session shell, starting or resetting it as needed.
    ///
    /// `live` is the file a client tails to see output before the command ends.
    async fn run(
        &self,
        command: &str,
        timeout: Duration,
        reset: bool,
        live: Option<&Path>,
    ) -> Result<String, ToolError> {
        let mut state = self.state.lock().await;
        if reset {
            if let Some(shell) = state.shell.take() {
                shell.kill().await;
            }
            state.stale_reason = None;
        }
        // Own the shell while awaiting output. Cancelling this call must drop
        // the whole process group, not leave a busy shell for the next turn.
        let mut shell = match state.shell.take() {
            Some(shell) => shell,
            None => PersistentShell::spawn(&self.sandbox)
                .await
                .map_err(|error| ToolError::Msg(format!("failed to start shell: {error}")))?,
        };
        let mut prefix = String::new();
        if let Some(reason) = state.stale_reason.take() {
            prefix.push_str(&format!("[previous command] {reason}\n"));
        }
        match shell
            .exec(command, timeout, live.and_then(LiveOutput::open))
            .await
        {
            Ok((output, status)) => {
                state.shell = Some(shell);
                prefix.push_str(&output);
                if status != 0 {
                    prefix.push_str(&format!("\n[exit status: {status}]"));
                }
                Ok(prefix)
            }
            Err(error) => {
                // A timeout or a dead shell leaves the process in an unknown
                // state, so drop it: the next call starts clean and says why.
                shell.kill().await;
                state.stale_reason = Some(error.clone());
                Err(ToolError::Msg(error))
            }
        }
    }
}

impl Tool for ShellTool {
    const NAME: &'static str = "shell";

    type Error = ToolError;
    crate::agent::tools::expose_tool_errors!();
    type Args = ShellArgs;
    type Output = String;

    fn description(&self) -> String {
        "Run a command in a shell that stays alive between calls. Use this instead of bash when state matters: cd, export, source a virtualenv, start a background server, or drive a REPL. The working directory, environment variables, and background jobs persist until reset. Pass reset: true to start a clean shell."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Command to run in the persistent shell."
                },
                "timeout_s": {
                    "type": "integer",
                    "description": "Seconds to wait before the shell is reset. Default 120, maximum 900."
                },
                "reset": {
                    "type": "boolean",
                    "description": "Start a clean shell before running this command."
                }
            },
            "required": ["command"]
        })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: ShellArgs,
    ) -> Result<String, ToolError> {
        for cmd in crate::agent::tools::bash::split_bash_commands(&args.command) {
            check_perm(&self.permission, &self.ask_tx, "shell", &cmd).await?;
        }
        let timeout = args
            .timeout_s
            .map(|seconds| Duration::from_secs(seconds.max(1)))
            .unwrap_or(DEFAULT_TIMEOUT)
            .min(MAX_TIMEOUT);
        let live =
            request_live_tool_output(Self::NAME, args.call_id.as_deref(), &args.command).await;
        let output = self
            .run(
                &args.command,
                timeout,
                args.reset.unwrap_or(false),
                live.as_deref(),
            )
            .await?;
        Ok(truncate_live_tool_output("shell", &output))
    }
}

impl ShellTool {
    /// Run one command with production settings. Tests use this instead of
    /// going through the tool protocol.
    #[cfg(test)]
    pub(crate) async fn run_for_test(
        &self,
        command: &str,
        timeout: Duration,
        reset: bool,
    ) -> Result<String, ToolError> {
        self.run(command, timeout, reset, None).await
    }
}
