//! Where this working directory's memory lives.
//!
//! Coding memory is per repository: the dynamic bank id is derived from the
//! git repository the session started in, worktree-aware, so every linked
//! worktree of a repository shares one bank and every coding agent on the
//! machine shares it with zerostack. A failed probe skips the session rather
//! than guessing a bank, because a guess scatters a repository's memory into
//! an orphan bank nobody reads.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::config::{self, DEFAULT_BANK_TEMPLATE, HARNESS, Settings};

/// The repository's `origin` remote, credentials stripped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Origin {
    pub owner: String,
    pub full_name: String,
    pub url: String,
}

/// What the filesystem says about the repository around a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitInfo {
    /// The worktree the directory lives in.
    pub worktree_root: PathBuf,
    /// The shared repository directory (`<main root>/.git` for clones and
    /// linked worktrees; the gitdir for a submodule).
    pub common_dir: PathBuf,
    /// The main worktree root, derived from `common_dir`.
    pub main_root: PathBuf,
    pub origin: Option<Origin>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GitProbe {
    Repo(GitInfo),
    Absent,
    Failed(String),
}

/// The values a bank template and tag templates substitute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Project {
    /// Worktree-aware repository name (`{gitProject}`).
    pub git_project: String,
    /// Working-directory basename (`{project}`).
    pub directory: String,
    pub origin: Option<Origin>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BankResolution {
    pub bank: String,
    pub project: Project,
}

/// Name of a directory, or `unknown` — never the empty string.
fn dir_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// The nearest existing ancestor of a path (the path itself when it exists).
fn nearest_existing(path: &Path) -> Option<PathBuf> {
    let mut current = path;
    loop {
        if current.exists() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
}

/// Probe the git repository around `cwd` without spawning git.
pub(crate) fn probe(cwd: &Path) -> GitProbe {
    let cwd = config::normalize(cwd);
    let Some(start) = nearest_existing(&cwd) else {
        return GitProbe::Failed(format!("{} does not exist", cwd.display()));
    };
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        let common_dir = if dot_git.is_dir() {
            dot_git.clone()
        } else if dot_git.is_file() {
            match read_git_dir(&dot_git, ancestor) {
                Ok(gitdir) => match common_dir_of(&gitdir) {
                    Ok(common_dir) => common_dir,
                    Err(error) => return GitProbe::Failed(error),
                },
                Err(error) => return GitProbe::Failed(error),
            }
        } else {
            continue;
        };
        let main_root = if common_dir.file_name().is_some_and(|name| name == ".git") {
            common_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| common_dir.clone())
        } else {
            common_dir.clone()
        };
        return GitProbe::Repo(GitInfo {
            worktree_root: ancestor.to_path_buf(),
            origin: read_origin(&common_dir),
            common_dir,
            main_root,
        });
    }
    GitProbe::Absent
}

/// Resolve a `.git` file's `gitdir:` line.
fn read_git_dir(dot_git: &Path, parent: &Path) -> Result<PathBuf, String> {
    let text = std::fs::read_to_string(dot_git)
        .map_err(|error| format!("cannot read {}: {error}", dot_git.display()))?;
    let line = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{} has no gitdir line", dot_git.display()))?;
    let path = Path::new(line);
    let gitdir = if path.is_absolute() {
        path.to_path_buf()
    } else {
        parent.join(path)
    };
    Ok(config::normalize(&gitdir))
}

/// The common repository directory for a gitdir. A linked worktree's gitdir
/// carries a `commondir` file pointing at the main repository's `.git`.
fn common_dir_of(gitdir: &Path) -> Result<PathBuf, String> {
    let commondir = gitdir.join("commondir");
    if commondir.exists() {
        let text = std::fs::read_to_string(&commondir)
            .map_err(|error| format!("cannot read {}: {error}", commondir.display()))?;
        let rel = text.trim();
        if rel.is_empty() {
            return Err(format!("{} is empty", commondir.display()));
        }
        return Ok(config::normalize(&gitdir.join(rel)));
    }
    // Older git may omit `commondir`; `<repo>/.git/worktrees/<name>` still
    // names the main repository's `.git` two levels up.
    if gitdir
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "worktrees")
        && let Some(parent) = gitdir.parent().and_then(Path::parent)
    {
        return Ok(parent.to_path_buf());
    }
    Ok(gitdir.to_path_buf())
}

