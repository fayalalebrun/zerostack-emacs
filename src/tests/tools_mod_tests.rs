use crate::agent::tools::{
    ToolError, WriteTodoList, is_skip_dir, set_active_session_id, truncate_live_tool_output,
};
use crate::session::{TOOL_RESULT_HEAD_CHARS, TOOL_RESULT_SAVE_THRESHOLD, TOOL_RESULT_TAIL_CHARS};
use rig::tool::Tool;

#[test]
fn authored_tool_errors_are_visible_to_the_model() {
    let tool = WriteTodoList::new(None, None);
    let error = Tool::map_error(&tool, ToolError::Msg("specific failure detail".to_string()));
    assert_eq!(error.model_feedback(), Some("specific failure detail"));
}

#[test]
fn skip_node_modules() {
    assert!(is_skip_dir("node_modules"));
}

#[test]
fn skip_target() {
    assert!(is_skip_dir("target"));
}

#[test]
fn skip_case_sensitive() {
    assert!(!is_skip_dir("Node_Modules"));
    assert!(!is_skip_dir("TARGET"));
}

#[test]
fn skip_other_dirs() {
    assert!(!is_skip_dir("src"));
    assert!(!is_skip_dir(""));
    assert!(!is_skip_dir("node_modules_extra"));
}

#[test]
fn live_tool_output_is_truncated_before_model_replay() {
    set_active_session_id(None);
    let output = format!(
        "{}{}{}",
        "H".repeat(TOOL_RESULT_HEAD_CHARS),
        "M".repeat(TOOL_RESULT_SAVE_THRESHOLD),
        "T".repeat(TOOL_RESULT_TAIL_CHARS)
    );

    let truncated = truncate_live_tool_output("grep", &output);

    assert!(truncated.len() < output.len());
    assert!(truncated.contains("tool output truncated for live model context"));
    assert!(truncated.contains("full output was not saved"));
    assert!(truncated.starts_with(&"H".repeat(TOOL_RESULT_HEAD_CHARS)));
    assert!(truncated.ends_with(&"T".repeat(TOOL_RESULT_TAIL_CHARS)));
}

#[test]
fn verbose_commands_preserve_diagnostics_and_exit_status() {
    let output = format!("setup failed\n{}\nExit code: 9", "界".repeat(5000));
    for tool in ["bash", "shell"] {
        let preview = truncate_live_tool_output(tool, &output);
        assert!(preview.starts_with("setup failed"));
        assert!(preview.ends_with("Exit code: 9"));
        assert!(preview.chars().count() < 4096);
    }
    assert_eq!(truncate_live_tool_output("grep", &output), output);
}
