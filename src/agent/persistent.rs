//! The budget half of the `persistent` reasoning effort.
//!
//! `persistent` is one value in a model's `supported_reasoning_levels`. Selecting
//! it is the whole switch: there is no separate mode, no enable flag, and no
//! refusal message of its own. A model that does not list the effort fails
//! effort validation exactly as `xhigh` fails on a model without it.
//!
//! What the harness adds is arithmetic and a prompt section: how long the work
//! may take, when it must stop, and how often to re-state the plan. The budget
//! starts when the effort is first resolved for an agent and is cleared when the
//! effort changes, so switching effort mid-session works and nothing has to be
//! uninstalled.

use std::sync::Mutex;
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
    #[serde(default = "default_budget")]
    pub budget_seconds: u64,
    #[serde(default = "default_refresh")]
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

static ACTIVE: Mutex<Option<Budget>> = Mutex::new(None);

/// Bring the budget in line with the resolved effort.
///
/// Returns whether the effort is now active. Called from effort resolution, which
/// runs immediately before every agent build, so:
///
/// - a persistent effort with no budget running starts one,
/// - a persistent effort with a budget running keeps it, because resolution runs
///   many times per session and must not restart the clock,
/// - any other effort clears it.
pub fn activate(effort: Option<&str>, settings: &Settings) -> bool {
    let mut guard = ACTIVE.lock().unwrap_or_else(|error| error.into_inner());
    if effort != Some("persistent") {
        *guard = None;
        return false;
    }
    if guard.is_none() {
        *guard = Some(settings.budget());
    }
    true
}

/// Forget the budget, as an effort change away from persistent does.
pub fn deactivate() {
    *ACTIVE.lock().unwrap_or_else(|error| error.into_inner()) = None;
}

pub fn active() -> Option<Budget> {
    ACTIVE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

pub fn is_active() -> bool {
    ACTIVE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_some()
}

/// The developer section that describes the budget to the model.
///
/// The deadline is absolute on purpose. A "remaining" figure would be a snapshot
/// taken when the prompt was built, and a stale countdown is worse than an
/// absolute time the model can compare against the clock in its tool output.
pub fn section() -> Option<String> {
    let budget = active()?;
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
