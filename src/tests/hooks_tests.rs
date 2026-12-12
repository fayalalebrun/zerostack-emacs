//! Command hooks: matching, blocking, timeouts, and the payload contract.

use crate::extras::hooks::{HookConfig, HookEvent, Hooks};

fn rule(event: HookEvent, matcher: Option<&str>, command: &str, timeout_ms: u64) -> HookConfig {
    HookConfig {
        event: event.as_str().to_string(),
        matcher: matcher.map(|m| m.to_string()),
        command: command.to_string(),
        timeout_ms,
    }
}

fn scratch(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("zerostack-hooks-{name}-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

#[test]
fn every_event_name_round_trips() {
    for event in HookEvent::ALL {
        assert_eq!(HookEvent::parse(event.as_str()), Some(event));
        assert_eq!(
            HookEvent::parse(&event.as_str().replace('_', "-")),
            Some(event),
            "hyphenated names must parse"
        );
    }
    assert_eq!(
        HookEvent::parse("  PRE_TOOL_USE "),
        Some(HookEvent::PreToolUse)
    );
    assert_eq!(HookEvent::parse("pre_tool_use_"), None);
    assert_eq!(HookEvent::parse(""), None);
}

#[test]
fn only_tool_events_are_tool_events() {
    assert!(HookEvent::PreToolUse.is_tool_event());
    assert!(HookEvent::PostToolUse.is_tool_event());
    for event in HookEvent::ALL {
        if event != HookEvent::PreToolUse && event != HookEvent::PostToolUse {
            assert!(!event.is_tool_event(), "{}", event.as_str());
        }
    }
}

#[test]
fn unknown_events_and_empty_commands_are_dropped() {
    let hooks = Hooks::new(&[
        HookConfig {
            event: "not_an_event".to_string(),
            matcher: None,
            command: "true".to_string(),
            timeout_ms: 1000,
        },
        rule(HookEvent::PreToolUse, None, "   ", 1000),
        rule(HookEvent::PreToolUse, None, "true", 1000),
    ]);
    assert_eq!(hooks.len(), 1);
    assert!(!hooks.is_empty());
}

#[test]
fn matchers_select_the_tool() {
    let hooks = Hooks::new(&[
        rule(HookEvent::PreToolUse, Some("bash"), "true", 1000),
        rule(HookEvent::PreToolUse, Some("task*"), "true", 1000),
        rule(HookEvent::PreToolUse, Some("*use*"), "true", 1000),
        rule(HookEvent::PreToolUse, None, "true", 1000),
    ]);
    // Every rule is silent, so dispatch must succeed without blocking.
    let outcome = hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "ls");
    assert!(!outcome.is_blocked());

    // A marker proves which rules actually ran.
    let marker = scratch("matcher");
    let command = format!("echo ran >> {}", marker.display());
    let hooks = Hooks::new(&[
        rule(HookEvent::PreToolUse, Some("bash"), &command, 1000),
        rule(HookEvent::PreToolUse, Some("task*"), &command, 1000),
        rule(HookEvent::PreToolUse, Some("*read*"), &command, 1000),
    ]);
    hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "ls");
    let body = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(body.lines().count(), 1, "{body}");

    let _ = std::fs::remove_file(&marker);
    hooks.dispatch(HookEvent::PreToolUse, Some("task_output"), "id");
    let body = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(body.lines().count(), 1, "{body}");

    let _ = std::fs::remove_file(&marker);
    hooks.dispatch(HookEvent::PreToolUse, Some("read_text"), "p");
    let body = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(body.lines().count(), 1, "{body}");
    let _ = std::fs::remove_file(&marker);
}

#[test]
fn exit_two_blocks_and_carries_the_reason() {
    let hooks = Hooks::new(&[rule(
        HookEvent::PreToolUse,
        Some("bash"),
        "echo 'no rm -rf here'; exit 2",
        2000,
    )]);
    let outcome = hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "rm -rf /");
    assert_eq!(outcome.blocked.as_deref(), Some("no rm -rf here"));
}

