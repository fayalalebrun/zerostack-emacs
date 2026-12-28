use clap::{CommandFactory, Parser, parser::ValueSource};
use std::ffi::OsString;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::Context;

/// Keep the bootstrap independent of the checkout and of the user's init files.
/// No part of a path, prompt or option is evaluated as Lisp or shell syntax.
const BOOTSTRAP: &str = r#"(let ((exe (getenv "ZS_EMACS_EXECUTABLE"))
      (options (getenv "ZS_EMACS_OPTIONS")))
  (setenv "ZS_EMACS_EXECUTABLE" nil)
  (setenv "ZS_EMACS_OPTIONS" nil)
  (with-temp-buffer
    (let ((coding-system-for-read 'utf-8-unix))
      (unless (zerop (call-process exe nil t nil "--emacs-client"))
        (error "Cannot load the bundled Zerostack client")))
    (eval-buffer))
  (zerostack-terminal exe (json-parse-string options :object-type 'plist :array-type 'list)))"#;

/// Forward only explicit daemon options. A prompt may be interleaved with
/// options, repeat an option value, or contain flag-like text after `--`.
fn terminal_args(argv: impl IntoIterator<Item = String>) -> anyhow::Result<Vec<String>> {
    let mut command = crate::cli::Cli::command();
    let matches = command.try_get_matches_from_mut(argv)?;
    let mut args = Vec::new();
    for arg in command.get_arguments() {
        let id = arg.get_id().as_str();
        if matches!(
            id,
            "message" | "worktree" | "parallel" | "wt_base_dir" | "no_color"
        ) || matches.value_source(id) != Some(ValueSource::CommandLine)
        {
            continue;
        }
        let flag = arg.get_long().context("missing long option name")?;
        if arg.get_action().takes_values() {
            for value in matches.get_raw(id).into_iter().flatten() {
                args.push(format!("--{flag}={}", value.to_string_lossy()));
            }
        } else {
            args.push(format!("--{flag}"));
        }
    }
    Ok(args)
}

pub fn terminal(cli: &crate::cli::Cli, cfg: &crate::config::Config) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    anyhow::ensure!(
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        "interactive Zerostack requires a terminal; use zerostack -p PROMPT for one-shot output"
    );
    let mut command = Command::new("emacs");
    command.args(["-Q", "-nw"]);
    if cli.no_color {
        command.arg("--color=never");
    }
    let args = terminal_args(std::env::args())?;
    #[cfg(feature = "git-worktree")]
    if cli.parallel || cli.worktree.is_some() {
        anyhow::ensure!(
            !cli.continue_session && cli.session.is_none(),
            "cannot resume a session in a new worktree"
        );
        anyhow::ensure!(
            !cli.parallel || cli.worktree.is_none(),
            "choose --parallel or --worktree"
        );
        let branch = cli
            .worktree
            .clone()
            .unwrap_or_else(|| format!("zs-{}", uuid::Uuid::new_v4().simple()));
        let path =
            crate::extras::git_worktree::create(&branch, cli.resolve_wt_base_dir(cfg).as_deref())
                .map_err(anyhow::Error::msg)?;
        command.current_dir(path);
    }
    #[cfg(not(feature = "git-worktree"))]
    let _ = cfg;
    let options = serde_json::json!({"args":args, "prompt":cli.message.join(" ")});
    let error = command
        .args(["--eval", BOOTSTRAP])
        .env(
            "ZS_EMACS_EXECUTABLE",
            crate::extras::program::installed_program()?,
        )
        .env("ZS_EMACS_OPTIONS", options.to_string())
        .exec();
    Err(error).context("start terminal Emacs; install emacs on PATH or use zerostack -p PROMPT")
}

pub async fn start(
    path: &Path,
    session: Option<&str>,
    provider: Option<&str>,
    model: Option<&str>,
    name: Option<&str>,
    prompt: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    anyhow::ensure!(
        !prompt.is_some_and(|p| p.trim().is_empty()),
        "prompt must not be empty"
    );
    let mut args: Vec<OsString> = Vec::new();
    for (flag, value) in [
        ("--session", session),
        ("--provider", provider),
        ("--model", model),
        ("--name", name),
    ] {
        if let Some(value) = value {
            args.extend([flag.into(), value.into()]);
        }
    }
    let metadata = launch(path, args).await?;
    if let Some(prompt) = prompt {
        let id = metadata["session"]
            .as_str()
            .context("missing session identity")?;
        if let Err(error) = crate::extras::emacs::cli_request(id, Some(prompt)).await {
            anyhow::bail!("session started: {metadata}; initial prompt failed: {error}");
        }
    }
    Ok(metadata)
}

