//! Compaction must preserve state that only the transcript implied.
//!
//! The todo list is a process-global, so these tests serialize through a lock
//! to keep one test's list out of another's assertions.

use crate::agent::tools::goal::GoalState;
use crate::agent::tools::todo::{TODO_LIST, TodoItem};
use crate::session::{MessageRole, Session};

static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn clear_todos() {
    TODO_LIST.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn push_todo(content: &str, status: &str, priority: &str) {
    TODO_LIST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(TodoItem {
            content: content.to_string(),
            status: status.into(),
            priority: priority.into(),
        });
}

fn session_with_goal() -> Session {
    let mut session = Session::new("openai", "gpt-5.1", 128_000);
    session.goal = Some(GoalState {
        content: "Ship the harness upgrade".to_string(),
        status: "in_progress".into(),
        priority: "high".into(),
        evidence: None,
        evaluator_status: None,
        evaluator_summary: None,
    });
    session
}

#[test]
fn state_block_carries_goal_and_todos() {
    let _guard = lock();
    clear_todos();
    push_todo("port world state", "completed", "high");
    push_todo("port hooks", "in_progress", "medium");

    let session = session_with_goal();
    let block = session.compaction_state_block(0, 0);
    assert!(block.contains("## Active goal"), "{block}");
    assert!(block.contains("Ship the harness upgrade"), "{block}");
    assert!(block.contains("- [x] port world state"), "{block}");
    assert!(block.contains("- [>] port hooks"), "{block}");
    clear_todos();
}

#[test]
fn state_block_keeps_the_most_recent_tool_outputs_only() {
    let _guard = lock();
    clear_todos();
    let mut session = Session::new("openai", "gpt-5.1", 128_000);
    for index in 0..5 {
        session.add_tool_result_structured(
            "bash",
            &format!("output-{index}"),
            &format!("call-{index}"),
            None,
        );
    }
    let block = session.compaction_state_block(2, 4_000);
    assert!(block.contains("output-4"), "{block}");
    assert!(block.contains("output-3"), "{block}");
    assert!(!block.contains("output-0"), "{block}");
}

#[test]
fn state_block_is_empty_without_state() {
    let _guard = lock();
    clear_todos();
    let session = Session::new("openai", "gpt-5.1", 128_000);
    assert_eq!(session.compaction_state_block(6, 12_000), "");
}

#[test]
fn state_block_bounds_tool_output_bytes() {
    let _guard = lock();
    clear_todos();
    let mut session = Session::new("openai", "gpt-5.1", 128_000);
    session.add_tool_result_structured("bash", &"x".repeat(10_000), "call-1", None);
    let block = session.compaction_state_block(1, 400);
    assert!(block.len() < 1_000, "len={}", block.len());
}

#[test]
fn state_carried_in_the_summary_survives_compaction() {
    let _guard = lock();
    clear_todos();
    let mut session = session_with_goal();
    session.add_message(MessageRole::User, "first turn");
    session.add_message(MessageRole::Assistant, "first answer");
    let state = session.compaction_state_block(0, 0);
    assert!(!state.is_empty());
    session.compress(format!("summary\n\n{state}"), 2, 100);
    let (summary, _) = session.compacted_context();
    let summary = summary.expect("summary survives compaction");
    assert!(summary.contains("Ship the harness upgrade"), "{summary}");
    clear_todos();
}
