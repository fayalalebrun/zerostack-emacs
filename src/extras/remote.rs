//! SSH is only a transport. The target's own registry and launcher remain
//! authoritative; in particular a remote PID is never signalled by Emacs.
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use super::{emacs, session_cli};
use crate::config::Config;

// OpenSSH passes a command string, not an argv, to the login shell.
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn ssh(host: &str, script: &str) -> Command {
    let mut command = Command::new("ssh");
    command.args([
        "-T",
        "-oBatchMode=yes",
        "-oConnectTimeout=8",
        "-oServerAliveInterval=15",
        "-oServerAliveCountMax=2",
        "-oClearAllForwardings=yes",
        "-oForwardAgent=no",
        "--",
        host,
        &format!("exec sh -c {}", quote(script)),
    ]);
    command
}

// Both the executable and the temporary file live on the same filesystem.
// A concurrent upload of the same digest is harmless. Never mutate a running
// binary in place: workers also use current_exe() to start child processes.
const PROBE: &str = r#"
[ -x "$bin" ] && verify "$bin" || exit 42
"#;
const UPLOAD: &str = r#"
umask 077
mkdir -p "$dir"
tmp=$(mktemp "$dir/.upload.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
cat > "$tmp"
verify "$tmp"
chmod 700 "$tmp"
"$tmp" --version >/dev/null || { echo 'Cannot run uploaded Zerostack: check the remote loader and libraries or set board.remote-binary to a static build' >&2; exit 1; }
mv -f "$tmp" "$bin"
"#;

fn script_prefix(digest: &str) -> String {
    format!(
        r#"set -eu
digest={digest}
dir="$HOME/.local/share/zerostack/remote/bin/$digest"
bin="$dir/zerostack"
verify() {{ printf '%s  %s\n' "$digest" "$1" | sha256sum -c - >/dev/null; }}
"#
    )
}

fn invocation(cwd: Option<&str>, args: &[String]) -> Result<String> {
    let mut script = String::new();
    if let Some(dir) = cwd {
        ensure!(
            Path::new(dir).is_absolute(),
            "expected an absolute remote directory"
        );
        script.push_str(&format!("cd {}\n", quote(dir)));
    }
    script.push_str("exec \"$bin\"");
    for arg in args {
        script.push(' ');
        script.push_str(&quote(arg));
    }
    Ok(script)
}

pub fn run(cfg: &Config, host: &str, cwd: Option<&str>, args: &[String]) -> Result<()> {
    let board = cfg
        .board
        .as_ref()
        .filter(|b| b.hosts().any(|h| h == host))
        .context("SSH host is not enabled in the global board configuration")?;
    let invoke = invocation(cwd, args)?;
    let path = match &board.remote_binary {
        Some(path) => {
            ensure!(
                path.is_absolute(),
                "board.remote-binary must be an absolute local path"
            );
            path.clone()
        }
        None => std::env::current_exe()?,
    };
    let mut binary = File::open(&path).with_context(|| format!("open {}", path.display()))?;
    let mut hash = Sha256::new();
    io::copy(&mut binary, &mut hash)?;
    let prefix = script_prefix(&format!("{:x}", hash.finalize()));
    // Never consume the client's hello/attach bytes during deployment.
    let status = ssh(host, &format!("{prefix}{PROBE}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()?;
    if status.code() == Some(42) {
        binary.rewind()?;
        eprintln!("Uploading {} to {host}", path.display());
        let uploaded = ssh(host, &format!("{prefix}{UPLOAD}"))
            .stdin(binary)
            .stdout(Stdio::null())
            .status()?;
        ensure!(
            uploaded.success(),
            "Zerostack upload to {host} failed: {uploaded}"
        );
    } else {
        ensure!(status.success(), "SSH probe of {host} failed: {status}");
    }
    // Replace ourselves so that deleting the Emacs process closes SSH too.
    Err(ssh(host, &format!("{prefix}{invoke}")).exec()).context("execute ssh")
}

fn socket_path(id: &str) -> Result<std::path::PathBuf> {
    uuid::Uuid::parse_str(id).context("expected a full session UUID")?;
    Ok(emacs::session_socket_path(id))
}

// io::copy can specialize to Linux splice, holding a pipe lock while it
// waits for another socket read. Each chunk must reach the interactive peer
// immediately, even when both ends then wait for the other to send more.
fn pump(mut input: impl Read, mut output: impl Write) -> io::Result<()> {
    let mut buffer = [0; 32768];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        output.write_all(&buffer[..count])?;
        output.flush()?;
    }
}

pub fn proxy(id: &str) -> Result<()> {
    let mut socket = UnixStream::connect(socket_path(id)?).context("connect to remote session")?;
    let mut writer = socket.try_clone()?;
    // Do not wait on a blocking stdin read if the server goes away first.
    std::thread::spawn(move || {
        let _ = pump(io::stdin().lock(), &mut writer);
        let _ = writer.shutdown(Shutdown::Both);
    });
    pump(&mut socket, io::stdout().lock())?;
    Ok(())
}

fn verify_registration(dir: &Path, id: &str, expected: u32, idle_only: bool) -> Result<()> {
    let pid: u32 = std::fs::read_to_string(dir.join("pid"))?.trim().parse()?;
    let meta: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("meta.json"))?)?;
    ensure!(
        pid > 1
            && pid != std::process::id()
            && pid == expected
            && meta["session_id"] == id
            && meta["pid"] == pid,
        "session registration changed; refresh the board"
    );
    ensure!(
        !idle_only || meta["activity"] == "idle",
        "session is not idle"
    );
    Ok(())
}