fn launch_identity(
    args: &mut Vec<OsString>,
) -> anyhow::Result<(String, Option<std::path::PathBuf>)> {
    let cli = crate::cli::Cli::try_parse_from(
        std::iter::once(OsString::from("zerostack")).chain(args.iter().cloned()),
    )?;
    anyhow::ensure!(
        cli.terminal_client()
            && cli.command.is_none()
            && !cli.emacs_launch
            && !cli.print_config
            && !cli.resume
            && !cli.emacs_list
            && !cli.emacs_board
            && cli.emacs_board_search.is_none()
            && cli.emacs_archive.is_none()
            && cli.emacs_dismiss_attention.is_none()
            && cli.emacs_delete_session.is_none(),
        "invalid daemon startup mode"
    );
    let saved = if let Some(prefix) = cli.session.as_deref() {
        let matches = crate::session::storage::find_sessions_by_prefix(prefix)?;
        anyhow::ensure!(matches.len() <= 1, "ambiguous session prefix: {prefix}");
        let session = match matches.into_iter().next() {
            Some(found) => found,
            None => crate::session::storage::find_session_by_name(prefix)?
                .with_context(|| format!("no session matching '{prefix}'"))?,
        };
        Some(session)
    } else if cli.continue_session {
        crate::session::storage::find_recent_sessions(1)?
            .into_iter()
            .next()
    } else {
        None
    };
    if let Some(session) = saved {
        if cli.session.is_none() {
            let index = args
                .iter()
                .position(|arg| arg == "--")
                .unwrap_or(args.len());
            args.splice(
                index..index,
                ["--session".into(), session.id.to_string().into()],
            );
        }
        return Ok((
            session.id.to_string(),
            Some(session.working_dir.as_str().into()),
        ));
    }
    let id = cli
        .subagent_session_id
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    uuid::Uuid::parse_str(&id).context("invalid session identity")?;
    if !args.iter().any(|arg| {
        arg == "--subagent-session-id"
            || arg.to_string_lossy().starts_with("--subagent-session-id=")
    }) {
        let index = args
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(args.len());
        args.splice(
            index..index,
            ["--subagent-session-id".into(), id.clone().into()],
        );
    }
    Ok((id, None))
}

pub async fn launch(path: &Path, args: Vec<OsString>) -> anyhow::Result<serde_json::Value> {
    launch_inner(path, args, false).await
}

/// The interactive client attaches to an existing daemon; `session start`
/// remains a strict create operation, including its workspace checks.
pub async fn open(path: &Path, args: Vec<OsString>) -> anyhow::Result<serde_json::Value> {
    launch_inner(path, args, true).await
}