/// Read `[remote "origin"] url = ...` from the repository config.
fn read_origin(common_dir: &Path) -> Option<Origin> {
    let text = std::fs::read_to_string(common_dir.join("config")).ok()?;
    let mut in_origin = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_origin = line == "[remote \"origin\"]";
            continue;
        }
        if in_origin && let Some((key, value)) = line.split_once('=') {
            if key.trim() == "url" {
                return parse_origin(value.trim());
            }
        }
    }
    None
}

fn parse_origin(url: &str) -> Option<Origin> {
    let clean = strip_credentials(url.trim());
    let path = if let Some((_, rest)) = clean.split_once("://") {
        rest.split_once('/').map(|(_, path)| path.to_string())?
    } else {
        clean.split_once(':').map(|(_, path)| path.to_string())?
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.rsplit('/');
    let repo = parts.next().filter(|name| !name.is_empty())?;
    let owner = parts.next().unwrap_or("");
    Some(Origin {
        owner: owner.to_string(),
        full_name: if owner.is_empty() {
            repo.to_string()
        } else {
            format!("{owner}/{repo}")
        },
        url: clean,
    })
}

fn strip_credentials(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://")
        && let Some((_, host_and_path)) = rest.rsplit_once('@')
    {
        return format!("{scheme}://{host_and_path}");
    }
    url.to_string()
}

fn project_of(probe: &GitProbe, cwd: &Path, resolve_worktrees: bool) -> Result<Project, ()> {
    let directory = dir_name(cwd);
    match probe {
        GitProbe::Repo(info) => Ok(Project {
            git_project: if resolve_worktrees {
                dir_name(&info.main_root)
            } else {
                dir_name(&info.worktree_root)
            },
            directory,
            origin: info.origin.clone(),
        }),
        GitProbe::Absent => Ok(Project {
            git_project: directory.clone(),
            directory,
            origin: None,
        }),
        GitProbe::Failed(_) => Err(()),
    }
}

/// The directories a path mapping or opt-in may name: the working directory
/// first, then the main repository root when worktrees resolve to it.
pub(crate) fn lookup_dirs(cwd: &Path, probe: &GitProbe, resolve_worktrees: bool) -> Vec<PathBuf> {
    let mut dirs = vec![config::normalize(cwd)];
    if resolve_worktrees && let GitProbe::Repo(info) = probe {
        let root = config::normalize(&info.main_root);
        if !dirs.contains(&root) {
            dirs.push(root);
        }
    }
    dirs
}

/// Longest-prefix match of the working directory against `mapPathToBank`.
pub(crate) fn map_lookup(
    settings: &Settings,
    cwd: &Path,
    home: &Path,
    probe: &GitProbe,
) -> Option<String> {
    if settings.map_path_to_bank.is_empty() {
        return None;
    }
    let dirs = lookup_dirs(cwd, probe, settings.resolve_worktrees);
    let mut best: Option<(usize, String)> = None;
    for (configured, bank) in &settings.map_path_to_bank {
        let configured = config::configured_dir(configured, home);
        if dirs.iter().any(|dir| config::is_within(dir, &configured)) {
            let len = configured.as_os_str().len();
            if best.as_ref().is_none_or(|(best_len, _)| len > *best_len) {
                best = Some((len, bank.clone()));
            }
        }
    }
    best.map(|(_, bank)| bank)
}

/// Whether memory may run for this directory at all.
pub(crate) fn opted_in(
    settings: &Settings,
    cwd: &Path,
    home: &Path,
    probe: &GitProbe,
    mapped: bool,
) -> bool {
    if !settings.opt_in_only || mapped {
        return true;
    }
    let dirs = lookup_dirs(cwd, probe, settings.resolve_worktrees);
    settings.opt_in_paths.iter().any(|configured| {
        let configured = config::configured_dir(configured, home);
        dirs.iter().any(|dir| config::is_within(dir, &configured))
    })
}

/// Whether the directory satisfies `requireGitRepo`.
pub(crate) fn meets_git_requirement(settings: &Settings, probe: &GitProbe, mapped: bool) -> bool {
    !settings.require_git_repo || mapped || matches!(probe, GitProbe::Repo(_))
}

fn channel(env: &dyn Fn(&str) -> Option<String>) -> String {
    env("HINDSIGHT_CHANNEL_ID")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "default".to_string())
}

fn user(env: &dyn Fn(&str) -> Option<String>) -> String {
    env("HINDSIGHT_USER_ID")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "anonymous".to_string())
}

