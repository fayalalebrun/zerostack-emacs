use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(test)]
use std::cell::RefCell;
use uuid::Uuid;

use crate::session::Session;

pub(crate) fn session_dir() -> PathBuf {
    dirs_path().join("sessions")
}

pub fn session_path(session_id: &str) -> PathBuf {
    session_dir().join(format!("{}.json", safe_path_component(session_id)))
}

// A BTW worker has its own process. Its render artifacts, new media and
// tool logs share a single temporary root; global config and auth do not.
static BUFFER_STORAGE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(unix)]
pub(crate) fn use_buffer_storage(path: PathBuf) -> anyhow::Result<()> {
    BUFFER_STORAGE
        .set(path)
        .map_err(|_| anyhow::anyhow!("buffer storage already initialized"))
}

pub(crate) fn buffer_storage() -> Option<&'static PathBuf> {
    BUFFER_STORAGE.get()
}

pub fn tool_output_dir(session_id: &str) -> PathBuf {
    buffer_storage()
        .cloned()
        .unwrap_or_else(dirs_path)
        .join("tool-outputs")
        .join(safe_path_component(session_id))
}

pub fn media_dir(session_id: &str) -> PathBuf {
    buffer_storage()
        .cloned()
        .unwrap_or_else(dirs_path)
        .join("media")
        .join(safe_path_component(session_id))
}

fn home_fallback() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

fn dirs_path() -> PathBuf {
    data_dir()
}

#[cfg(test)]
thread_local! {
    static TEST_DATA_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_test_data_dir(dir: Option<PathBuf>) -> Option<PathBuf> {
    TEST_DATA_DIR.with(|current| current.replace(dir))
}

pub fn data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_DATA_DIR.with(|dir| dir.borrow().clone()) {
        return dir;
    }
    if let Some(dir) = std::env::var_os("ZS_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let base = dirs::data_dir().unwrap_or_else(home_fallback);
    base.join("zerostack")
}

pub(crate) fn config_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("ZS_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    data_dir()
}

pub fn save_session(session: &Session) -> anyhow::Result<()> {
    let dir = session_dir();
    std::fs::create_dir_all(&dir)?;
    let path = session_path(&session.id);
    atomic_write(&path, serialize_session(session)?.as_bytes())
}

pub(crate) fn atomic_write(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("file has no parent directory: {}", path.display()))?;
    let temp = dir.join(format!(".{}.tmp", Uuid::new_v4()));
    let result = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.write(true).create_new(true).open(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        std::fs::File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(Into::into)
}

pub fn archive_pre_compaction(session: &Session) -> anyhow::Result<PathBuf> {
    let dir = session_dir()
        .join("compacted")
        .join(safe_path_component(&session.id));
    std::fs::create_dir_all(&dir)?;
    let timestamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.6fZ");
    let filename = format!(
        "{:04}-{}-{}.json",
        session.compactions.len() + 1,
        timestamp,
        Uuid::new_v4()
    );
    let path = dir.join(filename);
    let temp = dir.join(format!(".{}.tmp", Uuid::new_v4()));
    std::fs::write(&temp, serialize_session(session)?)?;
    if let Err(error) = std::fs::rename(&temp, &path) {
        let _ = std::fs::remove_file(temp);
        return Err(error.into());
    }
    Ok(path)
}

/// Find the snapshot immediately before the latest compaction in this session.
pub fn previous_compaction_archive(session: &Session) -> anyhow::Result<Option<PathBuf>> {
    previous_compaction_archive_in(&session_dir(), session)
}

fn previous_compaction_archive_in(
    root: &std::path::Path,
    session: &Session,
) -> anyhow::Result<Option<PathBuf>> {
    if session.btw_history.is_some() || session.compactions.is_empty() {
        return Ok(None);
    }
    let dir = root
        .join("compacted")
        .join(safe_path_component(&session.id));
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let prefix = format!("{:04}-", session.compactions.len());
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(&prefix))
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths.pop())
}

fn serialize_session(session: &Session) -> anyhow::Result<String> {
    anyhow::ensure!(
        session.btw_history.is_none(),
        "a side buffer cannot be saved"
    );
    let mut session = session.clone();
    session.goal = crate::agent::tools::goal::current_goal_state();
    Ok(serde_json::to_string(&session)?)
}

pub fn save_tool_output(
    session_id: &str,
    tool_name: &str,
    output: &str,
) -> anyhow::Result<PathBuf> {
    let dir = tool_output_dir(session_id);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!(
        "{}-{}.txt",
        Uuid::new_v4(),
        safe_path_component(tool_name)
    ));
    std::fs::write(&path, output)?;
    Ok(path)
}

/// Save a display snapshot under a unique directory without changing its basename.
pub fn save_named_tool_output(
    session_id: &str,
    filename: &str,
    contents: &str,
) -> anyhow::Result<PathBuf> {
    let basename = Path::new(filename)
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("tool snapshot requires a filename"))?;
    let dir = tool_output_dir(session_id).join(Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(basename);
    std::fs::write(&path, contents)?;
    Ok(path)
}

fn safe_path_component(value: &str) -> String {
    let safe: String = value
        .chars()
        .take(64)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();

    if safe.is_empty() {
        "tool".to_string()
    } else {
        safe
    }
}

pub fn delete_session(id: &str) -> anyhow::Result<()> {
    let dir = session_dir();
    let path = dir.join(format!("{}.json", id));
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    let media = media_dir(id);
    if media.exists() {
        std::fs::remove_dir_all(media)?;
    }
    let tool_outputs = tool_output_dir(id);
    if tool_outputs.exists() {
        std::fs::remove_dir_all(tool_outputs)?;
    }
    delete_subagent_workspace(id)?;
    Ok(())
}