async fn launch_inner(
    path: &Path,
    mut args: Vec<OsString>,
    attach: bool,
) -> anyhow::Result<serde_json::Value> {
    let (id, saved_dir) = launch_identity(&mut args)?;
    uuid::Uuid::parse_str(&id).context("invalid saved session identity")?;
    let socket = crate::extras::emacs::session_socket_path(&id);
    if socket.exists() && crate::extras::emacs::cli_request(&id, None).await.is_ok() {
        anyhow::ensure!(attach, "session {id} is already running");
        return Ok(serde_json::json!({"session":id, "socket":socket}));
    }
    let path = if attach {
        saved_dir.as_deref().unwrap_or(path)
    } else {
        path
    };
    let path = path.canonicalize().context(
        "workspace does not exist; relink the saved session with zerostack board relink",
    )?;
    anyhow::ensure!(path.is_dir(), "workspace must be a directory");
    let logs = crate::session::storage::data_dir().join("session-logs");
    std::fs::create_dir_all(&logs)?;
    let unit = format!("zerostack-{id}-{}", uuid::Uuid::new_v4());
    let log_path = logs.join(format!("{unit}.log"));
    let log = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&log_path)?;
    eprintln!("log {}", log_path.display());
    let executable = crate::extras::program::installed_program()?;
    let managed = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let mut child = if managed {
        let output = service_command(&path, &log_path, &unit, &executable, &args)
            .output()
            .context("launch systemd user service")?;
        anyhow::ensure!(
            output.status.success(),
            "service startup failed: {}; see {}",
            String::from_utf8_lossy(&output.stderr).trim(),
            log_path.display()
        );
        None
    } else {
        // Independent process group, no controlling terminal descriptors. The
        // launcher exits after readiness; closing the client does not kill it.
        Some(
            Command::new(executable)
                .arg("--emacs")
                .args(args)
                .current_dir(&path)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                .spawn()
                .context("launch detached session")?,
        )
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut last_probe = tokio::time::Instant::now() - Duration::from_secs(1);
    loop {
        if socket.exists() && crate::extras::emacs::cli_request(&id, None).await.is_ok() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            if let Some(child) = child.as_mut() {
                child.kill()?;
                child.wait()?;
                anyhow::bail!("session startup timed out; see {}", log_path.display());
            }
            let stopped = Command::new("systemctl")
                .args(["--user", "stop", &unit])
                .status()?;
            anyhow::ensure!(
                stopped.success(),
                "startup timed out and could not stop {unit}; see {}",
                log_path.display()
            );
            anyhow::bail!("session startup timed out; see {}", log_path.display());
        }
        if last_probe.elapsed() >= Duration::from_millis(500) {
            let alive = if let Some(child) = child.as_mut() {
                child.try_wait()?.is_none()
            } else {
                Command::new("systemctl")
                    .args(["--user", "is-active", "--quiet", &unit])
                    .status()?
                    .success()
            };
            if !alive {
                let output = std::fs::read_to_string(&log_path).unwrap_or_default();
                anyhow::bail!(
                    "session startup failed: {}; see {}",
                    output.trim(),
                    log_path.display()
                );
            }
            last_probe = tokio::time::Instant::now();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pid: u32 = std::fs::read_to_string(
        socket
            .parent()
            .context("socket has no directory")?
            .join("pid"),
    )?
    .trim()
    .parse()?;
    Ok(
        serde_json::json!({"session": id, "pid": pid, "path": path, "socket": socket, "log": log_path, "unit": managed.then_some(unit)}),
    )
}

fn service_command(
    path: &Path,
    log: &Path,
    unit: &str,
    executable: &Path,
    args: &[OsString],
) -> Command {
    let mut command = Command::new("systemd-run");
    command
        .args([
            "--user",
            "--collect",
            "--quiet",
            "--service-type=exec",
            "--expand-environment=no",
        ])
        .arg(format!("--unit={unit}"))
        .arg(format!("--working-directory={}", path.display()))
        .arg("--property=StandardInput=null")
        .arg(format!(
            "--property=StandardOutput=append:{}",
            log.display()
        ))
        .arg(format!("--property=StandardError=append:{}", log.display()))
        .stdin(Stdio::null());
    for (name, _) in std::env::vars_os() {
        if let Some(name) = name.to_str()
            && !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            command.arg(format!("--setenv={name}"));
        }
    }
    command.arg("--").arg(executable).arg("--emacs").args(args);
    command
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn blank_prompt_is_rejected_before_service_startup() {
        let error = start(
            Path::new("/missing-workspace"),
            None,
            None,
            None,
            None,
            Some(" \n "),
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "prompt must not be empty");
    }

    #[test]
    fn one_service_command_preserves_arguments_and_inherits_environment_by_name() {
        let arguments = vec![
            OsString::from("--model"),
            OsString::from("literal $value with spaces"),
        ];
        let command = service_command(
            Path::new("/tmp/work space"),
            Path::new("/tmp/private.log"),
            "test-unit",
            Path::new("/bin/zerostack"),
            &arguments,
        );
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(command.get_program(), "systemd-run");
        assert!(args.contains(&"--expand-environment=no".into()));
        assert!(args.contains(&"--working-directory=/tmp/work space".into()));
        assert!(args.contains(&"--property=StandardInput=null".into()));
        assert!(args.contains(&"--property=StandardError=append:/tmp/private.log".into()));
        assert!(
            args.iter()
                .filter_map(|arg| arg.strip_prefix("--setenv="))
                .all(|name| !name.contains('='))
        );
        assert!(args.ends_with(&[
            "--".into(),
            "/bin/zerostack".into(),
            "--emacs".into(),
            "--model".into(),
            "literal $value with spaces".into()
        ]));
    }

    #[test]
    fn generates_pinned_identity_and_rejects_recursive_or_invalid_launches() {
        let mut args = vec!["--no-tools".into()];
        let id = launch_identity(&mut args).unwrap().0;
        assert!(uuid::Uuid::parse_str(&id).is_ok());
        assert_eq!(launch_identity(&mut args).unwrap().0, id);
        for args in [
            ["--emacs-launch"],
            ["--emacs"],
            ["--emacs-delete-session=anything"],
            ["--emacs-list"],
            ["--subagent-live"],
            ["--print"],
            ["--subagent-session-id=invalid"],
        ] {
            assert!(launch_identity(&mut args.into_iter().map(Into::into).collect()).is_err());
        }
    }

    #[test]
    fn terminal_keeps_options_separate_from_prompt_text() {
        let args = terminal_args(
            [
                "zerostack",
                "same",
                "--name",
                "same",
                "-t",
                "read",
                "--tools=grep",
                "--no-color",
                "--",
                "--print",
                "--no-tools",
            ]
            .map(str::to_string),
        )
        .unwrap();
        let cli =
            crate::cli::Cli::try_parse_from(std::iter::once("zerostack".to_owned()).chain(args))
                .unwrap();
        assert_eq!(cli.name.as_deref(), Some("same"));
        assert_eq!(cli.tools, ["read", "grep"]);
        assert!(!cli.print && !cli.no_color && !cli.no_tools);
        assert!(cli.message.is_empty());
        assert!(terminal_args(["zerostack".to_string()]).unwrap().is_empty());
    }

    #[test]
    fn pinned_identity_precedes_positional_argument_boundary() {
        let mut args = vec!["--".into(), "literal message".into()];
        let id = launch_identity(&mut args).unwrap().0;
        let cli = crate::cli::Cli::try_parse_from(
            std::iter::once(OsString::from("zerostack")).chain(args),
        )
        .unwrap();
        assert_eq!(cli.subagent_session_id.as_deref(), Some(id.as_str()));
        assert_eq!(cli.message, vec!["literal message"]);
    }

    #[test]
    fn resume_uses_the_saved_identity_without_creating_a_new_session() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let previous = crate::session::storage::set_test_data_dir(Some(dir.clone()));
        let mut session = crate::session::Session::new("test", "test", 1000);
        session.name = "named session".into();
        crate::session::storage::save_session(&session).unwrap();
        let mut args = vec!["--session".into(), session.id[..8].into()];
        let result = launch_identity(&mut args);
        let named = launch_identity(&mut vec!["--session=named session".into()]);
        assert_eq!(named.unwrap().0, session.id.as_str());
        let continued = launch_identity(&mut vec!["--continue".into()]);
        let missing = launch_identity(&mut vec!["--session=missing".into()]);
        crate::session::storage::set_test_data_dir(previous);
        assert_eq!(result.unwrap().0, session.id.as_str());
        assert_eq!(continued.unwrap().0, session.id.as_str());
        assert!(missing.is_err());
        std::fs::remove_file(dir.join("sessions").join(format!("{}.json", session.id))).unwrap();
        std::fs::remove_dir(dir.join("sessions")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn rejects_missing_workspace() {
        let missing = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        assert!(start(&missing, None, None, None, None, None).await.is_err());
    }

    #[tokio::test]
    async fn rejects_file_workspace_and_empty_prompt() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::write(&path, "fixture").unwrap();
        assert!(start(&path, None, None, None, None, None).await.is_err());
        std::fs::remove_file(path).unwrap();
        assert!(
            start(&std::env::temp_dir(), None, None, None, None, Some(" "))
                .await
                .is_err()
        );
    }
}