#[test]
fn exit_zero_passes_and_reports_stdout() {
    let hooks = Hooks::new(&[rule(HookEvent::PreToolUse, None, "echo noted", 2000)]);
    let outcome = hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "ls");
    assert!(!outcome.is_blocked());
    assert_eq!(outcome.notes, vec!["noted".to_string()]);
}

#[test]
fn other_exit_codes_pass_with_a_warning() {
    let hooks = Hooks::new(&[rule(
        HookEvent::PreToolUse,
        None,
        "echo boom >&2; exit 3",
        2000,
    )]);
    let outcome = hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "ls");
    assert!(!outcome.is_blocked());
    assert_eq!(outcome.notes.len(), 1);
    assert!(outcome.notes[0].contains("boom"), "{:?}", outcome.notes);
}

#[test]
fn a_hanging_hook_is_killed_and_does_not_block() {
    let hooks = Hooks::new(&[rule(HookEvent::PreToolUse, None, "sleep 5", 150)]);
    let started = std::time::Instant::now();
    let outcome = hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "ls");
    assert!(!outcome.is_blocked());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "hook must be killed at its timeout"
    );
    assert!(
        outcome.notes.iter().any(|note| note.contains("timed out")),
        "{:?}",
        outcome.notes
    );
}

#[test]
fn rules_bound_to_another_event_do_not_run() {
    let marker = scratch("event");
    let command = format!("echo ran >> {}", marker.display());
    let hooks = Hooks::new(&[rule(HookEvent::PostToolUse, None, &command, 1000)]);
    hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "ls");
    assert!(!marker.exists(), "post_tool_use rule ran on pre_tool_use");
    hooks.dispatch(HookEvent::PostToolUse, Some("bash"), "ls");
    assert!(marker.exists());
    let _ = std::fs::remove_file(&marker);
}

#[test]
fn the_payload_reaches_the_hook() {
    let marker = scratch("payload");
    let command = format!("cat > {}", marker.display());
    let hooks = Hooks::new(&[rule(HookEvent::UserPromptSubmit, None, &command, 2000)]);
    hooks.dispatch(HookEvent::UserPromptSubmit, None, "please review the diff");
    let body = std::fs::read_to_string(&marker).unwrap_or_default();
    let value: serde_json::Value = serde_json::from_str(&body).expect("hook stdin is JSON");
    assert_eq!(value["event"], "user_prompt_submit");
    assert_eq!(value["payload"], "please review the diff");
    let _ = std::fs::remove_file(&marker);
}

#[test]
fn a_blocking_hook_stops_later_hooks_for_the_same_event() {
    let marker = scratch("shortcircuit");
    let command = format!("echo ran >> {}", marker.display());
    let hooks = Hooks::new(&[
        rule(HookEvent::PreToolUse, None, "echo stop; exit 2", 2000),
        rule(HookEvent::PreToolUse, None, &command, 2000),
    ]);
    let outcome = hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "ls");
    assert_eq!(outcome.blocked.as_deref(), Some("stop"));
    assert!(!marker.exists(), "a rule after the blocker must not run");
}

#[test]
fn no_hooks_configured_is_a_no_op() {
    let hooks = Hooks::new(&[]);
    assert!(hooks.is_empty());
    let outcome = hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "ls");
    assert!(!outcome.is_blocked());
    assert!(outcome.notes.is_empty());
}

#[test]
fn a_login_shell_title_sequence_does_not_reach_the_reason() {
    // The user's profile prints an OSC title before the hook runs; the reason
    // must be exactly what the hook wrote.
    let hooks = Hooks::new(&[rule(
        HookEvent::PreToolUse,
        None,
        "printf 'denied\\n'; exit 2",
        2000,
    )]);
    let outcome = hooks.dispatch(HookEvent::PreToolUse, Some("bash"), "rm -rf /");
    let reason = outcome.blocked.expect("blocked");
    assert_eq!(reason, "denied", "{reason:?}");
}
