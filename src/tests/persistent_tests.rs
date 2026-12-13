//! The `persistent` effort: budget arithmetic, activation, and the prompt
//! section. The effort itself is validated by the provider layer, so these tests
//! cover only what the harness adds.
//!
//! The budget is process-wide state, so these tests serialize.

use std::time::{Duration, SystemTime};

use crate::agent::persistent::{
    Budget, DEFAULT_BUDGET_SECONDS, DEFAULT_REFRESH_SECONDS, Settings, activate, active,
    deactivate, is_active, section,
};

static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    let guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    deactivate();
    guard
}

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

#[test]
fn choosing_the_effort_activates_the_budget() {
    let _guard = lock();
    assert!(!is_active());
    assert!(activate(Some("persistent"), &Settings::default()));
    assert!(is_active());
    let budget = active().expect("budget is installed");
    assert_eq!(budget.budget, Duration::from_secs(DEFAULT_BUDGET_SECONDS));
}

#[test]
fn resolving_the_effort_again_does_not_restart_the_clock() {
    let _guard = lock();
    activate(Some("persistent"), &Settings::default());
    let first = active().expect("budget is installed");
    std::thread::sleep(Duration::from_millis(20));
    activate(Some("persistent"), &Settings::default());
    let second = active().expect("budget is still installed");
    assert_eq!(
        first.started_at, second.started_at,
        "resolution runs many times per session and must not reset the budget"
    );
}

#[test]
fn another_effort_clears_the_budget() {
    let _guard = lock();
    activate(Some("persistent"), &Settings::default());
    assert!(is_active());
    assert!(!activate(Some("high"), &Settings::default()));
    assert!(!is_active());
    assert!(!activate(None, &Settings::default()));
    assert!(!is_active());
}

#[test]
fn the_section_exists_only_while_the_budget_runs() {
    let _guard = lock();
    assert!(section().is_none(), "no effort, no section");
    activate(Some("persistent"), &Settings::default());
    let text = section().expect("the effort adds a section");
    assert!(text.contains("<persistent_mode>"), "{text}");
    assert!(text.contains("Deadline:"), "{text}");
    assert!(text.contains("`sleep`"), "{text}");
    assert!(
        !text.contains("Remaining:"),
        "a snapshot countdown would go stale: {text}"
    );
    deactivate();
    assert!(section().is_none());
}

#[test]
fn the_section_is_stable_between_reads() {
    let _guard = lock();
    activate(Some("persistent"), &Settings::default());
    let first = section().expect("section");
    let second = section().expect("section");
    assert_eq!(
        first, second,
        "an unchanging section must not look like a context change every turn"
    );
}