fn delete_subagent_workspace(id: &str) -> anyhow::Result<()> {
    if uuid::Uuid::parse_str(id).is_err() {
        return Ok(());
    }
    let root = data_dir().join("subagents").join(id);
    let workspace = root.join("workspace");
    if workspace.exists() {
        let removed = workspace.join(".git").exists()
            && std::process::Command::new("git")
                .arg("-C")
                .arg(&workspace)
                .args(["worktree", "remove", "--force"])
                .arg(&workspace)
                .status()
                .is_ok_and(|status| status.success());
        if !removed && workspace.exists() {
            std::fs::remove_dir_all(&workspace)?;
        }
    }
    if root.exists() {
        std::fs::remove_dir_all(root)?;
    }
    Ok(())
}

pub fn find_sessions_by_prefix(prefix: &str) -> anyhow::Result<Vec<Session>> {
    let dir = session_dir();
    if !dir.exists() {
        return Ok(Vec::new());
    }
    // A complete UUID is an identity, not a title search. Avoid readdir races
    // when an active daemon atomically replaces its saved conversation.
    if Uuid::parse_str(prefix).is_ok_and(|id| id.to_string() == prefix) {
        match std::fs::read(session_path(prefix)) {
            Ok(bytes) => {
                let session: Session = serde_json::from_slice(&bytes)?;
                anyhow::ensure!(session.id == prefix, "session ID does not match file name");
                return Ok(vec![session]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    let lower = prefix.to_lowercase();
    let mut sessions: Vec<Session> = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "json")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            && let Ok(json) = std::fs::read_to_string(&path)
            && let Ok(session) = serde_json::from_str::<Session>(&json)
        {
            // ID prefix or name substring, so `--session` and `/sessions` also
            // accept a label set with `--name` or `zerostack-rename`.
            if stem.starts_with(prefix) || session.name.to_lowercase().contains(&lower) {
                sessions.push(session);
            }
        }
    }
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    sessions.dedup_by(|a, b| a.id == b.id);
    Ok(sessions)
}

/// Exact (case-insensitive) session name lookup, used as a `--session` fallback
/// when no ID prefix matches.
pub fn find_session_by_name(name: &str) -> anyhow::Result<Option<Session>> {
    let dir = session_dir();
    if !dir.exists() {
        return Ok(None);
    }
    let lower = name.to_lowercase();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "json")
            && let Ok(json) = std::fs::read_to_string(&path)
            && let Ok(session) = serde_json::from_str::<Session>(&json)
            && session.name.to_lowercase() == lower
        {
            return Ok(Some(session));
        }
    }
    Ok(None)
}

pub fn find_recent_sessions(limit: usize) -> anyhow::Result<Vec<Session>> {
    let dir = session_dir();
    if !dir.exists() {
        return Ok(Vec::new());
    }
    // Sort by filesystem mtime to avoid loading all sessions
    let mut entries: Vec<_> = std::fs::read_dir(&dir)?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|e| e == "json"))
        .map(|e| {
            let mtime = e.metadata().ok().and_then(|m| m.modified().ok());
            let path = e.path();
            (mtime, path)
        })
        .collect();

    // Sort newest first
    entries.sort_by_key(|b| std::cmp::Reverse(b.0));

    let mut sessions: Vec<Session> = Vec::new();
    for (_, path) in entries.iter().take(limit) {
        if let Ok(json) = std::fs::read_to_string(path)
            && let Ok(session) = serde_json::from_str::<Session>(&json)
        {
            sessions.push(session);
        }
    }
    Ok(sessions)
}

pub fn find_all_sessions() -> anyhow::Result<Vec<Session>> {
    let mut sessions: Vec<Session> = read_session_records()?;
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(sessions)
}

pub(crate) fn read_session_records<T: serde::de::DeserializeOwned>() -> anyhow::Result<Vec<T>> {
    let dir = session_dir();
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let mut sessions = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "json")
            && let Ok(json) = std::fs::read_to_string(&path)
            && let Ok(session) = serde_json::from_str::<T>(&json)
        {
            sessions.push(session);
        }
    }
    Ok(sessions)
}

pub fn agents_path() -> PathBuf {
    config_path().join("agent").join("AGENTS.md")
}

#[cfg(feature = "archmd")]
pub fn architecture_path() -> PathBuf {
    config_path().join("agent").join("ARCHITECTURE.md")
}

pub fn suffix_path() -> PathBuf {
    config_path().join("SUFFIX.md")
}

pub fn load_suffix() -> Option<String> {
    let path = suffix_path();
    if path.exists() {
        std::fs::read_to_string(path)
            .ok()
            .filter(|s| !s.trim().is_empty())
    } else {
        None
    }
}

#[cfg(test)]
mod archive_tests {
    use super::*;

    #[test]
    fn archive_chain_selects_only_the_immediate_predecessor() {
        let root = std::env::temp_dir().join(format!("zs-archive-test-{}", Uuid::new_v4()));
        let mut session = Session::new("test", "model", 1000);
        let dir = root
            .join("compacted")
            .join(safe_path_component(&session.id));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("0001-a.json");
        let second = dir.join("0002-b.json");
        std::fs::write(&first, "{}").unwrap();
        std::fs::write(&second, "{}").unwrap();
        assert_eq!(
            previous_compaction_archive_in(&root, &session).unwrap(),
            None
        );
        session.compress("first".into(), 0, 0);
        assert_eq!(
            previous_compaction_archive_in(&root, &session).unwrap(),
            Some(first)
        );
        session.compress("second".into(), 0, 0);
        assert_eq!(
            previous_compaction_archive_in(&root, &session).unwrap(),
            Some(second.clone())
        );
        std::fs::remove_file(second).unwrap();
        assert_eq!(
            previous_compaction_archive_in(&root, &session).unwrap(),
            None
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
