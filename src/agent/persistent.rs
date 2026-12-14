//! The root runner owns the clock, not the session, agent build or config lookup.
//! Clones used for compaction and transport retries share the same renewal.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::Deserialize;

/// Defaults, mirrored in `docs/CONFIG.md`.
pub const DEFAULT_BUDGET_SECONDS: u64 = 1800;
pub const DEFAULT_REFRESH_SECONDS: u64 = 300;

/// One agent's budget for the effort.
#[derive(Debug, Clone)]
pub struct Budget {
    pub started_at: SystemTime,
    pub budget: Duration,
    pub refresh: Duration,
}

impl Budget {
    pub fn remaining(&self, now: SystemTime) -> Duration {
        let elapsed = now.duration_since(self.started_at).unwrap_or_default();
        self.budget.saturating_sub(elapsed)
    }

    /// When the budget runs out, in seconds since the Unix epoch.
    pub fn deadline_epoch_seconds(&self) -> u64 {
        self.started_at
            .checked_add(self.budget)
            .unwrap_or(self.started_at)
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|value| value.as_secs())
            .unwrap_or(0)
    }
}

/// Optional tuning. The effort alone activates the budget; these keys only
/// change its size.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub struct Settings {
    #[serde(default = "default_budget", alias = "budget-seconds")]
    pub budget_seconds: u64,
    #[serde(default = "default_refresh", alias = "refresh-seconds")]
    pub refresh_seconds: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            budget_seconds: DEFAULT_BUDGET_SECONDS,
            refresh_seconds: DEFAULT_REFRESH_SECONDS,
        }
    }
}

fn default_budget() -> u64 {
    DEFAULT_BUDGET_SECONDS
}

fn default_refresh() -> u64 {
    DEFAULT_REFRESH_SECONDS
}

impl Settings {
    /// Clamp to intervals that make sense: at least a minute of budget, and a
    /// refresh that cannot exceed the budget.
    pub fn budget(&self) -> Budget {
        let budget = Duration::from_secs(self.budget_seconds.max(60));
        let refresh = Duration::from_secs(self.refresh_seconds.clamp(30, budget.as_secs()));
        Budget {
            started_at: SystemTime::now(),
            budget,
            refresh,
        }
    }
}

/// Provider policy. A missing or zero interval gives the turn a fixed deadline.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub struct TurnBudget {
    pub instructions: String,
    pub deadline_template: String,
    pub budget_seconds: u32,
    pub refresh_interval_seconds: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct Turn {
    fallback: Budget,
    renewed: Arc<Mutex<Option<SystemTime>>>,
}

tokio::task_local! {
    pub(crate) static TURN: Option<Turn>;
}

impl Turn {
    pub fn new(settings: &Settings) -> Self {
        Self::from_budget(settings.budget())
    }

    pub(crate) fn from_budget(fallback: Budget) -> Self {
        Self {
            fallback,
            renewed: Arc::default(),
        }
    }

    pub fn current() -> Option<Self> {
        TURN.try_with(Clone::clone).ok().flatten()
    }

    /// Each Codex request sends full history. Restore the original budget and
    /// at most one short renewal. No transient guidance enters saved history.
    pub fn messages(&self, policy: &TurnBudget, now: SystemTime) -> (String, Option<String>) {
        let start = self.fallback.started_at;
        let deadline = |anchor: SystemTime| {
            let time = chrono::DateTime::<chrono::Utc>::from(anchor)
                + chrono::Duration::seconds(i64::from(policy.budget_seconds));
            policy.deadline_template.replace(
                "{{ deadline }}",
                &time.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            )
        };
        let initial = format!(
            "<developer_instructions>{}</developer_instructions>\n\n{}",
            policy.instructions,
            deadline(start)
        );
        let Some(interval) = policy.refresh_interval_seconds.filter(|n| *n > 0) else {
            return (initial, None);
        };
        let mut renewal = self.renewed.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed = now
            .duration_since(renewal.unwrap_or(start))
            .unwrap_or_default();
        if elapsed.as_secs() >= u64::from(interval) {
            *renewal = Some(now);
        }
        let update = renewal.map(|at| format!("<developer_instructions>{} This replaces the previous task deadline.</developer_instructions>", deadline(at)));
        (initial, update)
    }
}

/// The built-in fallback applies only if the provider supplies neither
/// standing guidance nor a turn budget.
pub fn section() -> Option<String> {
    let budget = Turn::current()?.fallback;
    Some(format!(
        "<persistent_mode>\n\
         You are working to a time budget, not to a single reply.\n\
         Budget: {total} s. Deadline: {deadline} (Unix seconds).\n\
         Re-state your plan and progress every {refresh} s of work, and keep the todo list current so a \
         dropped turn can be resumed from it.\n\
         Use `sleep` to wait for builds and long commands instead of polling in a loop.\n\
         Before the deadline, stop starting new work, finish what is in flight, and report status.\n\
         </persistent_mode>\n",
        total = budget.budget.as_secs(),
        refresh = budget.refresh.as_secs(),
        deadline = budget.deadline_epoch_seconds(),
    ))
}
