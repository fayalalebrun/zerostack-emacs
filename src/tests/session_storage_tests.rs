use crate::session::Session;
use crate::session::storage::{
    archive_pre_compaction, delete_session, find_all_sessions, find_sessions_by_prefix,
    load_suffix, save_session, suffix_path,
};
use crate::session::{MessageRole, ProviderReasoning, ProviderReasoningContent};
use crate::session::{TOOL_RESULT_HEAD_CHARS, TOOL_RESULT_SAVE_THRESHOLD, TOOL_RESULT_TAIL_CHARS};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static STORAGE_LOCK: Mutex<()> = Mutex::new(());

struct TestEnv {
    dir: PathBuf,
    data_dir: String,
    original_data_dir: Option<PathBuf>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        crate::session::storage::set_test_data_dir(self.original_data_dir.take());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn setup_test_env() -> TestEnv {
    let lock = STORAGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("zs_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let data_dir = dir.to_str().unwrap().to_string();
    let original_data_dir = crate::session::storage::set_test_data_dir(Some(dir.clone()));
    std::fs::create_dir_all(format!("{}/sessions", data_dir)).unwrap();
    TestEnv {
        dir,
        data_dir,
        original_data_dir,
        _lock: lock,
    }
}

#[test]
fn test_data_dir_override_is_thread_local() {
    let current_dir = PathBuf::from("thread-local-current");
    let child_dir = PathBuf::from("thread-local-child");
    let original = crate::session::storage::set_test_data_dir(Some(current_dir.clone()));

    let observed = std::thread::spawn(move || {
        let original = crate::session::storage::set_test_data_dir(Some(child_dir.clone()));
        let observed = crate::session::storage::data_dir();
        crate::session::storage::set_test_data_dir(original);
        observed
    })
    .join()
    .unwrap();

    assert_eq!(observed, PathBuf::from("thread-local-child"));
    assert_eq!(crate::session::storage::data_dir(), current_dir);
    crate::session::storage::set_test_data_dir(original);
}

#[test]
fn archive_pre_compaction_preserves_complete_original_session() {
    let env = setup_test_env();
    let mut session = Session::new("openai", "gpt-4", 128000);
    session.add_message(MessageRole::User, "original prompt");
    session.add_provider_call(0, crate::event::TokenUsage::default(), 321);
    session.add_message(MessageRole::Assistant, "original answer");

    let path = archive_pre_compaction(&session).unwrap();
    session.compress("summary".to_string(), 1, 10);
    let archived: Session = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();

    assert!(path.starts_with(env.dir.join("sessions/compacted").join(&session.id)));
    assert_eq!(archived.messages[0].content, "original prompt");
    assert!(archived.compactions.is_empty());
    assert_eq!(archived.provider_calls[0].duration_ms, 321);
    assert_eq!(session.messages[0].content, "summary");
}

#[test]
fn save_and_find_session_by_prefix() {
    let env = setup_test_env();
    let mut s = Session::new("openai", "gpt-4", 128000);
    s.add_message(MessageRole::User, "hello");
    save_session(&s).unwrap();

    let found = find_sessions_by_prefix(&s.id[..8].to_string()).unwrap();
    assert_eq!(found.len(), 1, "id prefix: {}", &s.id[..8]);
    assert_eq!(found[0].id, s.id);
    assert_eq!(found[0].model.as_str(), "gpt-4");
    drop(env);
}

#[test]
fn find_sessions_by_prefix_no_match() {
    let env = setup_test_env();
    let found = find_sessions_by_prefix("nonexistent").unwrap();
    assert!(found.is_empty());
    drop(env);
}

#[test]
fn delete_session_removes_file_and_tool_outputs() {
    let env = setup_test_env();
    let s = Session::new("openai", "gpt-4", 128000);
    save_session(&s).unwrap();
    let output = crate::session::storage::save_tool_output(&s.id, "bash", "output").unwrap();

    delete_session(&s.id).unwrap();

    let found = find_sessions_by_prefix(&s.id[..8].to_string()).unwrap();
    assert!(found.is_empty());
    assert!(!output.exists());
    drop(env);
}

#[test]
fn delete_session_removes_copied_subagent_workspace() {
    let env = setup_test_env();
    let session = Session::new("openai", "gpt-4", 128000);
    save_session(&session).unwrap();
    let root = env.dir.join("subagents").join(session.id.as_str());
    std::fs::create_dir_all(root.join("workspace")).unwrap();
    std::fs::write(root.join("workspace/file.txt"), "content").unwrap();

    delete_session(&session.id).unwrap();

    assert!(!root.exists());
}

#[cfg(feature = "subagents")]
#[test]
fn delete_session_removes_subagent_git_worktree() {
    use std::process::Command;

    let env = setup_test_env();
    let repo = env.dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
    ] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(repo.join("tracked.txt"), "base\n").unwrap();
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["add", "."])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["commit", "-m", "base"])
            .status()
            .unwrap()
            .success()
    );

    let session = Session::new("openai", "gpt-4", 128000);
    save_session(&session).unwrap();
    let workspace = crate::extras::subagents::workspace::create(&repo, &session.id).unwrap();
    assert!(workspace.exists());

    delete_session(&session.id).unwrap();

    assert!(!workspace.exists());
    assert!(!env.dir.join("subagents").join(session.id.as_str()).exists());
    let listed = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&listed.stdout).contains(&workspace.to_string_lossy().to_string())
    );
}

