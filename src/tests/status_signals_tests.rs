#![cfg(unix)]

use crate::extras::status_signals::{BlockedReason, RunState, StatusSignals, blocked_scope};
use std::io::Read;
use std::os::unix::net::UnixListener;

fn temp_socket_path(name: &str) -> (std::path::PathBuf, UnixListener) {
    let dir = std::env::temp_dir().join(format!("zs_status_test_{}_{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let socket_path = dir.join("status.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    (socket_path, listener)
}

fn cleanup(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

#[test]
fn send_start_writes_expected_message() {
    let (socket_path, listener) = temp_socket_path("start");
    let ss = StatusSignals::new(socket_path.to_string_lossy().to_string());
    ss.send_start();

    let (mut stream, _) = listener.accept().unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "start\n");
    cleanup(&socket_path);
}

#[test]
fn send_stop_writes_expected_message() {
    let (socket_path, listener) = temp_socket_path("stop");
    let ss = StatusSignals::new(socket_path.to_string_lossy().to_string());
    ss.send_stop();

    let (mut stream, _) = listener.accept().unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "stop\n");
    cleanup(&socket_path);
}

#[test]
fn nonexistent_socket_does_not_panic() {
    let ss = StatusSignals::new("/tmp/definitely_nonexistent_status_socket_12345".to_string());
    ss.send_start();
    ss.send_stop();
    ss.send_git_conflict();
}

#[test]
fn send_git_conflict_writes_expected_message() {
    let (socket_path, listener) = temp_socket_path("conflict");
    let ss = StatusSignals::new(socket_path.to_string_lossy().to_string());
    ss.send_git_conflict();

    let (mut stream, _) = listener.accept().unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "git-conflict\n");
    cleanup(&socket_path);
}

fn read_one_line(listener: &UnixListener) -> String {
    let (mut stream, _) = listener.accept().unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).unwrap();
    buf
}

#[test]
fn send_blocked_permission_writes_expected_message() {
    let (socket_path, listener) = temp_socket_path("blocked");
    let ss = StatusSignals::new(socket_path.to_string_lossy().to_string());
    ss.send_blocked(BlockedReason::Permission);
    assert_eq!(read_one_line(&listener), "blocked:permission\n");
    cleanup(&socket_path);
}

#[test]
fn send_state_working_writes_expected_message() {
    let (socket_path, listener) = temp_socket_path("state");
    let ss = StatusSignals::new(socket_path.to_string_lossy().to_string());
    ss.send_state(RunState::Working);
    assert_eq!(read_one_line(&listener), "state:working\n");
    cleanup(&socket_path);
}

#[test]
fn blocked_scope_brackets_the_wait_and_releases_on_drop() {
    let (socket_path, listener) = temp_socket_path("scope");
    let ss = StatusSignals::new(socket_path.to_string_lossy().to_string());
    {
        let _guard = ss.blocked_scope(BlockedReason::Permission);
        assert_eq!(read_one_line(&listener), "blocked:permission\n");
        // The release line is written by Drop, not by the constructor.
        listener.set_nonblocking(true).unwrap();
        assert!(
            listener.accept().is_err(),
            "no state line before the guard drops"
        );
        listener.set_nonblocking(false).unwrap();
    }
    assert_eq!(read_one_line(&listener), "state:working\n");
    cleanup(&socket_path);
}

#[test]
fn optional_blocked_scope_is_none_without_a_socket() {
    assert!(blocked_scope(None, BlockedReason::Permission).is_none());
}

#[test]
fn optional_blocked_scope_still_brackets_when_enabled() {
    let (socket_path, listener) = temp_socket_path("opt_scope");
    let ss = StatusSignals::new(socket_path.to_string_lossy().to_string());
    {
        let guard = blocked_scope(Some(&ss), BlockedReason::Permission);
        assert!(guard.is_some());
        assert_eq!(read_one_line(&listener), "blocked:permission\n");
    }
    assert_eq!(read_one_line(&listener), "state:working\n");
    cleanup(&socket_path);
}
