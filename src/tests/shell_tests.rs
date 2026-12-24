//! The persistent shell keeps state between calls, fails safely when it
//! cannot.

use std::time::Duration;

use crate::agent::tools::ShellTool;
use crate::sandbox::Sandbox;

fn tool() -> ShellTool {
    // Sandbox disabled: these tests exercise the shell session, not bwrap.
    ShellTool::new(None, None, Sandbox::new(false, "bwrap"))
}

fn reason(result: Result<String, crate::agent::tools::ToolError>) -> Result<String, String> {
    result.map_err(|error| format!("{error:?}"))
}

#[tokio::test]
async fn the_working_directory_survives_between_calls() {
    let tool = tool();
    let first = reason(
        tool.run_for_test("cd /tmp && pwd", Duration::from_secs(20), false)
            .await,
    )
    .expect("first command runs");
    assert!(first.contains("/tmp"), "{first}");

    let second = reason(
        tool.run_for_test("pwd", Duration::from_secs(20), false)
            .await,
    )
    .expect("second command runs");
    assert!(
        second.contains("/tmp"),
        "cwd must persist across calls: {second}"
    );
}

#[tokio::test]
async fn exported_variables_survive_between_calls() {
    let tool = tool();
    reason(
        tool.run_for_test(
            "export ZS_TEST_VALUE=persisted",
            Duration::from_secs(20),
            false,
        )
        .await,
    )
    .expect("export runs");
    let output = reason(
        tool.run_for_test(
            "printf '%s' \"$ZS_TEST_VALUE\"",
            Duration::from_secs(20),
            false,
        )
        .await,
    )
    .expect("read runs");
    assert!(output.contains("persisted"), "{output}");
}

#[tokio::test]
async fn background_jobs_survive_followups_but_not_their_chat() {
    use crate::agent::tools::shell::{CHAT_SHELL, SharedShell};

    let chat = SharedShell::default();
    let marker = std::env::temp_dir().join(format!("zs-shell-{}", uuid::Uuid::new_v4()));
    let command = format!(
        "(sleep 1; echo leaked > '{}') & export ZS_CHAT_JOB=$!",
        marker.display()
    );
    let timeout = Duration::from_secs(5);
    // Each new prompt builds a fresh agent and tool, even in the same chat.
    let first = CHAT_SHELL.sync_scope(chat.clone(), tool);
    first.run_for_test(&command, timeout, false).await.unwrap();
    drop(first);
    let followup = CHAT_SHELL.sync_scope(chat.clone(), tool);
    let status = followup
        .run_for_test("kill -0 \"$ZS_CHAT_JOB\" && echo alive", timeout, false)
        .await
        .unwrap();
    assert!(status.contains("alive"), "{status}");
    drop(followup);
    let other = CHAT_SHELL.sync_scope(SharedShell::default(), tool);
    let isolated = other
        .run_for_test("echo ${ZS_CHAT_JOB:-isolated}", timeout, false)
        .await
        .unwrap();
    assert!(isolated.contains("isolated"), "{isolated}");
    drop(chat);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(!marker.exists(), "chat left a background job running");
}

