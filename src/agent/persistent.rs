//! Persistent mode: a turn budget, a deadline, and a refresh cadence.
//!
//! The catalog describes this as a reasoning effort (`persistent`) on a model
//! that supports long, self-directed work. The harness has to hold up its half:
//! tell the model how much time it has, when the deadline is, and how often to
//! re-state its plan.
//!
//! Installation is deliberately strict. If the model does not advertise the
//! `persistent` effort, the mode stays off and the caller is told why. Half a
//! persistent mode, on a model that will not accept the effort, is worse than
//! none: the prompt would promise a budget the backend ignores.

use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use serde::Deserialize;

/// Defaults, mirrored in `docs/CONFIG.md`.
pub const DEFAULT_BUDGET_SECONDS: u64 = 1800;
pub const DEFAULT_REFRESH_SECONDS: u64 = 300;

/// One session's persistent-mode budget.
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

static ACTIVE: OnceLock<Budget> = OnceLock::new();

/// Turn persistent mode on for this process.
///
/// Returns `Ok(())` when the budget was installed, and `Err(reason)` when it was
/// not. The caller reports the reason instead of silently pretending.
pub fn install(model: &str, enabled: bool, settings: &Settings) -> Result<(), String> {
    if !enabled {
        return Err("persistent mode is disabled in configuration".to_string());
    }
    if !crate::agent::model_caps::supports_persistent(model) {
        return Err(format!(
            "{model} does not advertise the persistent reasoning effort"
        ));
    }
    ACTIVE
        .set(settings.budget())
        .map_err(|_| "persistent mode was already installed".to_string())
}

pub fn active() -> Option<&'static Budget> {
    ACTIVE.get()
}

pub fn is_active() -> bool {
    ACTIVE.get().is_some()
}

/// The developer section that describes the budget to the model.
///
/// `None` when persistent mode is off, so a session that is not in the mode
/// carries no trace of it in the prompt.
pub fn section(now: SystemTime) -> Option<String> {
    let budget = ACTIVE.get()?;
    let remaining = budget.remaining(now).as_secs();
    let deadline = budget.deadline_epoch_seconds();
    Some(format!(
        "<persistent_mode>\n\
         You are working to a time budget, not to a single reply.\n\
         Budget: {total} s. Remaining: {remaining} s. Deadline: {deadline} (Unix seconds).\n\
         Re-state your plan and progress every {refresh} s of work, and keep the todo list current so a \
         dropped turn can be resumed from it.\n\
         Use `sleep` to wait for builds and long commands instead of polling in a loop.\n\
         Before the deadline, stop starting new work, finish what is in flight, and report status.\n\
         </persistent_mode>\n",
        total = budget.budget.as_secs(),
        refresh = budget.refresh.as_secs(),
    ))
}
