//! Personal follow-ups. The clock only invokes `run-due`; all decisions and
//! mutations happen on one host. The SSH client never mirrors the store.
pub(crate) mod handoff;
pub(crate) mod store;
pub(crate) mod tools;

use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde_json::{Value, json};
use std::fs;
use uuid::Uuid;

use super::{emacs, remote, session_cli};
use crate::cli::{Cli, Command};
use crate::config::Config;
use crate::session::storage;
use store::{Autonomy, Fields, Store};

#[derive(Debug, Clone, clap::Subcommand)]
pub enum AgentCommand {
    /// Resolve the configured owner locally, without connecting to it.
    Host,
    /// Start or resume the personal session and print attachment metadata.
    Start,
    /// Inspect without starting a session.
    Status,
    /// Stop the idle personal daemon. Does not disable the timer.
    Stop,
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum TrackCommand {
    List,
    Show {
        id: String,
    },
    History {
        id: String,
    },
    Update {
        id: String,
        #[command(flatten)]
        fields: Fields,
    },
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    Snooze {
        id: String,
        until: String,
    },
    Complete {
        id: String,
    },
    Dismiss {
        id: String,
    },
    /// Reactivate and check now, including resuming any repeat schedule.
    Check {
        id: String,
    },
    /// Timer entry point. Runs only on the owner, never forwards via SSH.
    RunDue,
}

pub fn host(cfg: &Config) -> Option<&str> {
    cfg.agent
        .as_ref()?
        .host
        .as_deref()
        .filter(|h| *h != "localhost")
}

pub async fn dispatch(cli: &Cli, cfg: &Config) -> Result<()> {
    if matches!(
        cli.command,
        Some(Command::Agent {
            command: AgentCommand::Host
        })
    ) {
        if let Some(target) = host(cfg) {
            ensure!(
                cfg.board
                    .iter()
                    .flat_map(|b| b.hosts())
                    .any(|h| h == target),
                "agent host is not enabled in the global board configuration"
            );
        }
        println!("{}", json!({"host":host(cfg).unwrap_or("localhost")}));
        return Ok(());
    }
    if let Some(target) = host(cfg) {
        ensure!(
            !cli.on_agent_host,
            "the selected agent host must own the agent locally"
        );
        ensure!(
            !matches!(
                cli.command,
                Some(Command::Track {
                    command: TrackCommand::RunDue
                })
            ),
            "install the timer on the agent host, not this client"
        );
        let mut args = std::env::args().skip(1).collect::<Vec<_>>();
        ensure!(
            matches!(args.first().map(String::as_str), Some("track" | "agent")),
            "remote commands must start with track or agent"
        );
        args.insert(0, "--on-agent-host".into());
        return remote::run(cfg, target, None, &args);
    }
    let result = match &cli.command {
        Some(Command::Track { command }) => track(command, cfg).await?,
        Some(Command::Agent { command }) => agent(command).await?,
        _ => unreachable!(),
    };
    println!("{result}");
    Ok(())
}

pub fn in_agent_directory() -> bool {
    std::env::current_dir()
        .is_ok_and(|p| store::directory().canonicalize().as_ref().ok() == Some(&p))
}

pub(crate) fn is_personal_session(id: &str, cfg: &Config) -> Result<bool> {
    Ok(host(cfg).is_none()
        && in_agent_directory()
        && Store::read()?.agent_session.as_deref() == Some(id))
}

/// The ordinary launcher and board can also resume the personal session. Hold
/// this process lock through the listener's lifetime, regardless of entry point.
pub fn personal_lock(id: &str, cfg: &Config) -> Result<Option<fs::File>> {
    if !is_personal_session(id, cfg)? {
        return Ok(None);
    }
    let file = store::lock_file("agent-daemon.lock")?;
    file.try_lock().context("personal agent already running")?;
    Ok(Some(file))
}

async fn agent(command: &AgentCommand) -> Result<Value> {
    // Serialize cold starts, separately from short store transactions.
    let _launch = store::lock("agent-launch.lock")?;
    let id = Store::read()?.agent_session;
    if !matches!(command, AgentCommand::Start) {
        let Some(id) = id else {
            return Ok(json!({"running":false}));
        };
        let socket = emacs::session_socket_path(&id);
        let running = socket.exists() && emacs::cli_request(&id, None).await.is_ok();
        if running && matches!(command, AgentCommand::Stop) {
            let pid = fs::read_to_string(socket.parent().unwrap().join("pid"))?
                .trim()
                .parse()?;
            remote::control(&id, pid, false, true).await?;
            return Ok(json!({"session":id, "running":false}));
        }
        return Ok(json!({"session":id, "running":running}));
    }
    let dir = store::directory();
    fs::create_dir_all(&dir)?;
    let id = match id {
        Some(id) => id,
        None => Store::write(|s| Ok(s.agent_session.insert(Uuid::new_v4().to_string()).clone()))?,
    };
    let socket = emacs::session_socket_path(&id);
    if socket.exists() && emacs::cli_request(&id, None).await.is_ok() {
        // A live personal conversation can be large. Do not deserialize it on
        // every timer tick, or rely on its visibility during an atomic save.
        return Ok(json!({"session": id, "socket":socket, "path":dir.canonicalize()?}));
    }
    let args = if storage::session_path(&id).try_exists()? {
        vec!["--session".into(), id.clone().into()]
    } else {
        vec![
            "--subagent-session-id".into(),
            id.clone().into(),
            "--name".into(),
            "Personal agent".into(),
        ]
    };
    let mut meta = session_cli::open(&dir, args).await?;
    ensure!(
        meta["session"] == id,
        "unexpected personal session identity"
    );
    meta["path"] = json!(dir.canonicalize()?);
    Ok(meta)
}

fn change(id: &str, action: &str, fields: &Fields) -> Result<Value> {
    Store::write(|s| {
        let t = s.find(id)?;
        t.edit(action, fields, Utc::now())?;
        Ok(json!(t))
    })
}

async fn track(command: &TrackCommand, cfg: &Config) -> Result<Value> {
    use TrackCommand::*;
    let empty = Fields::default();
    match command {
        List => Ok(json!(Store::read()?)),
        Show { id } => Ok(json!(Store::read()?.find(id)?)),
        History { id } => Ok(json!(Store::read()?.find(id)?.history)),
        Update { id, fields } => change(id, "update", fields),
        Pause { id } => change(id, "pause", &empty),
        Resume { id } => change(id, "resume", &empty),
        Snooze { id, until } => change(
            id,
            "snooze",
            &Fields {
                at: Some(until.clone()),
                ..empty
            },
        ),
        Complete { id } => change(id, "complete", &empty),
        Dismiss { id } => change(id, "dismiss", &empty),
        Check { id } => {
            let track = change(id, "check", &empty)?;
            run_due(track["id"].as_str()).await
        }
        RunDue => {
            handoff::collect(cfg).await;
            run_due(None).await
        }
    }
}

async fn run_due(only: Option<&str>) -> Result<Value> {
    let now = Utc::now();
    let store = Store::read()?;
    let due = store
        .tracks
        .iter()
        .filter(|t| t.due(now) && only.is_none_or(|id| id == t.id));
    // Avoid even opening a lock file on idle ticks. Recheck under lock on write.
    let reminders = if due.clone().any(|t| t.autonomy == Autonomy::Notify) {
        Store::write(|s| s.remind(now, only))?
    } else {
        0
    };
    let mut result = json!({"reminders":reminders});
    // At most one model turn per tick. Busy sessions leave work due on disk.
    if let Some(next) = due
        .filter(|t| t.autonomy == Autonomy::Investigate)
        .min_by_key(|t| t.next_check)
    {
        let meta = agent(&AgentCommand::Start).await?;
        let id = meta["session"].as_str().context("missing agent session")?;
        result["track"] = json!(next.id);
        result["dispatch"] = json!(emacs::wake_track(id, &next.id).await?);
    }
    Ok(result)
}

#[cfg(test)]
pub(crate) mod tests;
