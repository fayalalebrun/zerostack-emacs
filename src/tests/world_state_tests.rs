//! Session-level behaviour of versioned context sections.

use crate::agent::world_state::Section;
use crate::session::{MessageRole, Session};

fn session() -> Session {
    Session::new("openai", "gpt-5.1", 128_000)
}

fn sections(body: &str) -> Vec<Section> {
    vec![Section::new("agents_md", body)]
}

#[test]
fn first_turn_emits_context_once_and_then_stays_quiet() {
    let mut session = session();
    assert_eq!(
        session.apply_world_state(&sections("build with cargo test")),
        1
    );
    let messages_after_first = session.messages.len();
    assert_eq!(session.messages[0].role, MessageRole::System);
    assert!(session.messages[0].content.contains("<agents_md>"));

    // Nothing changed: no further messages.
    assert_eq!(
        session.apply_world_state(&sections("build with cargo test")),
        0
    );
    assert_eq!(session.messages.len(), messages_after_first);
}

#[test]
fn changed_context_is_announced_as_a_replacement() {
    let mut session = session();
    session.apply_world_state(&sections("old instructions"));
    assert_eq!(session.apply_world_state(&sections("new instructions")), 1);
    let last = session.messages.last().unwrap();
    assert!(last.content.contains("replaces the previously provided"));
    assert!(last.content.contains("new instructions"));
}

#[test]
fn removed_context_is_announced_as_removal() {
    let mut session = session();
    session.apply_world_state(&sections("temporary instructions"));
    assert_eq!(session.apply_world_state(&[]), 1);
    let last = session.messages.last().unwrap();
    assert_eq!(
        last.content.as_str(),
        "The previously provided <agents_md> section no longer applies."
    );
}

#[test]
fn compaction_forgets_sections_that_did_not_survive() {
    let mut session = session();
    session.apply_world_state(&sections("context that will be summarized"));
    // A user turn after the section, then compaction that keeps only the summary.
    session.add_message(MessageRole::User, "do the work");
    session.compress("summary of the work".to_string(), session.messages.len(), 0);

    // The section marker did not survive compaction, so the next turn re-emits it.
    assert_eq!(
        session.apply_world_state(&sections("context that will be summarized")),
        1
    );
}

#[test]
fn world_state_survives_a_storage_round_trip() {
    let mut session = session();
    session.apply_world_state(&sections("persist me"));
    let encoded = serde_json::to_string(&session).unwrap();
    let decoded: Session = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.world_state, session.world_state);
    // A restored snapshot keeps the section quiet.
    let mut decoded = decoded;
    assert_eq!(decoded.apply_world_state(&sections("persist me")), 0);
}

#[test]
fn legacy_sessions_without_sections_load_cleanly() {
    let json = r#"{
        "id": "s1",
        "name": "",
        "messages": [],
        "compactions": [],
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
        "total_cost": 0.0,
        "total_estimated_tokens": 0,
        "context_window": 128000,
        "model": "gpt-5.1",
        "provider": "openai",
        "working_dir": "/tmp"
    }"#;
    let decoded: Session = serde_json::from_str(json).unwrap();
    assert!(decoded.world_state.is_empty());
}
