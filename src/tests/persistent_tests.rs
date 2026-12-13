//! Persistent mode: budget arithmetic, the prompt section, and the refusal path.

use std::time::{Duration, SystemTime};

use crate::agent::persistent::{Budget, DEFAULT_BUDGET_SECONDS, DEFAULT_REFRESH_SECONDS, Settings};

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
    let started = SystemTime::UNIX_EPOCH + Duration::from_secs(5_000);
    let budget = Budget {
        started_at: started,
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
    let settings = Settings {
        budget_seconds: 5,
        refresh_seconds: 9_999,
    };
    let budget = settings.budget();
    assert_eq!(
        budget.budget,
        Duration::from_secs(60),
        "a five second budget is not a budget"
    );
    assert!(
        budget.refresh <= budget.budget,
        "the refresh cannot outlast the budget"
    );
    assert!(budget.refresh >= Duration::from_secs(30));
}

#[test]
fn installing_on_a_model_without_the_effort_is_refused() {
    // gpt-5.1 is in the baked table and does not advertise `persistent`.
    let error = crate::agent::persistent::install("gpt-5.1", true, &Settings::default())
        .expect_err("an unsupported model must be refused");
    assert!(error.contains("persistent"), "{error}");
    assert!(!crate::agent::persistent::is_active());
}

#[test]
fn installing_with_the_mode_disabled_is_refused() {
    let error = crate::agent::persistent::install("gpt-6.3-astra", false, &Settings::default())
        .expect_err("disabled mode must not install");
    assert!(error.contains("disabled"), "{error}");
}

#[test]
fn no_section_is_emitted_when_the_mode_is_off() {
    // Nothing installed in this process, so the prompt carries no budget.
    assert!(crate::agent::persistent::section(SystemTime::now()).is_none());
    assert!(!crate::agent::persistent::is_active());
}
