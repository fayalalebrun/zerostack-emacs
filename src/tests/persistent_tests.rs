//! Persistent budgets use one clock per root turn.
use crate::agent::persistent::{
    Budget, DEFAULT_BUDGET_SECONDS, DEFAULT_REFRESH_SECONDS, Settings, TURN, Turn, TurnBudget,
    section,
};
use std::time::{Duration, SystemTime};

#[test]
fn the_remaining_budget_counts_down_and_never_goes_negative() {
    let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let budget = Budget {
        started_at: started,
        budget: Duration::from_secs(600),
        refresh: Duration::from_secs(60),
    };
    assert_eq!(
        budget.remaining(started + Duration::from_secs(100)),
        Duration::from_secs(500)
    );
    assert_eq!(
        budget.remaining(started + Duration::from_secs(10_000)),
        Duration::ZERO,
        "an expired budget is zero, not negative"
    );
    assert_eq!(
        budget.remaining(started - Duration::from_secs(5)),
        Duration::from_secs(600),
        "a clock that moves backwards must not inflate the budget"
    );
}

#[test]
fn the_deadline_is_the_start_plus_the_budget() {
    let budget = Budget {
        started_at: SystemTime::UNIX_EPOCH + Duration::from_secs(5_000),
        budget: Duration::from_secs(1_200),
        refresh: Duration::from_secs(300),
    };
    assert_eq!(budget.deadline_epoch_seconds(), 6_200);
}

#[test]
fn defaults_are_the_documented_ones() {
    let settings = Settings::default();
    assert_eq!(settings.budget_seconds, DEFAULT_BUDGET_SECONDS);
    assert_eq!(settings.refresh_seconds, DEFAULT_REFRESH_SECONDS);
    let budget = settings.budget();
    assert_eq!(budget.budget, Duration::from_secs(DEFAULT_BUDGET_SECONDS));
    assert!(budget.refresh <= budget.budget);
}

#[test]
fn settings_are_clamped_to_something_workable() {
    let budget = Settings {
        budget_seconds: 5,
        refresh_seconds: 9_999,
    }
    .budget();
    assert_eq!(
        budget.budget,
        Duration::from_secs(60),
        "a five second budget is not a budget"
    );
    assert!(budget.refresh <= budget.budget);
    assert!(budget.refresh >= Duration::from_secs(30));
}

fn policy(interval: Option<u32>) -> TurnBudget {
    TurnBudget {
        instructions: "Check the clock.".into(),
        deadline_template: "Finish by {{ deadline }}.".into(),
        budget_seconds: 86400,
        refresh_interval_seconds: interval,
    }
}

#[tokio::test]
async fn only_the_root_task_has_the_fallback_section() {
    let turn = Turn::new(&Settings::default());
    TURN.scope(Some(turn), async {
        let text = section().unwrap();
        assert!(text.contains("Deadline:"));
        assert!(text.contains("`sleep`"));
        assert_eq!(section().unwrap(), text);
        assert!(tokio::spawn(async { section() }).await.unwrap().is_none());
    })
    .await;
    assert!(section().is_none());
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}
fn turn() -> Turn {
    Turn::from_budget(Budget {
        started_at: at(0),
        ..Settings::default().budget()
    })
}

#[test]
fn renew_at_the_boundary_and_share_the_clock_across_retries() {
    let first = turn();
    let retry = first.clone();
    let spec = policy(Some(43200));
    let (initial, update) = first.messages(&spec, at(43199));
    assert_eq!(
        initial,
        "<developer_instructions>Check the clock.</developer_instructions>\n\nFinish by 1970-01-02 00:00:00 UTC."
    );
    assert!(update.is_none());
    let renewed = first.messages(&spec, at(43200));
    assert_eq!(renewed.0, initial);
    assert_eq!(
        renewed.1.as_deref(),
        Some(
            "<developer_instructions>Finish by 1970-01-02 12:00:00 UTC. This replaces the previous task deadline.</developer_instructions>"
        )
    );
    assert_eq!(retry.messages(&spec, at(86399)), renewed);
    assert!(
        retry
            .messages(&spec, at(86400))
            .1
            .unwrap()
            .contains("1970-01-03 00:00:00 UTC")
    );
    assert_eq!(turn().messages(&spec, at(0)), (initial, None));
}

#[test]
fn renew_once_after_sleep_and_honor_fixed_deadlines() {
    let root = turn();
    let spec = policy(Some(3600));
    let renewed = root.messages(&spec, at(36900));
    assert!(renewed.1.as_ref().unwrap().contains("10:15:00 UTC"));
    assert_eq!(root.messages(&spec, at(39600)), renewed);
    assert_eq!(root.messages(&spec, at(10)), renewed);
    for interval in [None, Some(0)] {
        let fixed = policy(interval);
        assert_eq!(
            root.messages(&fixed, at(100_000)),
            (renewed.0.clone(), None)
        );
    }
}