#[test]
fn save_session_atomically_replaces_existing_file() {
    let env = setup_test_env();
    let mut session = Session::new("openai", "gpt-4", 128000);
    save_session(&session).unwrap();
    session.add_message(MessageRole::User, "new content");

    save_session(&session).unwrap();

    let path = env
        .dir
        .join("sessions")
        .join(format!("{}.json", session.id));
    let saved: Session = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(saved.messages[0].content, "new content");
    assert_eq!(
        std::fs::read_dir(env.dir.join("sessions")).unwrap().count(),
        1
    );
}

#[test]
fn save_session_cleans_up_temp_file_when_replace_fails() {
    let env = setup_test_env();
    let session = Session::new("openai", "gpt-4", 128000);
    let path = env
        .dir
        .join("sessions")
        .join(format!("{}.json", session.id));
    std::fs::create_dir(&path).unwrap();

    assert!(save_session(&session).is_err());

    let entries: Vec<_> = std::fs::read_dir(env.dir.join("sessions"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries, vec![path]);
}

#[test]
fn save_session_preserves_messages() {
    let env = setup_test_env();
    let mut s = Session::new("anthropic", "claude", 200000);
    s.add_message(MessageRole::User, "question");
    s.add_message(MessageRole::Assistant, "answer");
    save_session(&s).unwrap();

    let found = find_sessions_by_prefix(&s.id[..8].to_string()).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].messages.len(), 2);
    assert_eq!(found[0].messages[0].content, "question");
    assert_eq!(found[0].messages[1].content, "answer");
    drop(env);
}

#[test]
fn save_session_preserves_provider_reasoning() {
    let env = setup_test_env();
    let mut s = Session::new("openai-codex", "gpt-5.5", 400000);
    s.add_message_with_reasoning(
        MessageRole::Assistant,
        "answer",
        vec![ProviderReasoning {
            id: "rs_123".to_string(),
            content: vec![
                ProviderReasoningContent::Summary("summary".to_string()),
                ProviderReasoningContent::Encrypted("encrypted_blob".to_string()),
            ],
        }],
    );
    save_session(&s).unwrap();

    let found = find_sessions_by_prefix(&s.id[..8].to_string()).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].messages[0].provider_reasoning.len(), 1);
    assert_eq!(found[0].messages[0].provider_reasoning[0].id, "rs_123");
    assert_eq!(
        found[0].messages[0].provider_reasoning[0].content[1],
        ProviderReasoningContent::Encrypted("encrypted_blob".to_string())
    );
    drop(env);
}