fn origin_value(origin: Option<&Origin>, field: &str, encode_slashes: bool) -> String {
    let Some(origin) = origin else {
        return "unknown".to_string();
    };
    let value = match field {
        "gitOwner" => origin.owner.clone(),
        "gitRepoFullName" => origin.full_name.clone(),
        "repoUrl" => origin.url.clone(),
        _ => return "unknown".to_string(),
    };
    if encode_slashes {
        value.replace('/', ":")
    } else {
        value
    }
}

/// `{placeholder}` substitution. Unknown placeholders become `unknown`, as in
/// the shared plugin, so a typo is visible in the bank name rather than empty.
pub(crate) fn apply_template(template: &str, values: &BTreeMap<&str, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            out.push('{');
            rest = after;
            continue;
        };
        let name = &after[..end];
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            out.push('{');
            rest = after;
            continue;
        }
        match values.get(name) {
            Some(value) => out.push_str(value),
            None => out.push_str("unknown"),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Resolve this directory's bank id: `mapPathToBank`, then a static `bankId`,
/// then the dynamic template.
pub(crate) fn resolve_bank(
    settings: &Settings,
    cwd: &Path,
    home: &Path,
    probe: &GitProbe,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<BankResolution, ()> {
    let project = project_of(probe, cwd, settings.resolve_worktrees);
    if let Some(bank) = map_lookup(settings, cwd, home, probe) {
        let project = project.unwrap_or_else(|_| Project {
            git_project: dir_name(cwd),
            directory: dir_name(cwd),
            origin: None,
        });
        return Ok(BankResolution { bank, project });
    }
    if let Some(bank_id) = settings.bank_id.as_ref()
        && settings.dynamic_bank_id != Some(true)
    {
        let project = project.unwrap_or_else(|_| Project {
            git_project: dir_name(cwd),
            directory: dir_name(cwd),
            origin: None,
        });
        return Ok(BankResolution {
            bank: bank_id.clone(),
            project,
        });
    }
    let project = project?;
    let template = settings
        .bank_id_template
        .as_deref()
        .unwrap_or(DEFAULT_BANK_TEMPLATE);
    let mut values: BTreeMap<&str, String> = BTreeMap::new();
    values.insert("gitProject", project.git_project.clone());
    values.insert("project", project.directory.clone());
    values.insert("harness", HARNESS.to_string());
    values.insert("channel", channel(env));
    values.insert("user", user(env));
    values.insert(
        "gitOwner",
        origin_value(project.origin.as_ref(), "gitOwner", true),
    );
    values.insert(
        "gitRepoFullName",
        origin_value(project.origin.as_ref(), "gitRepoFullName", true),
    );
    values.insert(
        "repoUrl",
        origin_value(project.origin.as_ref(), "repoUrl", true),
    );
    let bank = apply_template(template, &values);
    if bank.trim().is_empty() {
        return Err(());
    }
    Ok(BankResolution { bank, project })
}

/// Substitute tag placeholders (`retainTags`, `recallTags`).
pub(crate) fn resolve_placeholder_tags(
    templates: &[String],
    project: &Project,
    bank: &str,
    session_id: &str,
    channel_id: &str,
    user_id: &str,
) -> Vec<String> {
    let mut values: BTreeMap<&str, String> = BTreeMap::new();
    values.insert("gitProject", project.git_project.clone());
    values.insert("project", project.directory.clone());
    values.insert("harness", HARNESS.to_string());
    values.insert("bankId", bank.to_string());
    values.insert("sessionId", session_id.to_string());
    values.insert("channel", channel_id.to_string());
    values.insert("user", user_id.to_string());
    values.insert(
        "gitOwner",
        origin_value(project.origin.as_ref(), "gitOwner", false),
    );
    values.insert(
        "gitRepoFullName",
        origin_value(project.origin.as_ref(), "gitRepoFullName", false),
    );
    values.insert(
        "repoUrl",
        origin_value(project.origin.as_ref(), "repoUrl", false),
    );
    let mut tags = Vec::new();
    for template in templates {
        let tag = apply_template(template, &values);
        if !tag.trim().is_empty() && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// Substitute the placeholders in `retainTags`, dropping the `source:` and
/// `harness:` attribution prefixes the plugin keeps for itself.
pub(crate) fn resolve_tags(
    templates: &[String],
    project: &Project,
    bank: &str,
    session_id: &str,
    channel_id: &str,
    user_id: &str,
) -> Vec<String> {
    resolve_placeholder_tags(templates, project, bank, session_id, channel_id, user_id)
        .into_iter()
        .filter(|tag| !tag.starts_with("source:") && !tag.starts_with("harness:"))
        .collect()
}
