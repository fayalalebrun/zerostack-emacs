use std::path::{Path, PathBuf};
use std::process::Command;

pub fn create(name: &str, base_dir: Option<&Path>) -> Result<PathBuf, String> {
    let repo = std::env::current_dir().map_err(|e| format!("failed to get current dir: {}", e))?;
    create_in(&repo, name, base_dir)
}

pub(crate) fn create_in(
    repo: &Path,
    name: &str,
    base_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let main_repo = repo
        .canonicalize()
        .map_err(|e| format!("failed to resolve repository path: {}", e))?;
    let target = match base_dir {
        Some(dir) if dir.is_absolute() => dir.join(name),
        Some(dir) => main_repo.join(dir).join(name),
        None => main_repo.join("..").join(name),
    };
    create_workspace(&main_repo, name, &target, None, None)
}

pub(crate) fn create_workspace(
    repo: &Path,
    name: &str,
    target: &Path,
    base: Option<&str>,
    description: Option<&str>,
) -> Result<PathBuf, String> {
    create_workspace_observed(
        repo,
        name,
        target,
        base,
        description,
        &mut |_| Ok(()),
        false,
    )
}

pub(crate) fn create_workspace_observed(
    repo: &Path,
    name: &str,
    target: &Path,
    base: Option<&str>,
    description: Option<&str>,
    phase: &mut dyn FnMut(&str) -> Result<(), String>,
    live_logs: bool,
) -> Result<PathBuf, String> {
    let main_repo = repo.canonicalize().map_err(|e| e.to_string())?;
    let target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        main_repo.join(target)
    };
    let validation = Command::new("git")
        .args(["check-ref-format", "--branch", name])
        .output()
        .map_err(|e| e.to_string())?;
    if !validation.status.success() || name.starts_with('-') {
        return Err(format!("invalid branch name: {name}"));
    }
    if target.exists() {
        return Err(format!(
            "workspace path already exists: {}",
            target.display()
        ));
    }
    let common_dir = git_common_dir(&main_repo)?;

    phase("preparing")?;
    run_workspace_hook_output(
        "prepare",
        &main_repo,
        &target,
        name,
        &main_repo,
        &common_dir,
        live_logs,
    )?;
    phase("creating")?;

    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(&main_repo)
        .args(["worktree", "add", "-b", name, "--"])
        .arg(&target);
    if let Some(base) = base {
        command.arg(base);
    }
    let output = command
        .output()
        .map_err(|e| format!("failed to run git: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git worktree add failed: {}", stderr.trim()));
    }

    let wt_path = target
        .canonicalize()
        .map_err(|e| format!("failed to resolve worktree path: {}", e))?;

    if let Some(description) = description {
        let output = Command::new("git")
            .arg("-C")
            .arg(&main_repo)
            .args(["config", &format!("branch.{name}.description"), description])
            .output()
            .map_err(|e| format!("workspace created but description failed: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "workspace created at {} but description failed: {}",
                wt_path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    phase("hydrating")?;
    run_workspace_hook_output(
        "hydrate",
        &wt_path,
        &wt_path,
        name,
        &main_repo,
        &common_dir,
        live_logs,
    )
    .map_err(|e| format!("worktree created at {} but {}", wt_path.display(), e))?;

    Ok(wt_path)
}

fn git_common_dir(repo: &Path) -> Result<PathBuf, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .map_err(|e| format!("failed to locate git common directory: {}", e))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let path = if path.is_absolute() {
        path
    } else {
        repo.join(path)
    };
    path.canonicalize()
        .map_err(|e| format!("failed to resolve git common directory: {}", e))
}

fn run_workspace_hook(
    phase: &str,
    cwd: &Path,
    target: &Path,
    name: &str,
    repo: &Path,
    common_dir: &Path,
) -> Result<(), String> {
    run_workspace_hook_output(phase, cwd, target, name, repo, common_dir, false)
}

fn run_workspace_hook_output(
    phase: &str,
    cwd: &Path,
    target: &Path,
    name: &str,
    repo: &Path,
    common_dir: &Path,
    live_logs: bool,
) -> Result<(), String> {
    let hook = common_dir.join("zerostack/workspace");
    if !hook.is_file() {
        return Ok(());
    }

    let mut command = Command::new("bash");
    command
        .args([
            "-c",
            "set -euo pipefail; source \"$1\"; if declare -F \"$2\" >/dev/null; then \"$2\"; fi",
            "zerostack-workspace",
        ])
        .arg(&hook)
        .arg(phase)
        .current_dir(cwd)
        .env("ZEROSTACK_WORKSPACE_PHASE", phase)
        .env("ZEROSTACK_WORKTREE_NAME", name)
        .env("ZEROSTACK_WORKTREE_PATH", target)
        .env("ZEROSTACK_REPO_ROOT", repo)
        .env("ZEROSTACK_GIT_COMMON_DIR", common_dir);
    if live_logs {
        let status = command
            .status()
            .map_err(|e| format!("failed to run workspace {phase} hook: {e}"))?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("workspace {phase} hook failed: {status}"))
        };
    }
    let output = command
        .output()
        .map_err(|e| format!("failed to run workspace {} hook: {}", phase, e))?;
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "workspace {} hook failed: {}",
        phase,
        stderr.trim()
    ))
}

#[cfg(test)]
mod workspace_cli_tests {
    use super::*;

    #[test]
    fn creates_from_requested_base_and_rejects_collisions() {
        let root = std::env::temp_dir().join(format!("zs-workspace-{}", uuid::Uuid::new_v4()));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ]);
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ]);
        let target = root.join("workspace");
        let path = create_workspace(
            &repo,
            "task",
            &target,
            Some("origin/HEAD"),
            Some("Task description"),
        )
        .unwrap();
        assert_eq!(path, target.canonicalize().unwrap());
        let branch = Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["branch", "--show-current"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&branch.stdout).trim(), "task");
        assert!(create_workspace(&repo, "another", &target, Some("origin/HEAD"), None).is_err());
        assert!(create_workspace(&repo, "--bad", &root.join("bad"), None, None).is_err());
        assert!(
            create_workspace(
                &repo,
                "missing",
                &root.join("missing"),
                Some("missing-ref"),
                None
            )
            .is_err()
        );
        let description = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["config", "branch.task.description"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&description.stdout).trim(),
            "Task description"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