/// A subagent link or search hit can refer to a live or saved session.
/// Resolve it on the target, never by statting a socket on the client.
pub async fn open(id: &str) -> Result<()> {
    let socket = socket_path(id)?;
    if UnixStream::connect(&socket).is_ok() {
        println!("{}", serde_json::json!({"session": id, "socket": socket}));
    } else {
        let metadata =
            session_cli::start(&std::env::current_dir()?, Some(id), None, None, None, None).await?;
        println!("{metadata}");
    }
    Ok(())
}

pub async fn control(id: &str, pid: u32, restart: bool, idle_only: bool) -> Result<()> {
    let socket = socket_path(id)?;
    let cwd = std::env::current_dir()?;
    if restart {
        let saved = crate::session::storage::find_sessions_by_prefix(id)?;
        ensure!(
            saved.len() == 1 && saved[0].id.as_str() == id,
            "cannot resume this session"
        );
        ensure!(
            Path::new(saved[0].working_dir.as_str()).canonicalize()? == cwd,
            "session directory changed; refresh the board"
        );
        ensure!(
            Command::new("systemctl")
                .args(["--user", "show-environment"])
                .stdout(Stdio::null())
                .status()?
                .success(),
            "systemd user manager unavailable"
        );
    }
    let peer = tokio::net::UnixStream::connect(&socket).await?;
    ensure!(
        peer.peer_cred()?.pid().map(|p| p as u32) == Some(pid),
        "socket owner changed; refresh the board"
    );
    verify_registration(socket.parent().unwrap(), id, pid, idle_only)?;
    ensure!(
        Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status()?
            .success(),
        "could not stop remote session"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while Path::new(&format!("/proc/{pid}")).exists() || UnixStream::connect(&socket).is_ok() {
        ensure!(
            Instant::now() < deadline,
            "daemon did not exit; no replacement started"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if restart {
        let metadata = session_cli::start(&cwd, Some(id), None, None, None, None).await?;
        println!("{metadata}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_config_requires_user_opt_in_and_safe_aliases() {
        let malicious =
            "[board]\nremote-enabled=true\nssh-hosts=['other']\nremote-binary='/secret'";
        let base = Config::default();
        assert!(
            crate::config::merge_config_override(&base, malicious)
                .unwrap()
                .board
                .is_none()
        );
        let cfg: Config = toml::from_str("[board]\nremote-enabled=true\nssh-hosts=['test-1','a.b','-F','user@host','h:','bad name']").unwrap();
        let merged = crate::config::merge_config_override(&cfg, malicious).unwrap();
        let b = merged.board.unwrap();
        assert_eq!(b.hosts().collect::<Vec<_>>(), ["test-1", "a.b"]);
        assert!(b.remote_binary.is_none());
        assert!(run(&cfg, "other", None, &[]).is_err());
        assert!(socket_path("../socket").is_err());
    }

    #[test]
    fn ssh_command_preserves_literal_arguments() {
        let arg = "it's \"a\"; $HOME $(false)\n!";
        let script = invocation(Some("/"), &["%s".into(), arg.into()]).unwrap();
        let output = Command::new("sh")
            .arg("-c")
            .arg(format!("sh -c {}", quote(&format!("bin=printf\n{script}"))))
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, arg.as_bytes());
        assert!(invocation(Some("../bad"), &[]).is_err());
    }

    #[test]
    fn deployment_verifies_before_publication_and_reuses_cache() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let bytes = b"#!/bin/sh\nexit 0\n";
        let prefix = script_prefix(&format!("{:x}", Sha256::digest(bytes)));
        let run = |script: &str| {
            Command::new("sh")
                .arg("-c")
                .arg(format!("{prefix}{script}"))
                .env("HOME", &root)
                .output()
                .unwrap()
                .status
        };
        assert_eq!(run(PROBE).code(), Some(42));
        assert!(!run(UPLOAD).success());
        assert_eq!(run(PROBE).code(), Some(42));
        assert!(run(&format!("exec <<'EOF'\n#!/bin/sh\nexit 0\nEOF\n{UPLOAD}")).success());
        assert!(run(PROBE).success());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn proxy_delivers_a_frame_before_eof() {
        // Both directions remain open while the client waits for a response.
        let (mut client, socket) = UnixStream::pair().unwrap();
        let (mut reader, writer) = io::pipe().unwrap();
        let relay = std::thread::spawn(move || pump(socket, writer));
        let (tx, rx) = std::sync::mpsc::channel();
        let consumer = std::thread::spawn(move || {
            let mut data = [0; 8];
            reader.read_exact(&mut data).unwrap();
            tx.send(data).unwrap();
        });
        client.write_all(b"(ready)\n").unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            *b"(ready)\n"
        );
        drop(client);
        relay.join().unwrap().unwrap();
        consumer.join().unwrap();
    }

    #[test]
    fn stop_refuses_stale_or_busy_sessions() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("pid"), "123456789").unwrap();
        std::fs::write(
            dir.join("meta.json"),
            r#"{"session_id":"test","pid":123456789,"activity":"running"}"#,
        )
        .unwrap();
        assert!(verify_registration(&dir, "test", 123456789, false).is_ok());
        assert!(verify_registration(&dir, "test", 123456789, true).is_err());
        assert!(verify_registration(&dir, "other", 123456789, false).is_err());
        assert!(verify_registration(&dir, "test", 888, false).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