#[test]
fn save_session_preserves_tool_messages() {
    let env = setup_test_env();
    let mut s = Session::new("anthropic", "claude", 200000);
    s.add_message(MessageRole::User, "question");
    s.add_tool_call("read", &serde_json::json!({ "path": "src/main.rs" }));
    s.add_tool_result("read", "file contents");
    s.messages[2].tool_result.as_mut().unwrap().display_path = Some("/tmp/read.patch".into());
    s.add_subagent_tool_call("task", &serde_json::json!({ "prompts": ["find x"] }));
    s.add_message(MessageRole::Assistant, "answer");
    save_session(&s).unwrap();

    let found = find_sessions_by_prefix(&s.id[..8].to_string()).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].messages.len(), 5);
    assert_eq!(found[0].messages[1].role, MessageRole::ToolCall);
    assert!(found[0].messages[1].content.contains("read"));
    let call = found[0].messages[1].tool_call.as_ref().unwrap();
    assert_eq!(call.name, "read");
    assert_eq!(call.arguments, serde_json::json!({ "path": "src/main.rs" }));
    assert_eq!(found[0].messages[2].role, MessageRole::ToolResult);
    assert_eq!(found[0].messages[2].content, "read:\nfile contents");
    let result = found[0].messages[2].tool_result.as_ref().unwrap();
    assert_eq!(result.name, "read");
    assert_eq!(result.id, call.id);
    assert_eq!(result.display_path.as_deref(), Some("/tmp/read.patch"));
    assert_eq!(found[0].messages[3].role, MessageRole::SubagentToolCall);
    drop(env);
}

#[test]
fn subagent_session_link_persists_parent_access() {
    let env = setup_test_env();
    let mut session = Session::new("anthropic", "claude", 200000);
    session.add_subagent_tool_call(
        "session",
        &serde_json::json!({
            "session_id": "12345678-1234-1234-1234-123456789abc",
            "workspace": "/tmp/subagent workspace"
        }),
    );
    save_session(&session).unwrap();

    let loaded = find_sessions_by_prefix(&session.id[..8].to_string()).unwrap();
    assert!(loaded[0].messages[0].content.contains("zerostack-session:"));
    assert!(
        loaded[0]
            .permission_allowlist
            .iter()
            .any(|entry| entry.tool == "edit" && entry.pattern == "/tmp/subagent workspace/**")
    );
    assert!(loaded[0].permission_allowlist.iter().any(|entry| {
        entry.tool == "read"
            && entry
                .pattern
                .ends_with("12345678-1234-1234-1234-123456789abc.json")
    }));
    drop(env);
}

#[test]
fn long_tool_result_is_saved_and_truncated_in_session() {
    let env = setup_test_env();
    let mut s = Session::new("anthropic", "claude", 200000);
    let head = "H".repeat(TOOL_RESULT_HEAD_CHARS);
    let omitted = "M"
        .repeat(TOOL_RESULT_SAVE_THRESHOLD - TOOL_RESULT_HEAD_CHARS - TOOL_RESULT_TAIL_CHARS + 1);
    let tail = "T".repeat(TOOL_RESULT_TAIL_CHARS);
    let output = format!("{head}{omitted}{tail}");

    let returned = s.add_tool_result("bash/unsafe", &output);

    let content = s.messages[0].content.as_str();
    assert_eq!(returned, content);
    assert!(content.starts_with(&format!("bash/unsafe:\n{head}")));
    assert!(content.ends_with(&tail));
    assert!(content.contains("[tool output truncated: 12001 characters; 2001 omitted]"));
    assert!(!content.contains(&"M".repeat(80)));

    let path_line = content
        .lines()
        .find(|line| line.starts_with("[full output saved to: "))
        .unwrap();
    assert!(path_line.contains("use the read tool on this path"));
    let path = path_line
        .trim_start_matches("[full output saved to: ")
        .split(';')
        .next()
        .unwrap();
    assert!(Path::new(path).starts_with(&env.dir));
    assert_eq!(std::fs::read_to_string(path).unwrap(), output);
    assert_eq!(
        s.messages[0]
            .tool_result
            .as_ref()
            .and_then(|result| result.output_path.as_deref()),
        Some(path)
    );

    save_session(&s).unwrap();
    let loaded = find_sessions_by_prefix(&s.id[..8]).unwrap();
    assert_eq!(
        loaded[0].messages[0]
            .tool_result
            .as_ref()
            .and_then(|result| result.output_path.as_deref()),
        Some(path)
    );
    drop(env);
}

