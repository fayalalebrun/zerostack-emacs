//! `sleep` and `request_user_input`: time, and questions that do not end a turn.

use crate::agent::tools::interact::answer_from_decision;
use crate::agent::tools::{RequestUserInputTool, SleepTool};
use crate::permission::ask::UserDecision;

#[test]
fn an_answer_is_returned_verbatim() {
    let answer = answer_from_decision(UserDecision::Answer("use the worktree".to_string()))
        .expect("an answer is a result");
    assert_eq!(answer, "use the worktree");
}

#[test]
fn cancelling_is_not_an_answer() {
    let error = answer_from_decision(UserDecision::Deny).expect_err("deny is not an answer");
    let text = format!("{error:?}");
    assert!(text.contains("cancelled"), "{text}");
}

#[test]
fn an_empty_answer_is_rejected_rather_than_passed_on() {
    let error = answer_from_decision(UserDecision::Answer("   ".to_string()))
        .expect_err("empty answers are useless to the model");
    assert!(format!("{error:?}").contains("empty"), "{error:?}");
}

#[test]
fn a_permission_decision_is_not_treated_as_an_answer() {
    for decision in [
        UserDecision::AllowOnce,
        UserDecision::AllowAlways("bash:*".to_string()),
    ] {
        let error = answer_from_decision(decision).expect_err("not an answer");
        assert!(format!("{error:?}").contains("permission"), "{error:?}");
    }
}

#[test]
fn the_question_tool_describes_itself_without_implying_permission() {
    let tool = RequestUserInputTool::new(None, None);
    let description = rig::tool::Tool::description(&tool);
    assert!(
        description.contains("without ending the turn"),
        "{description}"
    );
    assert!(
        description.contains("Do not use it to ask permission"),
        "the description must keep questions and permissions apart: {description}"
    );
}

#[test]
fn a_long_sleep_is_capped_and_says_so() {
    use crate::agent::tools::interact::sleep_plan;
    let (waited, capped) = sleep_plan(10_000);
    assert_eq!(waited.as_secs(), 300);
    assert!(capped, "a capped request must be reported");

    let (waited, capped) = sleep_plan(5);
    assert_eq!(waited.as_secs(), 5);
    assert!(!capped, "an ordinary request is not capped");
}

#[tokio::test]
async fn sleep_reports_the_reason_when_one_is_given() {
    let tool = SleepTool::new(None, None);
    let output = run_sleep_reason(&tool, 0, Some("waiting for the build")).await;
    assert!(output.contains("waited 0 s"), "{output}");
    assert!(output.contains("waiting for the build"), "{output}");
}

async fn run_sleep_reason(tool: &SleepTool, seconds: u64, reason: Option<&str>) -> String {
    use rig::tool::Tool;
    let args = crate::agent::tools::interact::SleepArgs {
        seconds,
        reason: reason.map(|value| value.to_string()),
    };
    let mut context = rig::tool::ToolContext::default();
    tool.call(&mut context, args)
        .await
        .expect("sleep always returns")
}
