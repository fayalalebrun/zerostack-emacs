//! One snapshot per user. Cooperating writers lock a stable sidecar, never the
//! JSON inode (which changes on every save). No lock spans a network request.
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::session::storage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Autonomy {
    Notify,
    Investigate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Active,
    Paused,
    Completed,
}

#[derive(Debug, Clone, Default, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fields {
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub instructions: Option<String>,
    /// First/next check: RFC 3339 timestamp, relative duration (30m, 2h, 1d), or now.
    #[arg(long)]
    pub at: Option<String>,
    /// Repeat after a check (e.g. 2h), or once.
    #[arg(long)]
    pub interval: Option<String>,
    /// Notify without a model (default), or schedule a personal chat turn.
    #[arg(long)]
    pub autonomy: Option<Autonomy>,
    /// Link a session UUID on this host. Never sends prompts to the linked session.
    #[arg(long)]
    pub session: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub at: DateTime<Utc>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub instructions: String,
    pub autonomy: Autonomy,
    pub status: Status,
    pub interval: Option<String>,
    pub next_check: DateTime<Utc>,
    pub sessions: Vec<String>,
    /// Cross-host handoffs are not local session IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<super::handoff::Origin>,
    pub last_check: Option<DateTime<Utc>>,
    pub history: Vec<Observation>,
    pub unread: bool,
    // Only the matching turn may commit a result.
    pub run_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Store {
    version: u8,
    pub agent_session: Option<String>,
    pub tracks: Vec<Track>,
}

pub fn directory() -> PathBuf {
    storage::data_dir().join("personal-agent")
}

pub fn lock_file(name: &str) -> Result<File> {
    let dir = storage::data_dir();
    fs::create_dir_all(&dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .truncate(false)
        .create(true)
        .mode(0o600)
        .open(dir.join(name))?;
    Ok(file)
}

pub fn lock(name: &str) -> Result<File> {
    let file = lock_file(name)?;
    file.lock()?;
    Ok(file)
}

fn duration(value: &str) -> Result<TimeDelta> {
    let (n, scale) = match value.as_bytes().last() {
        Some(b'm') => (&value[..value.len() - 1], 60),
        Some(b'h') => (&value[..value.len() - 1], 3600),
        Some(b'd') => (&value[..value.len() - 1], 86400),
        _ => bail!("expected a positive duration such as 30m, 2h or 1d"),
    };
    let n: i64 = n.parse().context("invalid duration")?;
    let seconds = n.checked_mul(scale).context("duration too large")?;
    ensure!(
        (60..=315360000).contains(&seconds),
        "duration must be between 1 minute and 3650 days"
    );
    Ok(TimeDelta::seconds(seconds))
}

fn when(value: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    if value == "now" {
        return Ok(now);
    }
    if let Ok(date) = DateTime::parse_from_rfc3339(value) {
        return Ok(date.to_utc());
    }
    Ok(now + duration(value)?)
}

fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| v.to_string() == id)
}

impl Track {
    pub fn new(fields: &Fields, now: DateTime<Utc>) -> Result<Track> {
        let title = fields.title.as_deref().context("missing track title")?;
        let mut track = Track {
            id: Uuid::new_v4().to_string(),
            title: title.into(),
            instructions: title.into(),
            autonomy: Autonomy::Notify,
            status: Status::Active,
            interval: None,
            next_check: now,
            sessions: vec![],
            origin: None,
            history: vec![],
            last_check: None,
            unread: false,
            run_id: None,
        };
        track.apply(fields, now)?;
        if fields.at.is_none()
            && let Some(interval) = &track.interval
        {
            track.next_check = now + duration(interval)?;
        }
        Ok(track)
    }

    fn validate(&self) -> Result<()> {
        ensure!(valid_id(&self.id), "invalid track id");
        ensure!(
            !self.title.trim().is_empty()
                && !self.title.contains(char::is_control)
                && self.title.len() <= 512,
            "expected a short, single-line track title"
        );
        ensure!(
            !self.instructions.trim().is_empty() && self.instructions.len() <= 16384,
            "instructions must be 1–16384 bytes"
        );
        ensure!(
            self.sessions.iter().all(|id| valid_id(id)),
            "expected a full session UUID"
        );
        if let Some(interval) = &self.interval {
            duration(interval)?;
        }
        Ok(())
    }

    pub fn due(&self, now: DateTime<Utc>) -> bool {
        self.status == Status::Active && self.next_check <= now
    }

    fn apply(&mut self, fields: &Fields, now: DateTime<Utc>) -> Result<()> {
        if let Some(title) = &fields.title {
            self.title = title.trim().into();
        }
        if let Some(text) = &fields.instructions {
            self.instructions = text.trim().into();
        }
        if let Some(mode) = fields.autonomy {
            self.autonomy = mode;
        }
        if let Some(interval) = &fields.interval {
            self.interval = (interval != "once").then(|| interval.clone());
        }
        if let Some(at) = &fields.at {
            self.next_check = when(at, now)?;
        }
        if let Some(id) = &fields.session
            && !self.sessions.contains(id)
        {
            self.sessions.push(id.clone());
        }
        self.validate()
    }

