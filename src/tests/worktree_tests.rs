#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use crate::cli::Cli;
    use crate::config::Config;
    use crate::extras::git_worktree::*;

    #[test]
    fn test_wt_cli_flags_default() {
        let cli = Cli::default();
        assert!(cli.worktree.is_none());
        assert!(cli.wt_base_dir.is_none());
    }

    #[test]
    fn test_wt_cli_flags_enabled() {
        let cli = Cli {
            worktree: Some("feature-x".into()),
            wt_base_dir: Some("/tmp".into()),
            ..Default::default()
        };
        assert_eq!(cli.worktree.as_deref(), Some("feature-x"));
        assert_eq!(cli.wt_base_dir.as_deref(), Some("/tmp"));
    }

    #[test]
    fn test_resolve_wt_base_dir_cli() {
        let cli = Cli {
            wt_base_dir: Some("/custom/base".into()),
            ..Default::default()
        };
        let cfg = Config::default();
        assert_eq!(
            cli.resolve_wt_base_dir(&cfg),
            Some(PathBuf::from("/custom/base"))
        );
    }

    #[test]
    fn test_resolve_wt_base_dir_config() {
        let cli = Cli::default();
        let cfg = Config {
            wt_base_dir: Some("/config/base".into()),
            ..Default::default()
        };
        assert_eq!(
            cli.resolve_wt_base_dir(&cfg),
            Some(PathBuf::from("/config/base"))
        );
    }

    #[test]
    fn test_resolve_wt_base_dir_default_none() {
        let cli = Cli::default();
        let cfg = Config::default();
        assert_eq!(cli.resolve_wt_base_dir(&cfg), None);
    }

    #[test]
    fn test_resolve_wt_base_dir_cli_overrides_config() {
        let cli = Cli {
            wt_base_dir: Some("/cli".into()),
            ..Default::default()
        };
        let cfg = Config {
            wt_base_dir: Some("/config".into()),
            ..Default::default()
        };
        assert_eq!(cli.resolve_wt_base_dir(&cfg), Some(PathBuf::from("/cli")));
    }

    fn git(repo: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }

    fn test_repo(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "zerostack-worktree-{}-{}",
            label,
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-b", "main"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        fs::write(root.join("README"), "test").unwrap();
        git(&root, &["add", "README"]);
        git(&root, &["commit", "-m", "initial"]);
        root
    }

    fn write_hook(repo: &Path, body: &str) {
        let dir = repo.join(".git/zerostack");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("workspace"), body).unwrap();
    }

    #[test]
    fn workspace_hooks_are_sourced_around_creation() {
        let repo = test_repo("hooks");
        write_hook(
            &repo,
            r#"
prepare() { printf 'prepare|%s|%s\n' "$ZEROSTACK_WORKTREE_NAME" "$PWD" >> "$ZEROSTACK_GIT_COMMON_DIR/zerostack/log"; }
hydrate() { printf 'hydrate|%s|%s\n' "$ZEROSTACK_WORKTREE_NAME" "$PWD" >> "$ZEROSTACK_GIT_COMMON_DIR/zerostack/log"; }
"#,
        );
        let base = repo.join("worktrees");
        fs::create_dir(&base).unwrap();

        let worktree = create_in(&repo, "feature", Some(&base)).unwrap();
        let log = fs::read_to_string(repo.join(".git/zerostack/log")).unwrap();

        assert_eq!(
            log,
            format!(
                "prepare|feature|{}\nhydrate|feature|{}\n",
                repo.display(),
                worktree.display()
            )
        );
        fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn prepare_hook_failure_prevents_creation() {
        let repo = test_repo("prepare-failure");
        write_hook(&repo, "prepare() { echo prepare failed >&2; return 7; }");
        let base = repo.join("worktrees");
        fs::create_dir(&base).unwrap();

        let error = create_in(&repo, "feature", Some(&base)).unwrap_err();

        assert!(error.contains("workspace prepare hook failed: prepare failed"));
        assert!(!base.join("feature").exists());
        fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn hydrate_hook_failure_reports_created_worktree() {
        let repo = test_repo("hydrate-failure");
        write_hook(&repo, "hydrate() { echo hydrate failed >&2; return 8; }");
        let base = repo.join("worktrees");
        fs::create_dir(&base).unwrap();

        let error = create_in(&repo, "feature", Some(&base)).unwrap_err();

        assert!(error.contains("worktree created at"));
        assert!(error.contains("workspace hydrate hook failed: hydrate failed"));
        assert!(base.join("feature").exists());
        fs::remove_dir_all(repo).unwrap();
    }
}