#[test]
fn long_tool_result_save_failure_keeps_full_output() {
    let lock = STORAGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!("zs_data_file_{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    std::fs::write(&path, b"not a directory").unwrap();
    let original_data_dir = crate::session::storage::set_test_data_dir(Some(path.clone()));

    let mut s = Session::new("anthropic", "claude", 200000);
    let output = "x".repeat(TOOL_RESULT_SAVE_THRESHOLD + 1);
    s.add_tool_result("bash", &output);

    let content = s.messages[0].content.as_str();
    assert!(content.contains(&output));
    assert!(content.contains("failed to save long tool output separately"));
    crate::session::storage::set_test_data_dir(original_data_dir);
    let _ = std::fs::remove_file(path);
    drop(lock);
}

#[test]
fn find_all_sessions_returns_saved_sessions_newest_first() {
    let env = setup_test_env();
    let mut older = Session::new("openai", "gpt-4", 128000);
    older.updated_at = "2026-01-01T00:00:00Z".into();
    older.add_message(MessageRole::User, "older");
    older.updated_at = "2026-01-01T00:00:00Z".into();
    save_session(&older).unwrap();

    let mut newer = Session::new("anthropic", "claude", 200000);
    newer.updated_at = "2026-01-02T00:00:00Z".into();
    newer.add_message(MessageRole::User, "newer");
    newer.updated_at = "2026-01-02T00:00:00Z".into();
    save_session(&newer).unwrap();

    let found = find_all_sessions().unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].id, newer.id);
    assert_eq!(found[1].id, older.id);
    drop(env);
}

#[test]
fn save_session_preserves_cost_fields() {
    let env = setup_test_env();
    let mut s = Session::new("openai", "gpt-4", 128000);
    s.total_input_tokens = 100;
    s.total_output_tokens = 50;
    s.total_cost = 0.003;
    s.input_token_cost = 0.00001;
    s.output_token_cost = 0.00003;
    save_session(&s).unwrap();

    let found = find_sessions_by_prefix(&s.id[..8].to_string()).unwrap();
    assert_eq!(
        found.len(),
        1,
        "session id: {}, prefix: {}",
        s.id,
        &s.id[..8]
    );
    assert_eq!(found[0].total_input_tokens, 100);
    assert_eq!(found[0].total_output_tokens, 50);
    assert_eq!(found[0].total_cost, 0.003);
    drop(env);
}