#[tokio::test]
async fn cancelling_a_running_shell_call_stops_descendants_and_allows_a_clean_followup() {
    let tool = tool();
    let marker = std::env::temp_dir().join(format!("zs-shell-{}", uuid::Uuid::new_v4()));
    let command = format!(
        "(sleep 1; echo leaked >> '{0}') & echo started > '{0}'; wait",
        marker.display()
    );
    let call = tokio::spawn({
        let tool = tool.clone();
        async move {
            tool.run_for_test(&command, Duration::from_secs(5), false)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    let next = tool
        .run_for_test("echo fresh", Duration::from_secs(5), false)
        .await
        .unwrap();
    assert!(next.contains("fresh"), "{next}");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let contents = std::fs::read_to_string(&marker).unwrap();
    let _ = std::fs::remove_file(marker);
    assert_eq!(contents, "started\n");
}
#[tokio::test]
async fn output_is_captured_per_call() {
    let tool = tool();
    let first = reason(
        tool.run_for_test("echo first-call-marker", Duration::from_secs(20), false)
            .await,
    )
    .expect("first runs");
    assert!(first.contains("first-call-marker"), "{first}");

    let second = reason(
        tool.run_for_test("echo second-call-marker", Duration::from_secs(20), false)
            .await,
    )
    .expect("second runs");
    assert!(second.contains("second-call-marker"), "{second}");
    assert!(
        !second.contains("first-call-marker"),
        "output must not repeat: {second}"
    );
}

#[tokio::test]
async fn a_failing_command_reports_its_status_without_killing_the_shell() {
    let tool = tool();
    let output = reason(
        tool.run_for_test("false", Duration::from_secs(20), false)
            .await,
    )
    .expect("a non-zero status is not a tool error");
    assert!(output.contains("exit status: 1"), "{output}");

    let output = reason(
        tool.run_for_test("echo still-alive", Duration::from_secs(20), false)
            .await,
    )
    .expect("shell survives");
    assert!(output.contains("still-alive"), "{output}");
}

#[tokio::test]
async fn stderr_is_captured_with_stdout() {
    let tool = tool();
    let output = reason(
        tool.run_for_test("echo to-stderr >&2", Duration::from_secs(20), false)
            .await,
    )
    .expect("command runs");
    assert!(output.contains("to-stderr"), "{output}");
}

#[tokio::test]
async fn reset_starts_a_clean_shell() {
    let tool = tool();
    let baseline = reason(
        tool.run_for_test("pwd", Duration::from_secs(20), false)
            .await,
    )
    .expect("baseline runs");
    reason(
        tool.run_for_test("cd /tmp", Duration::from_secs(20), false)
            .await,
    )
    .expect("cd runs");
    let after = reason(
        tool.run_for_test("pwd", Duration::from_secs(20), true)
            .await,
    )
    .expect("reset command runs");
    let baseline = baseline.trim();
    assert!(
        after.contains(baseline),
        "reset must return to the starting directory: baseline {baseline}, got {after}"
    );
}

#[tokio::test]
async fn a_timeout_resets_the_shell_and_explains_itself() {
    let tool = tool();
    let error = tool
        .run_for_test("sleep 5", Duration::from_millis(300), false)
        .await
        .err()
        .map(|error| format!("{error:?}"))
        .expect("the command must time out");
    assert!(error.contains("timed out"), "{error}");

    let output = reason(
        tool.run_for_test("echo after-timeout", Duration::from_secs(20), false)
            .await,
    )
    .expect("a fresh shell starts");
    assert!(output.contains("after-timeout"), "{output}");
    assert!(output.contains("previous command"), "{output}");
}

#[tokio::test]
async fn a_shell_that_exits_is_replaced() {
    let tool = tool();
    let _ = tool
        .run_for_test("exit", Duration::from_secs(5), false)
        .await;
    let output = reason(
        tool.run_for_test("echo back-again", Duration::from_secs(20), false)
            .await,
    )
    .expect("a new shell starts after the old one exits");
    assert!(output.contains("back-again"), "{output}");
}

#[tokio::test]
async fn live_output_is_written_while_the_command_runs() {
    use crate::agent::tools::bash::{LiveToolOutputRequest, set_live_tool_output_sender};
    use rig::tool::Tool;

    // A temporary file the client hands back for the live tail.
    let dir = std::env::temp_dir().join(format!(
        "zerostack-shell-live-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("live.txt");

    let (tx, mut rx) = tokio::sync::mpsc::channel::<LiveToolOutputRequest>(8);
    set_live_tool_output_sender(Some(tx));
    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
    let mut seen_tx = Some(seen_tx);
    let responder_path = path.clone();
    let responder = tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            // Another test in this binary may call a tool at the same time. It
            // gets no file, so it keeps its buffered behaviour.
            if req.command.contains("live-output-marker") {
                if let Some(tx) = seen_tx.take() {
                    let _ = tx.send((req.tool, req.call_id.clone(), req.command.clone()));
                }
                let _ = req.reply.send(Some(responder_path.clone()));
            } else {
                let _ = req.reply.send(None);
            }
        }
    });

    let tool = tool();
    let call = tokio::spawn(async move {
        let args: crate::agent::tools::ShellArgs = serde_json::from_value(serde_json::json!({
            "__zerostack_call_id": "call-1",
            "command": "echo live-output-marker; sleep 0.3; echo live-output-tail",
        }))
        .unwrap();
        tool.call(&mut rig::tool::ToolContext::new(), args).await
    });

    // The marker must become visible before the command ends.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let partial = std::fs::read_to_string(&path).unwrap_or_default();
        if partial.contains("live-output-marker") {
            assert!(
                !partial.contains("live-output-tail"),
                "the whole command finished before the tail was read: {partial}"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "live output never appeared while the command ran"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (name, call_id, command) = seen_rx.await.expect("the shell asked for live output");
    assert_eq!(name, "shell");
    assert_eq!(call_id, "call-1");
    assert!(command.contains("live-output-marker"), "{command}");

    let result = call.await.unwrap().expect("the command runs");
    assert!(result.contains("live-output-marker"), "{result}");
    assert!(result.contains("live-output-tail"), "{result}");

    let tail = std::fs::read_to_string(&path).unwrap();
    assert!(tail.contains("live-output-marker"), "{tail}");
    assert!(tail.contains("live-output-tail"), "{tail}");

    set_live_tool_output_sender(None);
    responder.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