    pub fn edit(&mut self, action: &str, fields: &Fields, now: DateTime<Utc>) -> Result<()> {
        if action == "dismiss" {
            self.unread = false;
            return Ok(());
        }
        if action == "check" && self.run_id.is_some() && self.due(now) {
            // Repeated manual requests must not invalidate an in-flight check.
            // If its daemon died, the new daemon will reclaim it on admission.
            return Ok(());
        }
        self.run_id = None;
        match action {
            "pause" => self.status = Status::Paused,
            "complete" => self.status = Status::Completed,
            "resume" => self.status = Status::Active,
            "snooze" => {
                self.next_check =
                    when(fields.at.as_deref().context("snooze requires a time")?, now)?;
                ensure!(self.next_check > now, "snooze must be in the future");
                self.status = Status::Active;
            }
            "check" => {
                self.next_check = now;
                self.status = Status::Active;
            }
            "update" => self.apply(fields, now)?,
            _ => bail!("unknown track action"),
        }
        Ok(())
    }

    pub fn require_review(&mut self, now: DateTime<Utc>) {
        if self.autonomy == Autonomy::Investigate && self.status == Status::Active {
            self.status = Status::Paused;
            self.run_id = None;
            self.record(now, "Review instructions before resuming: this will run in personal chat with its normal tools and permissions.");
        }
    }

    fn record(&mut self, now: DateTime<Utc>, text: &str) {
        self.unread = true;
        self.history.push(Observation {
            at: now,
            text: text.chars().take(4000).collect(),
        });
        if self.history.len() > 12 {
            self.history.remove(0);
        }
    }

    fn finish(&mut self, now: DateTime<Utc>, result: Result<String>) -> Result<()> {
        self.run_id = None;
        self.last_check = Some(now);
        let text = match &result {
            Ok(text) => text.trim(),
            Err(error) => {
                self.status = Status::Paused;
                self.record(now, &format!("Check failed: {error}"));
                return Ok(());
            }
        };
        if self.autonomy == Autonomy::Notify || text != "NO_CHANGE" {
            self.record(now, text);
        }
        if let Some(interval) = &self.interval {
            // Coalesce missed intervals instead of replaying them after sleep.
            self.next_check = now + duration(interval)?;
        } else {
            self.status = Status::Completed;
        }
        Ok(())
    }
}

pub static CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

impl Store {
    pub fn read() -> Result<Self> {
        let path = storage::data_dir().join("tracks.json");
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: 2,
                    agent_session: None,
                    tracks: Vec::new(),
                });
            }
            Err(e) => return Err(e.into()),
        };
        let mut store: Self = serde_json::from_slice(&bytes).context("invalid tracks.json")?;
        // Old investigations were approved only for isolated read-only execution.
        if store.version == 1 {
            for track in &mut store.tracks {
                track.require_review(Utc::now());
            }
            store.version = 2;
        }
        ensure!(
            store.version == 2,
            "unsupported tracks.json version {}",
            store.version
        );
        ensure!(
            store.agent_session.as_deref().is_none_or(valid_id),
            "invalid agent session UUID"
        );
        let mut ids = std::collections::HashSet::new();
        for track in &store.tracks {
            track.validate()?;
            ensure!(ids.insert(&track.id), "duplicate track id");
        }
        Ok(store)
    }

    pub fn write<T>(edit: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let _lock = lock("tracks.lock")?;
        let mut store = Self::read()?;
        let output = edit(&mut store)?;
        storage::atomic_write(
            &storage::data_dir().join("tracks.json"),
            &serde_json::to_vec_pretty(&store)?,
        )?;
        CHANGED.notify_one();
        Ok(output)
    }

    pub fn find(&mut self, id: &str) -> Result<&mut Track> {
        ensure!(!id.is_empty(), "missing track ID");
        let mut found = self.tracks.iter_mut().filter(|t| t.id.starts_with(id));
        let first = found.next().context("no matching track")?;
        ensure!(found.next().is_none(), "ambiguous track prefix");
        Ok(first)
    }

    pub fn create(&mut self, fields: &Fields, now: DateTime<Utc>) -> Result<Track> {
        let track = Track::new(fields, now)?;
        self.tracks.push(track.clone());
        Ok(track)
    }

    pub fn remind(&mut self, now: DateTime<Utc>, only: Option<&str>) -> Result<usize> {
        let mut count = 0;
        for track in &mut self.tracks {
            if track.autonomy == Autonomy::Notify
                && track.due(now)
                && only.is_none_or(|id| id == track.id)
            {
                track.finish(now, Ok(track.instructions.clone()))?;
                count += 1;
            }
        }
        Ok(count)
    }

    // Only the single idle personal daemon may claim.
    pub fn claim(&mut self, session: &str, id: &str, now: DateTime<Utc>) -> Result<Option<Track>> {
        ensure!(
            self.agent_session.as_deref() == Some(session),
            "not the personal session"
        );
        let track = self.find(id)?;
        if track.id != id || !track.due(now) || track.autonomy != Autonomy::Investigate {
            return Ok(None);
        }
        if track.run_id.is_some() {
            // A previous process may already have performed side effects.
            track.finish(
                now,
                Err(anyhow::anyhow!(
                    "Interrupted scheduled turn; review before resuming"
                )),
            )?;
            return Ok(None);
        }
        track.run_id = Some(Uuid::new_v4().to_string());
        Ok(Some(track.clone()))
    }

    pub fn settle(
        &mut self,
        check: &Track,
        now: DateTime<Utc>,
        result: Result<String>,
    ) -> Result<()> {
        let track = self.find(&check.id)?;
        if check.run_id.is_some() && track.run_id == check.run_id {
            track.finish(now, result)?;
        }
        Ok(())
    }
}
