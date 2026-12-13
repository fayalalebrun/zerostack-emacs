//! The persistent shell keeps state between calls, and fails safely when it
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
