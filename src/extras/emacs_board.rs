use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::config::{self, Config};
use crate::session::{MessageRole, SessionTokenUsage, storage};

#[derive(Deserialize)]
struct StoredBoardSession {
    id: String,
    name: String,
    working_dir: String,
    model: String,
    provider: String,
    #[serde(default)]
    parent_session_id: Option<String>,
    #[serde(default)]
    subagent_access: Option<String>,
    created_at: String,
    updated_at: String,
    total_cost: f64,
    total_estimated_tokens: u64,
    context_window: u64,
    #[serde(default)]
    calibrated_tokens: u64,
    #[serde(default)]
    calibrated_msg_count: usize,
    #[cfg(feature = "subagents")]
    #[serde(default)]
    subagents_enabled: Option<bool>,
    messages: BoardMessages,
}

#[derive(Default)]
struct BoardMessages {
    count: usize,
    title: Option<String>,
    tokens: Option<u64>,
}

impl<'de> Deserialize<'de> for BoardMessages {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MessagesVisitor;
        impl<'de> serde::de::Visitor<'de> for MessagesVisitor {
            type Value = BoardMessages;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("session messages")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                #[derive(Deserialize)]
                struct Message<'a> {
                    role: MessageRole,
                    #[serde(borrow)]
                    content: std::borrow::Cow<'a, str>,
                    #[serde(default)]
                    provider_usage: Option<SessionTokenUsage>,
                }
                let mut messages = BoardMessages::default();
                while let Some(message) = seq.next_element::<Message<'de>>()? {
                    messages.count += 1;
                    if message.role == MessageRole::User {
                        messages.title = Some(message.content.chars().take(80).collect());
                    } else if message.role == MessageRole::Assistant {
                        if let Some(tokens) = message
                            .provider_usage
                            .map(SessionTokenUsage::context_tokens)
                            .filter(|tokens| *tokens > 0)
                        {
                            messages.tokens = Some(tokens);
                        }
                    }
                }
                Ok(messages)
            }
        }
        deserializer.deserialize_seq(MessagesVisitor)
    }
}

#[derive(Debug, Clone, Serialize)]
struct BoardProject {
    name: String,
    path: PathBuf,
    repo: PathBuf,
    alive: bool,
    updated_at: String,
    worktrees: Vec<BoardWorktree>,
}

#[derive(Debug, Clone, Serialize)]
struct BoardSnapshot {
    provider: String,
    model: String,
    reasoning_effort: Option<String>,
    reasoning_efforts: Vec<String>,
    subagent_provider: String,
    subagent_model: String,
    subagent_models: Vec<String>,
    subagents_enabled: bool,
    needs_attention: Vec<BoardSession>,
    projects: Vec<BoardProject>,
    loose_workspaces: Vec<BoardLooseWorkspace>,
    missing_directories: Vec<BoardLooseWorkspace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    linger: Option<LingerState>,
}