#[test]
fn find_sessions_by_prefix_empty_for_nonexistent_dir() {
    let lock = STORAGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("zs_nodir_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let original_data_dir = crate::session::storage::set_test_data_dir(Some(dir.clone()));
    let found = find_sessions_by_prefix("anything").unwrap();
    assert!(found.is_empty());
    crate::session::storage::set_test_data_dir(original_data_dir);
    let _ = std::fs::remove_dir_all(&dir);
    drop(lock);
}

#[test]
fn save_session_creates_parent_dirs() {
    let env = setup_test_env();
    // Delete sessions dir to verify save_session recreates it
    let sessions_dir = std::path::PathBuf::from(&env.data_dir).join("sessions");
    std::fs::remove_dir_all(&sessions_dir).unwrap();
    let s = Session::new("openai", "gpt-4", 128000);
    save_session(&s).unwrap();
    let found = find_sessions_by_prefix(&s.id[..8].to_string()).unwrap();
    assert_eq!(found.len(), 1);
    drop(env);
}

#[test]
fn load_suffix_returns_none_when_file_missing() {
    let env = setup_test_env();
    let result = load_suffix();
    assert!(result.is_none());
    drop(env);
}

#[test]
fn load_suffix_returns_none_when_file_is_empty() {
    let env = setup_test_env();
    let path = suffix_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, "").unwrap();
    let result = load_suffix();
    assert!(result.is_none());
    drop(env);
}

#[test]
fn load_suffix_returns_none_when_file_is_whitespace_only() {
    let env = setup_test_env();
    let path = suffix_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, "   \n  \t  \n").unwrap();
    let result = load_suffix();
    assert!(result.is_none());
    drop(env);
}

#[test]
fn load_suffix_returns_content_when_file_has_text() {
    let env = setup_test_env();
    let path = suffix_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, "Always respond in haiku form.").unwrap();
    let result = load_suffix();
    assert_eq!(result.as_deref(), Some("Always respond in haiku form."));
    drop(env);
}

#[test]
fn suffix_path_is_inside_config_dir() {
    let env = setup_test_env();
    let config = crate::session::storage::config_path();
    let suffix = suffix_path();
    assert_eq!(suffix, config.join("SUFFIX.md"));
    drop(env);
}

#[test]
fn find_sessions_by_prefix_matches_names_as_well_as_ids() {
    let _env = setup_test_env();
    let mut named = Session::with_name("p", "m", 1000, "Refactor-Plan");
    named.add_message(MessageRole::User, "one");
    save_session(&named).unwrap();
    let mut plain = Session::new("p", "m", 1000);
    plain.add_message(MessageRole::User, "two");
    save_session(&plain).unwrap();

    // Case-insensitive name substring.
    let hits = find_sessions_by_prefix("refactor").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, named.id);
    // An ID prefix still matches by id.
    let by_id = find_sessions_by_prefix(&plain.id[..8]).unwrap();
    assert_eq!(by_id.len(), 1);
    assert_eq!(by_id[0].id, plain.id);
    // A selector matching both the id and the name yields one entry per session.
    let both = find_sessions_by_prefix(&named.id[..4]).unwrap();
    assert!(both.iter().filter(|s| s.id == named.id).count() <= 1);
}

#[test]
fn find_session_by_name_is_exact_and_case_insensitive() {
    let _env = setup_test_env();
    let mut letter = Session::with_name("p", "m", 1000, "Release Notes");
    letter.add_message(MessageRole::User, "hi");
    save_session(&letter).unwrap();
    let mut other = Session::with_name("p", "m", 1000, "Release Notes v2");
    other.add_message(MessageRole::User, "hi");
    save_session(&other).unwrap();

    let found = crate::session::storage::find_session_by_name("release notes")
        .unwrap()
        .expect("exact name match");
    assert_eq!(found.id, letter.id);
    assert!(
        crate::session::storage::find_session_by_name("release")
            .unwrap()
            .is_none(),
        "a partial name must not match"
    );
}

#[test]
fn session_name_round_trips_through_storage() {
    let _env = setup_test_env();
    let mut session = Session::with_name("p", "m", 1000, "Benchmark run");
    session.add_message(MessageRole::User, "go");
    save_session(&session).unwrap();
    let reloaded = crate::session::storage::find_session_by_name("Benchmark run")
        .unwrap()
        .expect("saved session loads");
    assert_eq!(reloaded.name.as_str(), "Benchmark run");
}

#[test]
fn unnamed_session_new_keeps_the_empty_default_name() {
    let session = Session::new("p", "m", 1000);
    assert!(session.name.is_empty());
}