/// Whether this account's user manager survives logout. Without lingering it
/// stops — and takes every transient daemon unit with it — as soon as the last
/// login session closes.
#[derive(Debug, Clone, Serialize)]
struct LingerState {
    user: String,
    enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
struct BoardLooseWorkspace {
    path: PathBuf,
    alive: bool,
    updated_at: String,
    sessions: Vec<BoardSession>,
}

#[derive(Debug, Clone, Serialize)]
struct BoardWorktree {
    path: PathBuf,
    branch: String,
    description: String,
    alive: bool,
    sessions: Vec<BoardSession>,
}

#[derive(Debug, Clone, Serialize)]
struct BoardSession {
    id: String,
    title: String,
    cwd: String,
    model: String,
    provider: String,
    parent_session_id: Option<String>,
    subagent_access: Option<String>,
    subagents_enabled: bool,
    created_at: String,
    updated_at: String,
    message_count: usize,
    tokens: u64,
    context_window: u64,
    cost: f64,
    alive: bool,
    activity: Option<String>,
    pid: Option<u32>,
    socket: Option<String>,
}

#[derive(Debug, Clone)]
struct GitSessionInfo {
    repo: PathBuf,
    project_path: PathBuf,
    worktree: PathBuf,
}

#[derive(Debug, Clone)]
struct GitWorktree {
    path: PathBuf,
    branch: String,
    detached: bool,
}

#[derive(Debug, Clone)]
struct ProjectBuilder {
    repo: PathBuf,
    project_path: PathBuf,
    sessions: HashMap<PathBuf, Vec<BoardSession>>,
    anchors: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LiveSessionMeta {
    session_id: String,
    pid: u32,
    socket: String,
    updated_at: Option<String>,
    #[serde(default)]
    activity: Option<String>,
    // Older registrations may only supply liveness for a saved session.
    cwd: Option<String>,
    title: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    created_at: Option<String>,
    tokens: Option<u64>,
    context_window: Option<u64>,
    message_count: Option<usize>,
    total_cost: Option<f64>,
    parent_session_id: Option<String>,
    subagent_access: Option<String>,
    #[cfg(feature = "subagents")]
    subagents_enabled: Option<bool>,
}

impl LiveSessionMeta {
    fn board_record(&self) -> Option<StoredBoardSession> {
        let cwd = self.cwd.as_ref().filter(|cwd| !cwd.is_empty())?;
        Some(StoredBoardSession {
            id: self.session_id.clone(),
            name: self.title.clone().unwrap_or_default(),
            working_dir: cwd.clone(),
            model: self.model.clone().unwrap_or_default(),
            provider: self.provider.clone().unwrap_or_default(),
            parent_session_id: self.parent_session_id.clone(),
            subagent_access: self.subagent_access.clone(),
            #[cfg(feature = "subagents")]
            subagents_enabled: self.subagents_enabled,
            created_at: self.created_at.clone().unwrap_or_default(),
            updated_at: self.updated_at.clone().unwrap_or_default(),
            total_cost: self.total_cost.unwrap_or_default(),
            total_estimated_tokens: self.tokens.unwrap_or_default(),
            context_window: self.context_window.unwrap_or_default(),
            calibrated_tokens: 0,
            calibrated_msg_count: 0,
            messages: BoardMessages {
                count: self.message_count.unwrap_or_default(),
                ..Default::default()
            },
        })
    }
}

pub fn print_json(filters: &crate::cli::BoardListArgs) -> anyhow::Result<()> {
    anyhow::ensure!(
        !filters
            .session
            .as_deref()
            .is_some_and(|id| id.trim().is_empty()),
        "session filter must not be empty"
    );
    let repo = filters
        .repo
        .as_deref()
        .map(|path| {
            git_session_info(path)
                .map(|git| git.repo)
                .with_context(|| format!("not a Git worktree: {}", path.display()))
        })
        .transpose()?;
    let path = filters
        .path
        .as_deref()
        .map(|path| -> anyhow::Result<PathBuf> {
            let path = path
                .canonicalize()
                .with_context(|| format!("workspace does not exist: {}", path.display()))?;
            anyhow::ensure!(
                path.is_dir(),
                "workspace must be a directory: {}",
                path.display()
            );
            Ok(path)
        })
        .transpose()?;
    let snapshot = filter_board(
        collect_board()?,
        repo.as_deref(),
        path.as_deref(),
        filters.session.as_deref(),
        filters.alive,
    );
    if filters.summary {
        println!("{}", board_summary(&snapshot));
    } else {
        println!("{}", serde_json::to_string(&snapshot)?);
    }
    Ok(())
}

fn filter_board(
    mut snapshot: BoardSnapshot,
    repo: Option<&Path>,
    path: Option<&Path>,
    session: Option<&str>,
    alive: bool,
) -> BoardSnapshot {
    if repo.is_none() && path.is_none() && session.is_none() && !alive {
        return snapshot;
    }
    let matches = |entry: &BoardSession| {
        session.is_none_or(|prefix| entry.id.starts_with(prefix)) && (!alive || entry.alive)
    };
    snapshot.projects.retain_mut(|project| {
        if repo.is_some_and(|repo| project.repo != repo) {
            return false;
        }
        project.worktrees.retain_mut(|worktree| {
            if path.is_some_and(|path| worktree.path != path) {
                return false;
            }
            worktree.sessions.retain(&matches);
            worktree.alive = worktree.sessions.iter().any(|entry| entry.alive);
            (session.is_none() && !alive) || !worktree.sessions.is_empty()
        });
        project.alive = project.worktrees.iter().any(|worktree| worktree.alive);
        project.updated_at = project
            .worktrees
            .iter()
            .flat_map(|worktree| &worktree.sessions)
            .map(|entry| entry.updated_at.as_str())
            .max()
            .unwrap_or_default()
            .into();
        !project.worktrees.is_empty()
    });
    let filter_workspace = |workspace: &mut BoardLooseWorkspace| {
        if repo.is_some() || path.is_some_and(|path| workspace.path != path) {
            return false;
        }
        workspace.sessions.retain(&matches);
        workspace.alive = workspace.sessions.iter().any(|entry| entry.alive);
        workspace.updated_at = workspace
            .sessions
            .iter()
            .map(|entry| entry.updated_at.as_str())
            .max()
            .unwrap_or_default()
            .into();
        !workspace.sessions.is_empty()
    };
    snapshot.loose_workspaces.retain_mut(filter_workspace);
    snapshot.missing_directories.retain_mut(filter_workspace);
    let selected: HashSet<_> = snapshot
        .projects
        .iter()
        .flat_map(|project| &project.worktrees)
        .flat_map(|worktree| &worktree.sessions)
        .chain(
            snapshot
                .loose_workspaces
                .iter()
                .flat_map(|workspace| &workspace.sessions),
        )
        .chain(
            snapshot
                .missing_directories
                .iter()
                .flat_map(|group| &group.sessions),
        )
        .map(|entry| entry.id.as_str())
        .collect();
    snapshot
        .needs_attention
        .retain(|entry| selected.contains(entry.id.as_str()));
    sort_projects(&mut snapshot.projects);
    sort_loose_workspaces(&mut snapshot.loose_workspaces);
    snapshot
}

fn workspace_summary(path: &Path, sessions: &[BoardSession]) -> serde_json::Value {
    let alive = sessions.iter().filter(|session| session.alive).count();
    serde_json::json!({
        "path": path, "alive": alive > 0,
        "session_count": sessions.len(), "alive_session_count": alive,
    })
}

fn board_summary(snapshot: &BoardSnapshot) -> serde_json::Value {
    let worktrees: Vec<_> = snapshot
        .projects
        .iter()
        .flat_map(|project| &project.worktrees)
        .collect();
    let sessions: Vec<_> = worktrees
        .iter()
        .flat_map(|worktree| &worktree.sessions)
        .chain(
            snapshot
                .loose_workspaces
                .iter()
                .flat_map(|workspace| &workspace.sessions),
        )
        .chain(
            snapshot
                .missing_directories
                .iter()
                .flat_map(|group| &group.sessions),
        )
        .collect();
    let projects: Vec<_> = snapshot
        .projects
        .iter()
        .map(|project| {
            let worktrees: Vec<_> = project
                .worktrees
                .iter()
                .map(|worktree| {
                    let mut row = workspace_summary(&worktree.path, &worktree.sessions);
                    row["branch"] = worktree.branch.clone().into();
                    row["description"] = worktree.description.clone().into();
                    row
                })
                .collect();
            serde_json::json!({
                "name": project.name, "path": project.path, "repo": project.repo,
                "alive": project.alive, "updated_at": project.updated_at, "worktrees": worktrees,
            })
        })
        .collect();
    let loose: Vec<_> = snapshot
        .loose_workspaces
        .iter()
        .map(|workspace| workspace_summary(&workspace.path, &workspace.sessions))
        .collect();
    let missing: Vec<_> = snapshot
        .missing_directories
        .iter()
        .map(|group| workspace_summary(&group.path, &group.sessions))
        .collect();
    serde_json::json!({
        "provider": snapshot.provider, "model": snapshot.model,
        "subagent_provider": snapshot.subagent_provider, "subagent_model": snapshot.subagent_model,
        "subagent_models": snapshot.subagent_models, "subagents_enabled": snapshot.subagents_enabled,
        "counts": {
            "projects": projects.len(), "workspaces": worktrees.len() + loose.len(),
            "sessions": sessions.len(), "alive_sessions": sessions.iter().filter(|session| session.alive).count(),
            "needs_attention": snapshot.needs_attention.len(),
        },
        "projects": projects, "loose_workspaces": loose, "missing_directories": missing,
    })
}

pub async fn print_board() -> anyhow::Result<()> {
    let cfg = config::load_global()?;
    let (provider, ..) = board_defaults(&cfg);
    crate::model_discovery::prepare_capabilities(&provider, None, &cfg).await;
    let snapshot = collect_board()?;
    let hosts = cfg
        .board
        .iter()
        .flat_map(|board| board.hosts())
        .map(sexp_quote)
        .collect::<Vec<_>>();
    #[cfg(unix)]
    let tracks = track_fields(&cfg);
    #[cfg(not(unix))]
    let tracks = String::new();
    println!("{}", board_to_sexp(&snapshot, &hosts, &tracks));
    Ok(())
}

// Include tracks in the existing machine snapshot. Do not fetch a second
// machine here: only the local Emacs client may select a remote snapshot.
#[cfg(unix)]
fn track_fields(cfg: &Config) -> String {
    use crate::extras::tracks;
    if let Some(host) = tracks::host(cfg) {
        return format!(" :agent-host {}", sexp_quote(host));
    }
    match tracks::store::Store::read() {
        Ok(store) => format!(
            " :tracks-json {}",
            sexp_quote(&serde_json::json!(store.tracks).to_string())
        ),
        Err(error) => format!(" :tracks-error {}", sexp_quote(&error.to_string())),
    }
}

pub fn relink(
    old: &Path,
    new: &Path,
    tree: bool,
    expect_count: Option<usize>,
) -> anyhow::Result<usize> {
    relink_saved(old, new, tree, expect_count, stop_relink_sessions)
}

#[cfg(unix)]
fn stop_relink_sessions(ids: &[&str]) -> anyhow::Result<()> {
    use std::time::{Duration, Instant};

    let live = live_sessions_by_id()?;
    for id in ids {
        let Some(meta) = live.get(*id) else { continue };
        let socket = Path::new(&meta.socket);
        if !socket_alive(socket) {
            continue;
        }
        anyhow::ensure!(
            meta.pid > 1 && meta.pid != std::process::id(),
            "invalid process ID for session {id}"
        );
        let status = Command::new("kill")
            .args(["-TERM", &meta.pid.to_string()])
            .status()
            .with_context(|| format!("could not stop session {id}"))?;
        anyhow::ensure!(
            status.success() || !socket_alive(socket),
            "could not stop session {id}"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while socket_alive(socket) {
            anyhow::ensure!(
                Instant::now() < deadline,
                "session {id} did not stop; no paths were changed"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn stop_relink_sessions(_: &[&str]) -> anyhow::Result<()> {
    Ok(())
}

fn relink_saved(
    old: &Path,
    new: &Path,
    tree: bool,
    expect_count: Option<usize>,
    stop_sessions: impl FnOnce(&[&str]) -> anyhow::Result<()>,
) -> anyhow::Result<usize> {
    anyhow::ensure!(
        old.is_absolute() && !old.is_dir(),
        "source must be a missing absolute directory"
    );
    let new = new
        .canonicalize()
        .context("cannot resolve destination directory")?;
    anyhow::ensure!(new.is_dir(), "destination must be a directory");
    let sessions: Vec<StoredBoardSession> = storage::read_session_records()?;
    let mut changes = Vec::new();
    for session in sessions {
        let dir = Path::new(&session.working_dir);
        let Ok(relative) = dir.strip_prefix(old) else {
            continue;
        };
        if (!tree && !relative.as_os_str().is_empty()) || dir.is_dir() {
            continue;
        }
        anyhow::ensure!(
            relative
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
            "invalid saved subdirectory: {}",
            dir.display()
        );
        let target = if relative.as_os_str().is_empty() {
            new.clone()
        } else {
            new.join(relative)
        };
        anyhow::ensure!(
            target.is_dir(),
            "destination directory does not exist: {}",
            target.display()
        );
        let target = target.to_str().context("destination path is not UTF-8")?;
        changes.push((session.id, session.working_dir, target.to_owned()));
    }
    anyhow::ensure!(
        !changes.is_empty(),
        "no saved sessions match {}",
        old.display()
    );
    anyhow::ensure!(
        expect_count.is_none_or(|count| count == changes.len()),
        "the session count changed; refresh and try again"
    );
    stop_sessions(
        &changes
            .iter()
            .map(|(id, _, _)| id.as_str())
            .collect::<Vec<_>>(),
    )?;

    // Read again after stopping the processes so their last writes are retained.
    let mut updates = Vec::new();
    for (id, saved_dir, target) in changes {
        let path = storage::session_path(&id);
        let original = std::fs::read(&path)?;
        let mut record: serde_json::Value = serde_json::from_slice(&original)?;
        anyhow::ensure!(
            record["id"].as_str() == Some(id.as_str())
                && record["working_dir"].as_str() == Some(saved_dir.as_str()),
            "session {id} changed; refresh and try again"
        );
        record["working_dir"] = target.into();
        updates.push((id, path, original, serde_json::to_vec_pretty(&record)?));
    }
    let count = updates.len();
    for (index, (id, path, original, contents)) in updates.into_iter().enumerate() {
        (|| -> anyhow::Result<()> {
            anyhow::ensure!(
                std::fs::read(&path)? == original,
                "session changed; refresh and try again"
            );
            storage::atomic_write(&path, &contents)
        })()
        .with_context(|| {
            format!("could not relink session {id}; {index} earlier sessions were relinked")
        })?;
    }
    Ok(count)
}

fn collect_board() -> anyhow::Result<BoardSnapshot> {
    let live = live_sessions_by_id()?;
    let mut snapshot = collect_board_from(live, storage::read_session_records()?)?;
    snapshot.linger = linger_state();
    Ok(snapshot)
}

/// Ask systemd whether this account's user manager outlives its login sessions.
/// Unknown when systemd cannot answer: the board then says nothing.
#[cfg(unix)]
fn linger_state() -> Option<LingerState> {
    let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata("/proc/self").ok()?);
    let output = Command::new("loginctl")
        .args([
            "show-user",
            &uid.to_string(),
            "--property=Name",
            "--property=Linger",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_linger(&String::from_utf8(output.stdout).ok()?)
}

#[cfg(not(unix))]
fn linger_state() -> Option<LingerState> {
    None
}

#[cfg_attr(not(unix), allow(dead_code))]
fn parse_linger(output: &str) -> Option<LingerState> {
    let (mut user, mut enabled) = (None, None);
    for line in output.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("Name=") {
            user = Some(value.to_string());
        } else if let Some(value) = line.strip_prefix("Linger=") {
            enabled = match value {
                "yes" => Some(true),
                "no" => Some(false),
                _ => None,
            };
        }
    }
    Some(LingerState {
        user: user?,
        enabled: enabled?,
    })
}

fn collect_board_from(
    live: HashMap<String, LiveSessionMeta>,
    saved: Vec<StoredBoardSession>,
) -> anyhow::Result<BoardSnapshot> {
    // A rename during read_dir can hide a file or return the same ID twice.
    // Recover missing live IDs before grouping subagents and worktrees.
    let mut sessions: HashMap<_, _> = saved
        .into_iter()
        .map(|session| (session.id.clone(), session))
        .collect();
    for (id, meta) in &live {
        if sessions.contains_key(id) {
            continue;
        }
        let saved = std::fs::read(storage::session_path(id))
            .ok()
            .and_then(|data| serde_json::from_slice::<StoredBoardSession>(&data).ok())
            .filter(|session| session.id == *id);
        if let Some(session) = saved.or_else(|| meta.board_record()) {
            sessions.insert(id.clone(), session);
        }
    }

    let cfg = config::load_global()?;
    let (provider, model, subagent_provider, subagent_model, subagent_models) =
        board_defaults(&cfg);
    let subagent_workspaces = sessions
        .values()
        .filter(|session| owns_subagent_workspace(session))
        .map(|session| {
            let dir = Path::new(session.working_dir.as_str());
            git_session_info(dir)
                .map(|git| git.worktree)
                .unwrap_or_else(|| workspace_path(dir))
        })
        .collect::<HashSet<_>>();
    let mut git_directories = HashMap::new();
    let attention = crate::extras::emacs_attention::list()?;
    let mut needs_attention = Vec::new();
    let mut projects: HashMap<PathBuf, ProjectBuilder> = HashMap::new();
    let mut loose: HashMap<PathBuf, Vec<BoardSession>> = HashMap::new();

    let mut missing = HashMap::<PathBuf, Vec<BoardSession>>::new();
    for session in sessions.values() {
        let saved_dir = Path::new(&session.working_dir);
        let live_meta = live.get(&session.id);
        if !session_directory_exists(saved_dir) {
            missing
                .entry(saved_dir.into())
                .or_default()
                .push(board_session(session, live_meta));
            continue;
        }
        let dir = session
            .parent_session_id
            .as_ref()
            .and_then(|parent| sessions.get(parent))
            .map(|parent| parent.working_dir.as_str())
            .unwrap_or(session.working_dir.as_str());
        let dir = Path::new(dir);
        let dir = if session_directory_exists(dir) {
            dir
        } else {
            saved_dir
        };
        let board_session = board_session(session, live_meta);
        if attention.contains(session.id.as_str()) {
            needs_attention.push(board_session.clone());
        }
        let Some(git) = git_directories
            .entry(dir.to_path_buf())
            .or_insert_with(|| git_session_info(dir))
            .as_ref()
        else {
            loose
                .entry(workspace_path(dir))
                .or_default()
                .push(board_session);
            continue;
        };
        let builder = projects
            .entry(git.repo.clone())
            .or_insert_with(|| ProjectBuilder {
                repo: git.repo.clone(),
                project_path: git.project_path.clone(),
                sessions: HashMap::new(),
                anchors: Vec::new(),
            });
        builder.anchors.push(git.worktree.clone());
        builder
            .sessions
            .entry(git.worktree.clone())
            .or_default()
            .push(board_session);
    }

    let mut projects = projects
        .into_values()
        .map(|builder| project_from_builder(builder, &subagent_workspaces))
        .collect::<Vec<_>>();
    sort_projects(&mut projects);
    let loose_workspaces = workspace_groups(loose);
    let missing_directories = workspace_groups(missing);
    sort_sessions(&mut needs_attention);
    #[cfg(feature = "subagents")]
    let subagents_enabled = cfg.task_enabled.unwrap_or(true);
    #[cfg(not(feature = "subagents"))]
    let subagents_enabled = false;
    let reasoning_effort =
        config::resolve_reasoning_effort(&crate::cli::Cli::default(), &cfg, &provider, &model)
            .map(|effort| effort.to_string());
    let reasoning_efforts = crate::provider::supported_reasoning_efforts(&provider, &model);
    Ok(BoardSnapshot {
        provider,
        model,
        reasoning_effort,
        reasoning_efforts,
        subagent_provider,
        subagent_model,
        subagent_models,
        subagents_enabled,
        needs_attention,
        projects,
        loose_workspaces,
        missing_directories,
        linger: None,
    })
}

fn workspace_groups(groups: HashMap<PathBuf, Vec<BoardSession>>) -> Vec<BoardLooseWorkspace> {
    let mut loose_workspaces = groups
        .into_iter()
        .map(|(path, mut sessions)| {
            sort_sessions(&mut sessions);
            let alive = sessions.iter().any(|session| session.alive);
            let updated_at = sessions
                .iter()
                .map(|session| session.updated_at.as_str())
                .max()
                .unwrap_or_default()
                .to_string();
            BoardLooseWorkspace {
                path,
                alive,
                updated_at,
                sessions,
            }
        })
        .collect::<Vec<_>>();
    sort_loose_workspaces(&mut loose_workspaces);
    loose_workspaces
}

fn board_defaults(cfg: &Config) -> (String, String, String, String, Vec<String>) {
    let provider = config::commands::default_provider_name(cfg);
    let model = cfg
        .model
        .as_ref()
        .map(ToString::to_string)
        .or_else(|| {
            crate::provider::default_model_for_provider(&provider, cfg).map(|(model, _)| model)
        })
        .unwrap_or_else(|| "model".to_string());
    #[cfg(feature = "subagents")]
    let subagent_provider = cfg
        .subagent_provider
        .as_ref()
        .map(|provider| config::commands::canonical_provider_name(provider))
        .unwrap_or_else(|| provider.clone());
    #[cfg(not(feature = "subagents"))]
    let subagent_provider = provider.clone();
    #[cfg(feature = "subagents")]
    let subagent_model = cfg
        .subagent_models
        .as_ref()
        .and_then(|models| models.first())
        .or(cfg.subagent_model.as_ref())
        .map(ToString::to_string)
        .or_else(|| {
            crate::provider::default_model_for_provider(&subagent_provider, cfg)
                .map(|(model, _)| model)
        })
        .unwrap_or_else(|| model.clone());
    #[cfg(not(feature = "subagents"))]
    let subagent_model = model.clone();
    #[cfg(feature = "subagents")]
    let subagent_models = cfg
        .subagent_models
        .as_ref()
        .filter(|models| !models.is_empty())
        .map(|models| models.iter().map(ToString::to_string).collect())
        .unwrap_or_else(|| vec![subagent_model.clone()]);
    #[cfg(not(feature = "subagents"))]
    let subagent_models = vec![subagent_model.clone()];

    (
        provider,
        model,
        subagent_provider,
        subagent_model,
        subagent_models,
    )
}

fn session_directory_exists(dir: &Path) -> bool {
    dir.is_dir()
}

fn workspace_path(dir: &Path) -> PathBuf {
    canonicalize_existing(dir).unwrap_or_else(|| dir.to_path_buf())
}

fn owns_subagent_workspace(session: &StoredBoardSession) -> bool {
    if session.parent_session_id.is_none()
        || session.subagent_access.as_deref() != Some("write")
        || uuid::Uuid::parse_str(&session.id).is_err()
    {
        return false;
    }
    // Shared-workspace children do not own the parent's worktree. Only hide
    // snapshots stored in the child's dedicated workspace directory.
    let isolated = storage::data_dir()
        .join("subagents")
        .join(&session.id)
        .join("workspace");
    workspace_path(Path::new(&session.working_dir)).starts_with(workspace_path(&isolated))
}

fn project_from_builder(
    builder: ProjectBuilder,
    hidden_worktrees: &HashSet<PathBuf>,
) -> BoardProject {
    let mut worktrees = builder
        .anchors
        .first()
        .and_then(|anchor| list_git_worktrees(anchor).ok())
        .filter(|worktrees| !worktrees.is_empty())
        .unwrap_or_else(|| {
            builder
                .sessions
                .keys()
                .map(|path| GitWorktree {
                    path: path.clone(),
                    branch: current_branch(path).unwrap_or_default(),
                    detached: false,
                })
                .collect()
        });

    for session_path in builder.sessions.keys() {
        if !worktrees
            .iter()
            .any(|worktree| worktree.path == *session_path)
            && session_path.exists()
        {
            worktrees.push(GitWorktree {
                path: session_path.clone(),
                branch: current_branch(session_path).unwrap_or_default(),
                detached: false,
            });
        }
    }

    let mut worktrees = worktrees
        .into_iter()
        .filter(|worktree| {
            worktree.path.exists() && !hidden_worktrees.contains(&workspace_path(&worktree.path))
        })
        .map(|worktree| {
            let mut sessions = builder
                .sessions
                .get(&worktree.path)
                .cloned()
                .unwrap_or_default();
            sort_sessions(&mut sessions);
            let branch = if worktree.detached && worktree.branch.is_empty() {
                "detached".to_string()
            } else {
                worktree.branch
            };
            let description = if branch.is_empty() || branch == "detached" {
                String::new()
            } else {
                branch_description(&worktree.path, &branch).unwrap_or_default()
            };
            let alive = sessions.iter().any(|session| session.alive);
            BoardWorktree {
                path: worktree.path,
                branch,
                description,
                alive,
                sessions,
            }
        })
        .collect::<Vec<_>>();
    sort_worktrees(&mut worktrees);

    let alive = worktrees.iter().any(|worktree| worktree.alive);
    let updated_at = worktrees
        .iter()
        .flat_map(|worktree| worktree.sessions.iter())
        .map(|session| session.updated_at.as_str())
        .max()
        .unwrap_or_default()
        .to_string();

    BoardProject {
        name: project_name(&builder.project_path),
        path: builder.project_path,
        repo: builder.repo,
        alive,
        updated_at,
        worktrees,
    }
}

fn board_session(session: &StoredBoardSession, live: Option<&LiveSessionMeta>) -> BoardSession {
    #[cfg(feature = "subagents")]
    let subagents_enabled = session.subagents_enabled.unwrap_or(true);
    #[cfg(not(feature = "subagents"))]
    let subagents_enabled = false;
    BoardSession {
        id: session.id.to_string(),
        title: if session.name.is_empty() {
            session
                .messages
                .title
                .clone()
                .unwrap_or_else(|| "untitled".to_string())
        } else {
            session.name.clone()
        },
        cwd: session.working_dir.to_string(),
        model: session.model.to_string(),
        provider: session.provider.to_string(),
        parent_session_id: session.parent_session_id.clone(),
        subagent_access: session.subagent_access.clone(),
        subagents_enabled,
        created_at: session.created_at.to_string(),
        updated_at: live
            .and_then(|meta| meta.updated_at.clone())
            .unwrap_or_else(|| session.updated_at.to_string()),
        message_count: session.messages.count,
        tokens: session.messages.tokens.unwrap_or_else(|| {
            if session.calibrated_tokens > 0
                && session.calibrated_msg_count == session.messages.count
            {
                session.calibrated_tokens
            } else {
                session.total_estimated_tokens
            }
        }),
        context_window: session.context_window,
        cost: session.total_cost,
        alive: live.is_some(),
        activity: live.and_then(|meta| meta.activity.clone()),
        pid: live.map(|meta| meta.pid),
        socket: live.map(|meta| meta.socket.clone()),
    }
}

fn git_session_info(dir: &Path) -> Option<GitSessionInfo> {
    if !dir.exists() {
        return None;
    }
    let worktree = git_output(dir, &["rev-parse", "--show-toplevel"]).ok()?;
    let worktree = resolve_git_path(dir, worktree.trim()).ok()?;
    let common = git_output(&worktree, &["rev-parse", "--git-common-dir"]).ok()?;
    let repo = resolve_git_path(&worktree, common.trim()).ok()?;
    let project_path = project_path_from_repo(&repo);
    Some(GitSessionInfo {
        repo,
        project_path,
        worktree,
    })
}

fn list_git_worktrees(anchor: &Path) -> anyhow::Result<Vec<GitWorktree>> {
    let output = git_output(anchor, &["worktree", "list", "--porcelain"])?;
    let mut worktrees = parse_worktree_porcelain(&output)
        .into_iter()
        .filter_map(|mut worktree| {
            worktree.path = canonicalize_existing(&worktree.path)?;
            Some(worktree)
        })
        .collect::<Vec<_>>();
    worktrees.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(worktrees)
}

fn parse_worktree_porcelain(output: &str) -> Vec<GitWorktree> {
    let mut worktrees = Vec::new();
    let mut current: Option<GitWorktree> = None;

    for line in output.lines() {
        if line.is_empty() {
            push_worktree(&mut worktrees, &mut current);
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            push_worktree(&mut worktrees, &mut current);
            current = Some(GitWorktree {
                path: PathBuf::from(path),
                branch: String::new(),
                detached: false,
            });
        } else if let Some(branch) = line.strip_prefix("branch ") {
            if let Some(worktree) = &mut current {
                worktree.branch = branch_name(branch);
            }
        } else if line == "detached" {
            if let Some(worktree) = &mut current {
                worktree.detached = true;
            }
        }
    }
    push_worktree(&mut worktrees, &mut current);
    worktrees
}

fn push_worktree(worktrees: &mut Vec<GitWorktree>, current: &mut Option<GitWorktree>) {
    if let Some(worktree) = current.take() {
        worktrees.push(worktree);
    }
}

fn git_output(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .with_context(|| format!("failed to run git in {}", dir.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "git {:?} failed in {}: {}",
            args,
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn current_branch(path: &Path) -> Option<String> {
    let output = git_output(path, &["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
    let branch = output.trim();
    if branch.is_empty() || branch == "HEAD" {
        None
    } else {
        Some(branch.to_string())
    }
}

fn branch_description(path: &Path, branch: &str) -> Option<String> {
    let key = format!("branch.{}.description", branch);
    let output = git_output(path, &["config", "--get", &key]).ok()?;
    let description = output.trim();
    if description.is_empty() {
        None
    } else {
        Some(description.to_string())
    }
}

fn resolve_git_path(base: &Path, value: &str) -> anyhow::Result<PathBuf> {
    let path = Path::new(value);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    path.canonicalize()
        .with_context(|| format!("failed to resolve git path {}", path.display()))
}

fn canonicalize_existing(path: &Path) -> Option<PathBuf> {
    path.canonicalize().ok()
}

fn project_path_from_repo(repo: &Path) -> PathBuf {
    if repo.file_name().is_some_and(|name| name == ".git")
        && let Some(parent) = repo.parent()
    {
        return parent.to_path_buf();
    }
    repo.to_path_buf()
}

fn branch_name(refname: &str) -> String {
    refname
        .strip_prefix("refs/heads/")
        .unwrap_or(refname)
        .to_string()
}

fn project_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

fn sort_projects(projects: &mut [BoardProject]) {
    for project in projects.iter_mut() {
        sort_worktrees(&mut project.worktrees);
        project.alive = project.worktrees.iter().any(|worktree| worktree.alive);
    }
    projects.sort_by(|a, b| {
        b.alive
            .cmp(&a.alive)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.path.cmp(&b.path))
    });
}

fn sort_worktrees(worktrees: &mut [BoardWorktree]) {
    for worktree in worktrees.iter_mut() {
        sort_sessions(&mut worktree.sessions);
        worktree.alive = worktree.sessions.iter().any(|session| session.alive);
    }
    worktrees.sort_by(|a, b| {
        b.alive
            .cmp(&a.alive)
            .then_with(|| b.sessions.len().cmp(&a.sessions.len()))
            .then_with(|| a.path.cmp(&b.path))
    });
}

fn sort_sessions(sessions: &mut [BoardSession]) {
    sessions.sort_by(|a, b| {
        b.alive
            .cmp(&a.alive)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn sort_loose_workspaces(workspaces: &mut [BoardLooseWorkspace]) {
    for workspace in workspaces.iter_mut() {
        sort_sessions(&mut workspace.sessions);
        workspace.alive = workspace.sessions.iter().any(|session| session.alive);
    }
    workspaces.sort_by(|a, b| {
        b.alive
            .cmp(&a.alive)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.path.cmp(&b.path))
    });
}

fn live_sessions_by_id() -> anyhow::Result<HashMap<String, LiveSessionMeta>> {
    Ok(list_live_session_metas()?
        .into_iter()
        .map(|meta| (meta.session_id.clone(), meta))
        .collect())
}

#[cfg(unix)]
fn list_live_session_metas() -> anyhow::Result<Vec<LiveSessionMeta>> {
    list_live_sessions_in(&sessions_root())
}

#[cfg(unix)]
fn list_live_sessions_in(root: &Path) -> anyhow::Result<Vec<LiveSessionMeta>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut metas = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let socket = path.join("sock");
        if !socket_alive(&socket) {
            let _ = std::fs::remove_dir_all(&path);
            continue;
        }
        let Ok(json) = std::fs::read_to_string(path.join("meta.json")) else {
            continue;
        };
        if let Ok(meta) = serde_json::from_str::<LiveSessionMeta>(&json)
            && path.file_name().and_then(|s| s.to_str()) == Some(meta.session_id.as_str())
            && Path::new(&meta.socket) == socket
        {
            metas.push(meta);
        }
    }
    Ok(metas)
}

#[cfg(not(unix))]
fn list_live_session_metas() -> anyhow::Result<Vec<LiveSessionMeta>> {
    Ok(Vec::new())
}

#[cfg(unix)]
fn runtime_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("ZS_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("zerostack");
    }
    storage::data_dir().join("runtime")
}

#[cfg(unix)]
fn sessions_root() -> PathBuf {
    runtime_root().join("sessions")
}

#[cfg(unix)]
fn socket_alive(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

fn board_to_sexp(snapshot: &BoardSnapshot, hosts: &[String], tracks: &str) -> String {
    let remotes = if hosts.is_empty() {
        String::new()
    } else {
        format!(" :ssh-hosts ({})", hosts.join(" "))
    };
    let linger = match &snapshot.linger {
        Some(state) => format!(
            " :linger {} :linger-user {}",
            if state.enabled { "on" } else { "off" },
            sexp_quote(&state.user)
        ),
        None => String::new(),
    };
    format!(
        "(zerostack-board :version 1{remotes}{linger} :provider {} :model {} :reasoning-effort {} :reasoning-efforts ({}) :subagent-provider {} :subagent-model {} :subagent-models ({}) :subagents-enabled {} :needs-attention ({}) :projects ({}) :loose-workspaces ({}) :missing-directories ({}){tracks})",
        sexp_quote(&snapshot.provider),
        sexp_quote(&snapshot.model),
        snapshot
            .reasoning_effort
            .as_deref()
            .map(sexp_quote)
            .unwrap_or_else(|| "nil".into()),
        snapshot
            .reasoning_efforts
            .iter()
            .map(|effort| sexp_quote(effort))
            .collect::<Vec<_>>()
            .join(" "),
        sexp_quote(&snapshot.subagent_provider),
        sexp_quote(&snapshot.subagent_model),
        snapshot
            .subagent_models
            .iter()
            .map(|model| sexp_quote(model))
            .collect::<Vec<_>>()
            .join(" "),
        sexp_bool(snapshot.subagents_enabled),
        snapshot
            .needs_attention
            .iter()
            .map(session_to_sexp)
            .collect::<Vec<_>>()
            .join(" "),
        snapshot
            .projects
            .iter()
            .map(project_to_sexp)
            .collect::<Vec<_>>()
            .join(" "),
        snapshot
            .loose_workspaces
            .iter()
            .map(loose_workspace_to_sexp)
            .collect::<Vec<_>>()
            .join(" "),
        snapshot
            .missing_directories
            .iter()
            .map(loose_workspace_to_sexp)
            .collect::<Vec<_>>()
            .join(" ")
    )
}

fn loose_workspace_to_sexp(workspace: &BoardLooseWorkspace) -> String {
    format!(
        "(:path {} :alive {} :updated-at {} :sessions ({}))",
        sexp_quote_path(&workspace.path),
        sexp_bool(workspace.alive),
        sexp_quote(&workspace.updated_at),
        workspace
            .sessions
            .iter()
            .map(session_to_sexp)
            .collect::<Vec<_>>()
            .join(" ")
    )
}

fn project_to_sexp(project: &BoardProject) -> String {
    format!(
        "(:name {} :path {} :repo {} :alive {} :updated-at {} :worktrees ({}))",
        sexp_quote(&project.name),
        sexp_quote_path(&project.path),
        sexp_quote_path(&project.repo),
        sexp_bool(project.alive),
        sexp_quote(&project.updated_at),
        project
            .worktrees
            .iter()
            .map(worktree_to_sexp)
            .collect::<Vec<_>>()
            .join(" ")
    )
}

fn worktree_to_sexp(worktree: &BoardWorktree) -> String {
    format!(
        "(:path {} :branch {} :description {} :alive {} :sessions ({}))",
        sexp_quote_path(&worktree.path),
        sexp_quote(&worktree.branch),
        sexp_quote(&worktree.description),
        sexp_bool(worktree.alive),
        worktree
            .sessions
            .iter()
            .map(session_to_sexp)
            .collect::<Vec<_>>()
            .join(" ")
    )
}

fn session_to_sexp(session: &BoardSession) -> String {
    format!(
        "(:id {} :short-id {} :title {} :cwd {} :model {} :provider {} :parent-session-id {} :subagent-access {} :subagents-enabled {} :created-at {} :updated-at {} :message-count {} :tokens {} :context-window {} :cost {:.6} :alive {} :pid {} :socket {} :activity {})",
        sexp_quote(&session.id),
        sexp_quote(short_id(&session.id)),
        sexp_quote(&session.title),
        sexp_quote(&session.cwd),
        sexp_quote(&session.model),
        sexp_quote(&session.provider),
        session
            .parent_session_id
            .as_deref()
            .map(sexp_quote)
            .unwrap_or_else(|| "nil".to_string()),
        session
            .subagent_access
            .as_deref()
            .map(sexp_quote)
            .unwrap_or_else(|| "nil".to_string()),
        sexp_bool(session.subagents_enabled),
        sexp_quote(&session.created_at),
        sexp_quote(&session.updated_at),
        session.message_count,
        session.tokens,
        session.context_window,
        session.cost,
        sexp_bool(session.alive),
        session
            .pid
            .map(|pid| pid.to_string())
            .unwrap_or_else(|| "nil".to_string()),
        session
            .socket
            .as_deref()
            .map(sexp_quote)
            .unwrap_or_else(|| "nil".to_string()),
        session
            .activity
            .as_deref()
            .map(sexp_quote)
            .unwrap_or_else(|| "nil".to_string()),
    )
}

fn sexp_quote_path(path: &Path) -> String {
    sexp_quote(&path.to_string_lossy())
}

fn sexp_bool(value: bool) -> &'static str {
    if value { "t" } else { "nil" }
}

fn sexp_quote(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_id_recovers_a_missed_save_without_duplicating_history() {
        let root = std::env::temp_dir().join(format!("zs-board-{}", uuid::Uuid::new_v4()));
        let previous = storage::set_test_data_dir(Some(root.join("data")));
        let mut stopped = crate::session::Session::new("test", "model", 1000);
        stopped.working_dir = root.to_str().unwrap().into();
        storage::save_session(&stopped).unwrap();
        let mut active = stopped.clone();
        active.id = uuid::Uuid::new_v4().to_string().into();
        active.add_message(MessageRole::User, "saved title");
        storage::save_session(&active).unwrap();
        let id = active.id.to_string();
        let meta = LiveSessionMeta {
            session_id: id.clone(),
            pid: 123,
            socket: "/tmp/sock".into(),
            activity: Some("running".into()),
            ..Default::default()
        };
        let live = HashMap::from([(id.clone(), meta)]);
        let scan = || storage::read_session_records::<StoredBoardSession>().unwrap();
        let expected = collect_board_from(live.clone(), scan()).unwrap();
        // Force both possible results of a concurrent replacement, independent of the filesystem.
        let mut missed = scan();
        missed.retain(|record| record.id != id);
        let mut repeated = scan();
        repeated.extend(scan());
        for records in [missed, repeated] {
            let board = collect_board_from(live.clone(), records).unwrap();
            assert_eq!(
                board_to_sexp(&board, &[], ""),
                board_to_sexp(&expected, &[], "")
            );
            let rows = &board.loose_workspaces[0].sessions;
            assert_eq!(rows.len(), 2);
            assert!(rows[0].alive);
            assert_eq!(rows[0].id, id);
            assert_eq!(rows[0].title, "saved title");
            assert_eq!(rows[0].message_count, 1);
            assert!(!rows[1].alive);
        }
        storage::set_test_data_dir(previous);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn registry_keeps_a_worktree_live_without_a_usable_save() {
        let root = std::env::temp_dir().join(format!("zs-{}", uuid::Uuid::new_v4()));
        let previous = storage::set_test_data_dir(Some(root.join("data")));
        let dir = root.join("runtime/live");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        let socket = dir.join("sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let mut meta = serde_json::json!({
            "session_id":"live", "pid":123, "socket":socket, "cwd":root,
            "title":"live only", "model":"model", "provider":"test", "activity":"idle",
            "tokens":34, "context_window":1000, "message_count":3, "total_cost":1.25
        });
        let register = |meta: &serde_json::Value| {
            std::fs::write(dir.join("meta.json"), serde_json::to_vec(meta).unwrap()).unwrap();
            list_live_sessions_in(dir.parent().unwrap()).unwrap()
        };
        let live = register(&meta).pop().unwrap();
        let path = storage::session_path("live");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let other = crate::session::Session::new("other", "model", 1000);
        for data in [
            None,
            Some("{".into()),
            Some(serde_json::to_string(&other).unwrap()),
        ] {
            if let Some(data) = data {
                std::fs::write(&path, data).unwrap();
            }
            let board =
                collect_board_from(HashMap::from([("live".into(), live.clone())]), vec![]).unwrap();
            let tree = &board.projects[0].worktrees[0];
            assert!(tree.alive);
            let row = &tree.sessions[0];
            assert_eq!(row.id, "live");
            assert_eq!(row.title, "live only");
            assert_eq!(row.socket.as_deref(), socket.to_str());
            assert_eq!(row.activity.as_deref(), Some("idle"));
            assert_eq!((row.message_count, row.tokens, row.cost), (3, 34, 1.25));
            assert_eq!(board_summary(&board)["counts"]["alive_sessions"], 1);
        }
        meta["session_id"] = "wrong".into();
        assert!(register(&meta).is_empty());
        meta["session_id"] = "live".into();
        meta["socket"] = "/wrong/sock".into();
        assert!(register(&meta).is_empty());
        storage::set_test_data_dir(previous);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn groups_and_relinks_missing_sessions() {
        let root = std::env::temp_dir().join(format!("zs-relink-{}", uuid::Uuid::new_v4()));
        let previous = storage::set_test_data_dir(Some(root.join("data")));
        let old = root.join("old");
        let new = root.join("new");
        let save = |dir: &Path| {
            let mut session = crate::session::Session::new("test", "model", 1000);
            session.working_dir = dir.to_str().unwrap().into();
            storage::save_session(&session).unwrap();
            session.id.to_string()
        };
        let a = save(&old);
        let b = save(&old);
        let child = save(&old.join("docs"));
        let sibling = save(&root.join("older"));
        let snapshot =
            collect_board_from(HashMap::new(), storage::read_session_records().unwrap()).unwrap();
        assert_eq!(snapshot.missing_directories.len(), 3);
        assert_eq!(
            snapshot
                .missing_directories
                .iter()
                .find(|g| g.path == old)
                .unwrap()
                .sessions
                .len(),
            2
        );
        let load = |id: &str| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(storage::session_path(id)).unwrap()).unwrap()
        };
        let original = load(&a);
        let idle = |_: &[&str]| Ok(());
        std::fs::create_dir_all(&new).unwrap();
        assert!(relink_saved(&old, &new, true, None, idle).is_err());
        assert!(relink_saved(&old, &new, false, Some(1), idle).is_err());
        assert!(
            relink_saved(&old, &new, false, Some(2), |_| anyhow::bail!("stop failed")).is_err()
        );
        assert_eq!(load(&a), original);
        assert_eq!(
            relink_saved(&old, &new, false, Some(2), |ids| {
                assert_eq!(
                    ids.iter().copied().collect::<HashSet<_>>(),
                    HashSet::from([a.as_str(), b.as_str()])
                );
                let mut latest = load(&b);
                latest["name"] = "Last saved before stop".into();
                std::fs::write(storage::session_path(&b), serde_json::to_vec(&latest)?)?;
                Ok(())
            })
            .unwrap(),
            2
        );
        assert_eq!(load(&b)["name"], "Last saved before stop");
        let mut expected = original;
        expected["working_dir"] = new.canonicalize().unwrap().to_str().unwrap().into();
        assert_eq!(load(&a), expected);
        assert_eq!(load(&b)["working_dir"], expected["working_dir"]);
        assert_eq!(
            load(&child)["working_dir"],
            old.join("docs").to_str().unwrap()
        );
        std::fs::create_dir_all(new.join("docs")).unwrap();
        assert_eq!(relink_saved(&old, &new, true, Some(1), idle).unwrap(), 1);
        assert_eq!(
            load(&child)["working_dir"],
            new.canonicalize().unwrap().join("docs").to_str().unwrap()
        );
        assert_eq!(
            load(&sibling)["working_dir"],
            root.join("older").to_str().unwrap()
        );
        storage::set_test_data_dir(previous);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn filter_fixture() -> BoardSnapshot {
        let entry = |id: &str, cwd: &str, alive| {
            let session = crate::session::Session::new("test", "model", 1000);
            let stored = serde_json::from_str::<StoredBoardSession>(
                &serde_json::to_string(&session).unwrap(),
            )
            .unwrap();
            let mut entry = board_session(&stored, None);
            entry.id = id.into();
            entry.cwd = cwd.into();
            entry.alive = alive;
            entry
        };
        let active = entry("aa1", "/p", true);
        let idle = entry("aa2", "/p", false);
        let loose = entry("cc1", "/loose", false);
        let worktree = |path: &str, sessions: Vec<BoardSession>| BoardWorktree {
            path: path.into(),
            branch: "task".into(),
            description: String::new(),
            alive: sessions.iter().any(|session| session.alive),
            sessions,
        };
        let project =
            |name: &str, path: &str, repo: &str, worktrees: Vec<BoardWorktree>| BoardProject {
                name: name.into(),
                path: path.into(),
                repo: repo.into(),
                alive: true,
                updated_at: String::new(),
                worktrees,
            };
        BoardSnapshot {
            provider: "test".into(),
            model: "model".into(),
            reasoning_effort: None,
            reasoning_efforts: vec![],
            subagent_provider: "test".into(),
            subagent_model: "model".into(),
            subagent_models: vec!["model".into()],
            subagents_enabled: false,
            needs_attention: vec![idle.clone(), loose.clone()],
            projects: vec![
                project(
                    "p",
                    "/p",
                    "/p/.git",
                    vec![
                        worktree("/p", vec![active, idle]),
                        worktree("/empty", vec![]),
                    ],
                ),
                project(
                    "q",
                    "/q",
                    "/q/.git",
                    vec![worktree("/q", vec![entry("bb1", "/q", true)])],
                ),
            ],
            missing_directories: vec![],
            linger: None,
            loose_workspaces: vec![BoardLooseWorkspace {
                path: "/loose".into(),
                alive: false,
                updated_at: String::new(),
                sessions: vec![loose],
            }],
        }
    }

    #[test]
    fn board_without_filters_preserves_the_full_snapshot() {
        let snapshot = filter_fixture();
        let expected = serde_json::to_value(&snapshot).unwrap();
        let actual = filter_board(snapshot, None, None, None, false);
        assert_eq!(serde_json::to_value(actual).unwrap(), expected);
    }

    #[test]
    fn board_filters_combine_and_prune_attention_and_empty_groups() {
        let result = filter_board(
            filter_fixture(),
            Some(Path::new("/p/.git")),
            Some(Path::new("/p")),
            Some("aa"),
            true,
        );
        assert_eq!(result.projects.len(), 1);
        assert_eq!(result.projects[0].worktrees.len(), 1);
        assert_eq!(result.projects[0].worktrees[0].sessions.len(), 1);
        assert_eq!(result.projects[0].worktrees[0].sessions[0].id, "aa1");
        assert!(result.loose_workspaces.is_empty());
        assert!(result.needs_attention.is_empty());
        let result = filter_board(filter_fixture(), None, None, Some("aa2"), false);
        assert!(!result.projects[0].alive);
        assert!(!result.projects[0].worktrees[0].alive);
        assert_eq!(result.needs_attention.len(), 1);
        assert_eq!(result.needs_attention[0].id, "aa2");
    }

    #[test]
    fn board_path_filter_matches_loose_and_empty_workspaces() {
        let result = filter_board(
            filter_fixture(),
            None,
            Some(Path::new("/loose")),
            None,
            false,
        );
        assert!(result.projects.is_empty());
        assert_eq!(result.loose_workspaces.len(), 1);
        assert_eq!(result.needs_attention.len(), 1);
        let result = filter_board(
            filter_fixture(),
            None,
            Some(Path::new("/empty")),
            None,
            false,
        );
        assert_eq!(result.projects[0].worktrees[0].path, Path::new("/empty"));
        assert!(result.projects[0].worktrees[0].sessions.is_empty());
    }

    #[test]
    fn board_repo_filter_keeps_empty_worktrees_but_not_other_repos() {
        let result = filter_board(
            filter_fixture(),
            Some(Path::new("/p/.git")),
            None,
            None,
            false,
        );
        assert_eq!(result.projects.len(), 1);
        assert_eq!(result.projects[0].worktrees.len(), 2);
        assert!(result.loose_workspaces.is_empty());
        assert_eq!(result.needs_attention.len(), 1);
    }

    #[test]
    fn board_summary_counts_sessions_once_without_session_details() {
        let mut snapshot = filter_fixture();
        snapshot.projects[0].worktrees[0].sessions[0].title = "x".repeat(10000);
        let summary = board_summary(&snapshot);
        assert_eq!(
            summary["counts"],
            serde_json::json!({
                "projects": 2, "workspaces": 4, "sessions": 4, "alive_sessions": 2, "needs_attention": 2,
            })
        );
        assert_eq!(summary["projects"][0]["worktrees"][0]["session_count"], 2);
        assert_eq!(
            summary["projects"][0]["worktrees"][0]["alive_session_count"],
            1
        );
        assert!(
            summary["projects"][0]["worktrees"][0]
                .get("sessions")
                .is_none()
        );
        assert!(summary.to_string().len() < serde_json::to_string(&snapshot).unwrap().len() / 3);
        let selected = filter_board(snapshot, None, None, None, true);
        assert_eq!(board_summary(&selected)["counts"]["sessions"], 2);
        assert_eq!(board_summary(&selected)["counts"]["needs_attention"], 0);
    }

    #[test]
    fn board_filters_with_no_matches_have_empty_counts() {
        for result in [
            filter_board(
                filter_fixture(),
                Some(Path::new("/missing")),
                None,
                None,
                false,
            ),
            filter_board(
                filter_fixture(),
                None,
                Some(Path::new("/missing")),
                None,
                false,
            ),
            filter_board(filter_fixture(), None, None, Some("missing"), false),
        ] {
            assert!(result.projects.is_empty());
            assert!(result.loose_workspaces.is_empty());
            assert!(result.needs_attention.is_empty());
            assert_eq!(board_summary(&result)["counts"]["sessions"], 0);
        }
    }

    fn assert_metadata_matches(session: &crate::session::Session) {
        let json = serde_json::to_string(session).unwrap();
        let stored = serde_json::from_str::<StoredBoardSession>(&json).unwrap();
        let board = board_session(&stored, None);
        assert_eq!(board.title, session.title());
        assert_eq!(board.tokens, session.effective_context_tokens());
        assert_eq!(board.message_count, session.messages.len());
        assert_eq!(board.id, session.id.as_str());
        assert_eq!(board.cwd, session.working_dir.as_str());
        assert_eq!(board.cost, session.total_cost);
        assert_eq!(board.context_window, session.context_window);
        assert_eq!(
            board.parent_session_id.as_deref(),
            session.parent_session_id.as_deref()
        );
        assert_eq!(
            board.subagent_access.as_deref(),
            session.subagent_access.as_deref()
        );
        #[cfg(feature = "subagents")]
        assert_eq!(
            board.subagents_enabled,
            session.subagents_enabled.unwrap_or(true)
        );
    }

    #[test]
    fn metadata_matches_full_session_titles_and_token_fallbacks() {
        let mut session = crate::session::Session::new("test", "model", 1000);
        assert_metadata_matches(&session);
        session.add_message(MessageRole::User, &"日本語\n\"\\".repeat(100));
        session.add_message(MessageRole::Assistant, &"large output".repeat(10000));
        assert_metadata_matches(&session);
        session.calibrated_tokens = 321;
        session.calibrated_msg_count = session.messages.len();
        assert_metadata_matches(&session);
        session.add_message(MessageRole::User, "latest title");
        assert_metadata_matches(&session);
        session.name = "explicit name".into();
        session.parent_session_id = Some("parent".into());
        session.subagent_access = Some("write".into());
        #[cfg(feature = "subagents")]
        {
            session.subagents_enabled = Some(false);
        }
        assert_metadata_matches(&session);
    }

    #[test]
    fn metadata_preserves_latest_nonzero_assistant_usage_and_live_state() {
        let mut session = crate::session::Session::new("test", "model", 1000);
        for tokens in [100, 250, 0] {
            session.add_message(MessageRole::Assistant, "reply");
            session.messages.last_mut().unwrap().provider_usage = Some(SessionTokenUsage {
                input_tokens: tokens,
                output_tokens: 10,
                ..Default::default()
            });
        }
        session.add_message(MessageRole::User, "question");
        session.messages.last_mut().unwrap().provider_usage = Some(SessionTokenUsage {
            input_tokens: 999,
            ..Default::default()
        });
        assert_metadata_matches(&session);
        let stored =
            serde_json::from_str::<StoredBoardSession>(&serde_json::to_string(&session).unwrap())
                .unwrap();
        let live = LiveSessionMeta {
            session_id: session.id.to_string(),
            pid: 123,
            socket: "/tmp/test.sock".into(),
            updated_at: Some("newer".into()),
            activity: Some("running".into()),
            ..Default::default()
        };
        let board = board_session(&stored, Some(&live));
        assert!(board.alive);
        assert_eq!(board.pid, Some(123));
        assert_eq!(board.socket.as_deref(), Some("/tmp/test.sock"));
        assert_eq!(board.updated_at, "newer");
    }

    #[test]
    fn activity_survives_board_serialization_and_legacy_is_unknown() {
        let session = crate::session::Session::new("test", "model", 1000);
        let stored =
            serde_json::from_str::<StoredBoardSession>(&serde_json::to_string(&session).unwrap())
                .unwrap();
        for activity in ["idle", "running", "waiting-permission"] {
            let live: LiveSessionMeta = serde_json::from_value(serde_json::json!({
                "session_id":session.id, "pid":123, "socket":"/tmp/sock", "activity":activity
            }))
            .unwrap();
            let board = board_session(&stored, Some(&live));
            assert_eq!(board.activity.as_deref(), Some(activity));
            assert_eq!(serde_json::to_value(&board).unwrap()["activity"], activity);
            assert!(session_to_sexp(&board).contains(&format!(":activity \"{activity}\"")));
        }
        let legacy: LiveSessionMeta = serde_json::from_value(serde_json::json!({
            "session_id":session.id, "pid":123, "socket":"/tmp/sock"
        }))
        .unwrap();
        assert!(board_session(&stored, Some(&legacy)).activity.is_none());
        assert!(board_session(&stored, None).activity.is_none());
    }

    #[test]
    fn metadata_rejects_invalid_required_fields() {
        for json in ["{", "{}", r#"{"messages":null}"#] {
            assert!(serde_json::from_str::<StoredBoardSession>(json).is_err());
        }
        for json in [
            r#"[{"role":"invalid","content":"x"}]"#,
            r#"[{"role":"user","content":42}]"#,
        ] {
            assert!(serde_json::from_str::<BoardMessages>(json).is_err());
        }
    }

    fn session(id: &str, updated_at: &str, alive: bool) -> BoardSession {
        BoardSession {
            id: id.to_string(),
            title: format!("session {id}"),
            cwd: "/repo".to_string(),
            model: "model".to_string(),
            provider: "provider".to_string(),
            parent_session_id: None,
            subagent_access: None,
            subagents_enabled: true,
            created_at: updated_at.to_string(),
            updated_at: updated_at.to_string(),
            message_count: 1,
            tokens: 10,
            context_window: 100,
            cost: 0.0,
            alive,
            activity: alive.then_some("idle".into()),
            pid: alive.then_some(123),
            socket: alive.then_some("/tmp/sock".to_string()),
        }
    }

    #[test]
    fn only_isolated_write_subagents_own_hidden_workspaces() {
        let mut session = crate::session::Session::new("test", "model", 1000);
        session.parent_session_id = Some("parent".into());
        session.subagent_access = Some("write".into());
        let isolated = storage::data_dir()
            .join("subagents")
            .join(session.id.as_str())
            .join("workspace");
        let owns_workspace = |session: &crate::session::Session| {
            let stored: StoredBoardSession =
                serde_json::from_value(serde_json::to_value(session).unwrap()).unwrap();
            owns_subagent_workspace(&stored)
        };
        session.working_dir = "/shared/repo".into();
        assert!(!owns_workspace(&session));
        session.working_dir = isolated.to_str().unwrap().into();
        assert!(owns_workspace(&session));
        session.working_dir = isolated.join("subdirectory").to_str().unwrap().into();
        assert!(owns_workspace(&session));
        session.working_dir = isolated
            .with_file_name("workspace-other")
            .to_str()
            .unwrap()
            .into();
        assert!(!owns_workspace(&session));
        session.working_dir = isolated.to_str().unwrap().into();
        session.subagent_access = Some("read".into());
        assert!(!owns_workspace(&session));
        session.subagent_access = Some("write".into());
        session.parent_session_id = None;
        assert!(!owns_workspace(&session));
    }

    #[test]
    fn board_keeps_shared_worktree_and_hides_isolated_child_worktree() {
        let root = std::env::temp_dir().join(format!("zs-board-shared-{}", uuid::Uuid::new_v4()));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "base",
                ])
                .status()
                .unwrap()
                .success()
        );
        let previous = storage::set_test_data_dir(Some(root.join("data")));
        let mut parent = crate::session::Session::new("test", "model", 1000);
        parent.working_dir = repo.canonicalize().unwrap().to_str().unwrap().into();
        let mut shared = crate::session::Session::new("test", "model", 1000);
        shared.working_dir = parent.working_dir.clone();
        shared.parent_session_id = Some(parent.id.clone());
        shared.subagent_access = Some("write".into());
        let mut isolated = shared.clone();
        isolated.id = uuid::Uuid::new_v4().to_string().into();
        let snapshot = storage::data_dir()
            .join("subagents")
            .join(isolated.id.as_str())
            .join("workspace");
        std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["worktree", "add", "--detach", "-q"])
                .arg(&snapshot)
                .status()
                .unwrap()
                .success()
        );
        isolated.working_dir = snapshot.canonicalize().unwrap().to_str().unwrap().into();
        for session in [&parent, &shared, &isolated] {
            storage::save_session(session).unwrap();
        }
        let board =
            collect_board_from(HashMap::new(), storage::read_session_records().unwrap()).unwrap();
        storage::set_test_data_dir(previous);
        assert_eq!(board.projects.len(), 1);
        assert_eq!(board.projects[0].worktrees.len(), 1);
        assert_eq!(
            board.projects[0].worktrees[0].path,
            repo.canonicalize().unwrap()
        );
        assert_eq!(board.projects[0].worktrees[0].sessions.len(), 3);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn session_directory_must_exist() {
        let root = std::env::temp_dir().join(format!(
            "zs-emacs-board-directory-test-{}",
            std::process::id()
        ));
        let file = root.with_extension("file");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&file);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&file, "not a directory").unwrap();

        assert!(session_directory_exists(&root));
        assert!(!session_directory_exists(&file));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(!session_directory_exists(&root));
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn parses_git_worktree_porcelain() {
        let worktrees = parse_worktree_porcelain(
            "worktree /repo\nHEAD abc\nbranch refs/heads/main\n\nworktree /repo-wt\nHEAD def\ndetached\n\n",
        );
        assert_eq!(worktrees.len(), 2);
        assert_eq!(worktrees[0].path, PathBuf::from("/repo"));
        assert_eq!(worktrees[0].branch, "main");
        assert!(worktrees[1].detached);
    }

    #[test]
    fn orders_projects_worktrees_and_sessions_by_alive_children() {
        let mut projects = vec![
            BoardProject {
                name: "dead".to_string(),
                path: PathBuf::from("/dead"),
                repo: PathBuf::from("/dead/.git"),
                alive: false,
                updated_at: "2026-01-02".to_string(),
                worktrees: vec![BoardWorktree {
                    path: PathBuf::from("/dead"),
                    branch: "main".to_string(),
                    description: String::new(),
                    alive: false,
                    sessions: vec![session("dead-session", "2026-01-02", false)],
                }],
            },
            BoardProject {
                name: "live".to_string(),
                path: PathBuf::from("/live"),
                repo: PathBuf::from("/live/.git"),
                alive: false,
                updated_at: "2026-01-01".to_string(),
                worktrees: vec![
                    BoardWorktree {
                        path: PathBuf::from("/live-dead"),
                        branch: "dead".to_string(),
                        description: String::new(),
                        alive: false,
                        sessions: vec![session("old", "2026-01-03", false)],
                    },
                    BoardWorktree {
                        path: PathBuf::from("/live"),
                        branch: "main".to_string(),
                        description: String::new(),
                        alive: false,
                        sessions: vec![
                            session("z-dead", "2026-01-04", false),
                            session("a-live", "2026-01-01", true),
                        ],
                    },
                ],
            },
        ];

        sort_projects(&mut projects);
        assert_eq!(projects[0].name, "live");
        assert!(projects[0].alive);
        assert_eq!(projects[0].worktrees[0].path, PathBuf::from("/live"));
        assert!(projects[0].worktrees[0].alive);
        assert_eq!(projects[0].worktrees[0].sessions[0].id, "a-live");
    }

    #[test]
    fn orders_loose_workspaces_by_alive_then_recent() {
        let mut workspaces = vec![
            BoardLooseWorkspace {
                path: PathBuf::from("/old-live"),
                alive: false,
                updated_at: "2026-01-01".to_string(),
                sessions: vec![session("live", "2026-01-01", true)],
            },
            BoardLooseWorkspace {
                path: PathBuf::from("/new-dead"),
                alive: false,
                updated_at: "2026-01-05".to_string(),
                sessions: vec![session("dead", "2026-01-05", false)],
            },
        ];

        sort_loose_workspaces(&mut workspaces);
        assert_eq!(workspaces[0].path, PathBuf::from("/old-live"));
        assert!(workspaces[0].alive);
        assert_eq!(workspaces[1].path, PathBuf::from("/new-dead"));
    }

    #[test]
    fn board_sexp_is_easy_for_emacs_to_read() {
        let projects = vec![BoardProject {
            name: "repo".to_string(),
            path: PathBuf::from("/repo"),
            repo: PathBuf::from("/repo/.git"),
            alive: true,
            updated_at: "2026-06-20T00:00:00Z".to_string(),
            worktrees: vec![BoardWorktree {
                path: PathBuf::from("/repo"),
                branch: "main".to_string(),
                description: "branch \"description\"".to_string(),
                alive: true,
                sessions: vec![session("123456789", "2026-06-20T00:00:00Z", true)],
            }],
        }];

        let snapshot = BoardSnapshot {
            provider: "openai-codex".to_string(),
            model: "gpt-5.5".to_string(),
            reasoning_effort: Some("high".to_string()),
            reasoning_efforts: vec!["low".into(), "high".into()],
            subagent_provider: "openrouter".to_string(),
            subagent_model: "deepseek/deepseek-chat-v3.1".to_string(),
            subagent_models: vec!["deepseek-v4-pro".to_string()],
            subagents_enabled: false,
            needs_attention: vec![session("attention-session", "2026-06-21T00:00:00Z", true)],
            projects,
            missing_directories: vec![],
            linger: None,
            loose_workspaces: vec![BoardLooseWorkspace {
                path: PathBuf::from("/nongit"),
                alive: false,
                updated_at: "2026-06-19T00:00:00Z".to_string(),
                sessions: vec![session("loose-session", "2026-06-19T00:00:00Z", false)],
            }],
        };

        let remote = board_to_sexp(&snapshot, &[sexp_quote("build-1")], "");
        assert!(remote.contains(":ssh-hosts (\"build-1\")"));
        let sexp = board_to_sexp(&snapshot, &[], "");
        assert!(!sexp.contains(":ssh-hosts"));
        assert!(sexp.starts_with("(zerostack-board :version 1 :provider \"openai-codex\""));
        assert!(sexp.contains(":model \"gpt-5.5\""));
        assert!(sexp.contains(":reasoning-effort \"high\" :reasoning-efforts (\"low\" \"high\")"));
        assert!(sexp.contains(":subagent-provider \"openrouter\""));
        assert!(sexp.contains(":subagent-model \"deepseek/deepseek-chat-v3.1\""));
        assert!(sexp.contains(":subagents-enabled nil"));
        assert!(sexp.contains(":needs-attention"));
        assert!(sexp.contains(":id \"attention-session\""));
        assert!(sexp.contains(":loose-workspaces"));
        assert!(sexp.contains(":path \"/nongit\""));
        assert!(sexp.contains(":description \"branch \\\"description\\\"\""));
        assert!(sexp.contains(":short-id \"12345678\""));
        assert!(sexp.contains(":alive t"));
        assert!(sexp.contains(":socket \"/tmp/sock\""));
    }

    #[test]
    fn linger_fields_report_the_account_and_its_state() {
        let mut snapshot = filter_fixture();
        snapshot.linger = Some(LingerState {
            user: "bianca2".into(),
            enabled: false,
        });
        let sexp = board_to_sexp(&snapshot, &[], "");
        assert!(sexp.contains(":version 1 :linger off :linger-user \"bianca2\" :provider"));
        snapshot.linger = Some(LingerState {
            user: "fal".into(),
            enabled: true,
        });
        assert!(board_to_sexp(&snapshot, &[], "").contains(":linger on :linger-user \"fal\""));
        snapshot.linger = None;
        assert!(!board_to_sexp(&snapshot, &[], "").contains(":linger"));
    }

    #[test]
    fn linger_parses_loginctl_properties() {
        let state = parse_linger("Name=fal\nLinger=yes\n").unwrap();
        assert_eq!(state.user, "fal");
        assert!(state.enabled);
        let state = parse_linger("Name=bianca2\nLinger=no\n").unwrap();
        assert_eq!(state.user, "bianca2");
        assert!(!state.enabled);
        assert!(parse_linger("Linger=no\n").is_none());
        assert!(parse_linger("Name=fal\nLinger=maybe\n").is_none());
        assert!(parse_linger("Failed to get user: No such user\n").is_none());
    }
}
