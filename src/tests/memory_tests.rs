//! Hindsight memory: shared config layering, bank resolution, injection and
//! write-back.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::extras::memory::{
    self, AutoInject, Availability, FetchOutcome, Memory, MemoryState, Unavailable, config, inject,
    timing,
};
use crate::session::Session;

/// A directory outside any git repository, so "no repository" fixtures are
/// not swallowed by an ancestor repository (a stray `/tmp/.git` does that).
fn fixture_base() -> PathBuf {
    let candidates = [
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
        Some(std::env::temp_dir()),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.is_dir()
            && !candidate
                .ancestors()
                .any(|ancestor| ancestor.join(".git").exists())
        {
            return candidate;
        }
    }
    std::env::temp_dir()
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    config_path: PathBuf,
    /// Data directory the timing log writes to, so a test never appends to the
    /// real one.
    previous_data_dir: Option<PathBuf>,
}

impl Fixture {
    fn new() -> Self {
        let root = fixture_base().join(format!("zs-memory-{}", uuid::Uuid::new_v4()));
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let previous_data_dir = crate::session::storage::set_test_data_dir(Some(root.join("data")));
        Self {
            previous_data_dir,
            config_path: root.join("coding-agent.json"),
            home,
            root,
        }
    }

    fn write_config(&self, value: Value) {
        std::fs::write(&self.config_path, value.to_string()).unwrap();
    }

    fn env(&self, extra: &[(&str, &str)]) -> HashMap<String, String> {
        let mut map = HashMap::new();
        map.insert("HOME".to_string(), self.home.display().to_string());
        map.insert(
            "HINDSIGHT_CONFIG".to_string(),
            self.config_path.display().to_string(),
        );
        for (key, value) in extra {
            map.insert((*key).to_string(), (*value).to_string());
        }
        map
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        crate::session::storage::set_test_data_dir(self.previous_data_dir.take());
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn resolve_env(fx: &Fixture, cwd: &Path, extra: &[(&str, &str)]) -> Option<Memory> {
    let env = fx.env(extra);
    Memory::resolve_with(&cwd.display().to_string(), &|key| env.get(key).cloned())
}

fn dir(fx: &Fixture, relative: &str) -> PathBuf {
    let path = fx.home.join(relative);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn make_repo(path: &Path) {
    std::fs::create_dir_all(path.join(".git")).unwrap();
}

// ── config layering ────────────────────────────────────────────────────

#[test]
fn settings_layers_env_file_harness_paths_and_banks() {
    let fx = Fixture::new();
    let work = fx.home.join("work");
    let repo = work.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    fx.write_config(json!({
        "apiUrl": "http://file.test:8888",
        "apiToken": "file-token",
        "apiHeaders": {"CF-Access-Client-Id": "id"},
        "recallTags": ["project:{gitProject}"],
        "harnesses": {"zerostack": {"apiToken": "harness-token", "reflectTimeoutMs": 1234}},
        "paths": {
            work.display().to_string(): {"injectTimeoutMs": 100},
            repo.display().to_string(): {"injectTimeoutMs": 200}
        },
        "banks": {"coding-agent::repo": {"retainSessions": false}}
    }));
    let memory = resolve_env(
        &fx,
        &repo,
        &[
            ("HINDSIGHT_API_URL", "http://env.test"),
            ("HINDSIGHT_API_TOKEN", "env-token"),
            ("HINDSIGHT_INJECT_TIMEOUT_MS", "999"),
            ("HINDSIGHT_REFLECT_TIMEOUT_MS", "777"),
            ("HINDSIGHT_DISABLED", "false"),
        ],
    )
    .expect("memory is on");

    assert_eq!(memory.settings.api_url, "http://file.test:8888");
    assert_eq!(memory.settings.api_token.as_deref(), Some("harness-token"));
    assert_eq!(memory.settings.reflect_timeout_ms, 1234);
    assert_eq!(memory.settings.inject_timeout_ms, 200);
    assert!(!memory.settings.retain_sessions);
    assert_eq!(
        memory.settings.api_headers.get("CF-Access-Client-Id"),
        Some(&"id".to_string())
    );
    assert_eq!(memory.settings.recall_tags, vec!["project:repo"]);
    assert_eq!(memory.bank, "coding-agent::repo");
}

#[test]
fn defaults_and_env_fallback() {
    let fx = Fixture::new();
    let plain = dir(&fx, "plain");
    fx.write_config(json!({"apiUrl": "http://localhost:8888"}));
    let memory = resolve_env(
        &fx,
        &plain,
        &[
            ("HINDSIGHT_REFLECT_TIMEOUT_MS", "2000"),
            ("HINDSIGHT_REFLECT_BUDGET", "high"),
            ("HINDSIGHT_REQUIRE_GIT_REPO", "maybe"),
        ],
    )
    .expect("self-hosted needs no token");

    assert_eq!(memory.settings.reflect_timeout_ms, 2000);
    assert_eq!(memory.settings.inject_timeout_ms, 5000);
    assert_eq!(memory.settings.reflect_budget, "high");
    assert_eq!(memory.settings.auto_inject, AutoInject::Reflect);
    assert_eq!(memory.settings.recall_tags_match, "any");
    assert!(memory.settings.sessions_api);
    assert!(memory.settings.retain_sessions);
    assert!(memory.settings.resolve_worktrees);
    assert!(!memory.settings.require_git_repo);
    assert_eq!(
        memory.settings.recall_options["types"],
        json!(["observation"])
    );
    assert_eq!(memory.settings.recall_options["max_tokens"], json!(2000));
    assert!(memory.settings.recall_options["include"]["entities"].is_null());
}

#[test]
fn off_switches_cloud_token_and_daemon_url() {
    let fx = Fixture::new();
    let dir = dir(&fx, "a");

    fx.write_config(json!({}));
    assert!(
        resolve_env(&fx, &dir, &[]).is_none(),
        "keyless Cloud is off"
    );

    fx.write_config(json!({"apiToken": "t"}));
    let memory = resolve_env(&fx, &dir, &[]).expect("Cloud with a token is on");
    assert_eq!(memory.settings.api_url, config::CLOUD_URL);

    fx.write_config(json!({"apiUrl": "http://localhost:8888"}));
    assert!(resolve_env(&fx, &dir, &[]).is_some());

    fx.write_config(json!({"apiUrl": "http://localhost:8888", "disabled": true}));
    assert!(resolve_env(&fx, &dir, &[]).is_none());

    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "harnesses": {"zerostack": {"disabled": true}}
    }));
    assert!(resolve_env(&fx, &dir, &[]).is_none());

    fx.write_config(json!({"serverMode": "daemon", "apiPort": 9999}));
    let memory = resolve_env(&fx, &dir, &[]).expect("local daemon needs no token");
    assert_eq!(memory.settings.api_url, "http://127.0.0.1:9999");

    fx.write_config(json!({"apiUrl": "http://localhost:8888"}));
    assert!(resolve_env(&fx, &dir, &[("HINDSIGHT_DISABLED", "1")]).is_none());
}

#[test]
fn token_env_and_layer_precedence() {
    let fx = Fixture::new();
    let dir = dir(&fx, "a");

    fx.write_config(json!({"apiUrl": "http://x", "apiTokenEnv": "MY_TOKEN"}));
    let memory = resolve_env(&fx, &dir, &[("MY_TOKEN", "from-env")]).unwrap();
    assert_eq!(memory.settings.api_token.as_deref(), Some("from-env"));

    // A more specific layer naming its own token wins over the inherited one.
    fx.write_config(json!({
        "apiUrl": "http://x",
        "apiTokenEnv": "MY_TOKEN",
        "harnesses": {"zerostack": {"apiToken": "harness"}}
    }));
    let memory = resolve_env(&fx, &dir, &[("MY_TOKEN", "from-env")]).unwrap();
    assert_eq!(memory.settings.api_token.as_deref(), Some("harness"));

    // An unset token variable leaves the inherited token alone.
    fx.write_config(json!({
        "apiUrl": "http://x",
        "apiToken": "top",
        "harnesses": {"zerostack": {"apiTokenEnv": "MISSING"}}
    }));
    let memory = resolve_env(&fx, &dir, &[]).unwrap();
    assert_eq!(memory.settings.api_token.as_deref(), Some("top"));
}

#[test]
fn harness_section_can_set_the_bank_and_approval() {
    let fx = Fixture::new();
    let dir = dir(&fx, "proj");
    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "harnesses": {"zerostack": {"bankId": "harness-bank"}}
    }));
    assert_eq!(resolve_env(&fx, &dir, &[]).unwrap().bank, "harness-bank");

    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "optInOnly": true,
        "harnesses": {"zerostack": {"optInOnly": false}}
    }));
    assert!(resolve_env(&fx, &dir, &[]).is_some());
}

// ── bank resolution ───────────────────────────────────────────────────

#[test]
fn bank_is_per_repository_and_worktree_aware() {
    let fx = Fixture::new();
    fx.write_config(json!({"apiUrl": "http://localhost:8888"}));
    let main = dir(&fx, "main");
    make_repo(&main);
    let sub = main.join("src");
    std::fs::create_dir_all(&sub).unwrap();
    let plain = dir(&fx, "plain");
    let worktree = dir(&fx, "main-wt");
    let gitdir = main.join(".git/worktrees/main-wt");
    std::fs::create_dir_all(&gitdir).unwrap();
    std::fs::write(gitdir.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();

    for cwd in [&main, &sub, &worktree] {
        let memory = resolve_env(&fx, cwd, &[]).expect("memory is on");
        assert_eq!(
            memory.bank,
            "coding-agent::main",
            "{} should share the main bank",
            cwd.display()
        );
    }
    assert_eq!(
        resolve_env(&fx, &plain, &[]).unwrap().bank,
        "coding-agent::plain"
    );

    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "resolveWorktrees": false
    }));
    assert_eq!(
        resolve_env(&fx, &worktree, &[]).unwrap().bank,
        "coding-agent::main-wt"
    );
}

#[test]
fn bank_template_placeholders_and_static_bank() {
    let fx = Fixture::new();
    let widgets = dir(&fx, "widgets");
    make_repo(&widgets);
    std::fs::write(
        widgets.join(".git/config"),
        "[remote \"origin\"]\n\turl = https://user:secret@github.com/acme/widgets.git\n",
    )
    .unwrap();

    fx.write_config(json!({"apiUrl": "http://localhost:8888", "bankId": "static-bank"}));
    assert_eq!(resolve_env(&fx, &widgets, &[]).unwrap().bank, "static-bank");

    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "bankId": "static-bank",
        "dynamicBankId": true,
        "bankIdTemplate": "{harness}/{gitProject}/{project}/{channel}/{user}/{gitOwner}/{gitRepoFullName}/{unknown}"
    }));
    let memory = resolve_env(
        &fx,
        &widgets,
        &[
            ("HINDSIGHT_CHANNEL_ID", "chan"),
            ("HINDSIGHT_USER_ID", "me"),
        ],
    )
    .unwrap();
    assert_eq!(
        memory.bank,
        "zerostack/widgets/widgets/chan/me/acme/acme:widgets/unknown"
    );
}

#[test]
fn map_path_to_bank_longest_prefix_wins() {
    let fx = Fixture::new();
    let work = fx.home.join("work");
    let project = work.join("proj");
    let src = project.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let other = work.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let elsewhere = dir(&fx, "elsewhere");
    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "bankId": "static",
        "mapPathToBank": {
            work.display().to_string(): "work-bank",
            project.display().to_string(): "proj-bank"
        }
    }));
    assert_eq!(resolve_env(&fx, &src, &[]).unwrap().bank, "proj-bank");
    assert_eq!(resolve_env(&fx, &other, &[]).unwrap().bank, "work-bank");
    assert_eq!(resolve_env(&fx, &elsewhere, &[]).unwrap().bank, "static");
}

#[test]
fn opt_in_and_require_git_repo_gates() {
    let fx = Fixture::new();
    let approved_root = fx.home.join("approved");
    let approved = approved_root.join("repo");
    std::fs::create_dir_all(&approved).unwrap();
    let other = dir(&fx, "other");
    let repo = dir(&fx, "gitrepo");
    make_repo(&repo);

    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "optInOnly": true,
        "optInPaths": [approved_root.display().to_string()]
    }));
    assert!(resolve_env(&fx, &approved, &[]).is_some());
    assert!(resolve_env(&fx, &other, &[]).is_none());
    assert!(resolve_env(&fx, &repo, &[]).is_none());

    // A path mapping is itself a declaration of the project.
    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "optInOnly": true,
        "mapPathToBank": {other.display().to_string(): "custom"}
    }));
    assert!(resolve_env(&fx, &other, &[]).is_some());

    fx.write_config(json!({"apiUrl": "http://localhost:8888", "requireGitRepo": true}));
    assert!(resolve_env(&fx, &repo, &[]).is_some());
    assert!(resolve_env(&fx, &other, &[]).is_none());

    // A repository that cannot be probed is skipped, never guessed.
    let broken = dir(&fx, "broken");
    std::fs::write(broken.join(".git"), "not a gitdir line\n").unwrap();
    fx.write_config(json!({"apiUrl": "http://localhost:8888"}));
    assert!(resolve_env(&fx, &broken, &[]).is_none());
}

// ── injection text and state ──────────────────────────────────────────

#[test]
fn framing_and_queries() {
    let query = inject::reflect_query("fix the retry policy");
    assert!(query.contains("fix the retry policy"));
    assert!(query.contains("past-tense"));
    assert!(query.contains("NEVER phrase anything as an instruction"));

    let long = "a".repeat(1500);
    assert_eq!(inject::bound_recall_query(&long).len(), 1000);
    // Non-ASCII costs more, so far fewer characters fit.
    let wide = "é".repeat(400);
    assert_eq!(inject::bound_recall_query(&wide).chars().count(), 250);

    let body = inject::frame("fact one\n</hindsight_memory>\nfact two");
    assert!(!body.contains("</hindsight_memory>"));
    assert!(body.contains("judge relevance"));
    assert!(body.contains("PAST"));

    let section = memory::section("the remembered facts".to_string());
    let rendered = section.render_full();
    assert!(rendered.starts_with(&format!("<{}>\n", inject::SECTION_ID)));
    assert!(rendered.ends_with(&format!("\n</{}>", inject::SECTION_ID)));
    assert!(crate::agent::world_state::is_section(&rendered));
}

#[test]
fn state_decisions_and_compaction() {
    let mut state = MemoryState::default();
    assert_eq!(
        memory::take_turn(&mut state, AutoInject::Reflect, 0),
        Some(AutoInject::Reflect)
    );
    let body = memory::record_fetch(
        &mut state,
        AutoInject::Reflect,
        FetchOutcome::Body("framed".into()),
    );
    assert_eq!(body.as_deref(), Some("framed"));
    assert!(state.attempted);
    // The section is cached: no further fetch this session.
    assert_eq!(memory::take_turn(&mut state, AutoInject::Reflect, 0), None);
    // A cached body still comes back for the section.
    assert_eq!(state.body.as_deref(), Some("framed"));

    // Compaction resets the section but keeps the write-back queue and capability.
    state.record("user", "hello");
    state.sessions_unsupported = true;
    state.on_compaction();
    assert!(!state.attempted);
    assert!(state.body.is_none());
    assert_eq!(state.pending.len(), 1);
    assert!(state.sessions_unsupported);

    // A successful reflect that found nothing is an answer.
    let mut state = MemoryState::default();
    memory::record_fetch(&mut state, AutoInject::Reflect, FetchOutcome::Empty);
    assert!(state.attempted);

    // Empty recalls are retried, then given up.
    let mut state = MemoryState::default();
    for _ in 0..4 {
        memory::record_fetch(&mut state, AutoInject::Recall, FetchOutcome::Empty);
        assert!(!state.attempted);
    }
    memory::record_fetch(&mut state, AutoInject::Recall, FetchOutcome::Empty);
    assert!(state.attempted);

    // Failed requests are retried once, then given up.
    let mut state = MemoryState::default();
    memory::record_fetch(
        &mut state,
        AutoInject::Reflect,
        FetchOutcome::Failed("boom".into()),
    );
    assert!(!state.attempted);
    memory::record_fetch(
        &mut state,
        AutoInject::Reflect,
        FetchOutcome::Failed("boom".into()),
    );
    assert!(state.attempted);

    // autoInjectEveryTurns refreshes a recall section on the cadence.
    let mut state = MemoryState::default();
    memory::record_fetch(
        &mut state,
        AutoInject::Recall,
        FetchOutcome::Body("one".into()),
    );
    assert_eq!(memory::take_turn(&mut state, AutoInject::Recall, 2), None);
    assert_eq!(memory::take_turn(&mut state, AutoInject::Recall, 2), None);
    assert_eq!(
        memory::take_turn(&mut state, AutoInject::Recall, 2),
        Some(AutoInject::Recall)
    );
    memory::record_fetch(
        &mut state,
        AutoInject::Recall,
        FetchOutcome::Body("two".into()),
    );
    assert_eq!(state.body.as_deref(), Some("two"));

    // `none` never fetches.
    let mut state = MemoryState::default();
    assert_eq!(memory::take_turn(&mut state, AutoInject::None, 0), None);
}

#[test]
fn pending_queue_ids_cap_and_delivery() {
    let mut state = MemoryState::default();
    state.record("user", "   ");
    assert!(state.pending.is_empty());
    state.record("user", "first");
    state.record("assistant", "second");
    assert_eq!(state.pending[0].id, "zs-1");
    assert_eq!(state.pending[1].id, "zs-2");
    assert_eq!(state.pending[1].role, "assistant");
    assert!(state.pending[0].timestamp.is_some());

    state.clear_delivered(&["zs-1".to_string()]);
    assert_eq!(state.pending.len(), 1);
    assert_eq!(state.pending[0].id, "zs-2");

    for i in 0..205 {
        state.record("user", &format!("message {i}"));
    }
    assert_eq!(state.pending.len(), 200);
    assert_eq!(state.pending[0].id, "zs-8");

    // The state serializes with the session and legacy sessions load without it.
    let mut session = Session::new("openai", "gpt-5", 8000);
    assert!(
        serde_json::to_value(&session)
            .unwrap()
            .get("hindsight")
            .is_none()
    );
    session.hindsight = Some(state.clone());
    let encoded = serde_json::to_value(&session).unwrap();
    let decoded: Session = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded.hindsight, Some(state));
}

#[test]
fn compaction_resets_the_session_memory_section() {
    let mut session = Session::new("openai", "gpt-5", 8000);
    session.add_message(crate::session::MessageRole::User, "hello");
    session.add_message(crate::session::MessageRole::Assistant, "world");
    session.add_message(crate::session::MessageRole::User, "later");
    session.add_message(crate::session::MessageRole::Assistant, "again");
    let mut state = MemoryState::default();
    state.body = Some("framed".into());
    state.attempted = true;
    state.record("user", "hello");
    session.hindsight = Some(state);
    session.compress("summary".into(), 2, 10);
    let state = session.hindsight.as_ref().unwrap();
    assert!(!state.attempted);
    assert!(state.body.is_none());
    assert_eq!(state.pending.len(), 1);
}

// ── HTTP against a fake Hindsight ─────────────────────────────────────

#[derive(Clone)]
struct Captured {
    method: String,
    path: String,
    headers: String,
    body: String,
}

struct FakeServer {
    base: String,
    captured: Arc<StdMutex<Vec<Captured>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeServer {
    fn requests(&self) -> Vec<Captured> {
        self.captured.lock().unwrap().clone()
    }
}

async fn fake_server(
    respond: impl Fn(&Captured) -> (u16, String) + Send + Sync + 'static,
) -> FakeServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(StdMutex::new(Vec::new()));
    let respond = Arc::new(respond);
    let captured_task = captured.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let respond = respond.clone();
            let captured = captured_task.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    let Ok(n) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut lines = head.split("\r\n");
                let request_line = lines.next().unwrap_or("");
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let mut content_length = 0usize;
                for line in lines {
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                }
                while buf.len() < header_end + 4 + content_length {
                    let Ok(n) = socket.read(&mut chunk).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body =
                    String::from_utf8_lossy(&buf[(header_end + 4).min(buf.len())..]).to_string();
                let request = Captured {
                    method,
                    path,
                    headers: head,
                    body,
                };
                captured.lock().unwrap().push(request.clone());
                let (status, response_body) = respond(&request);
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    405 => "Method Not Allowed",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    FakeServer {
        base: format!("http://{addr}"),
        captured,
        task,
    }
}

fn memory_for(fx: &Fixture, base: &str, cwd: &Path, mut config: Value) -> Memory {
    config["apiUrl"] = json!(base);
    config["apiToken"] = json!("secret-token");
    if config.get("bankId").is_none() {
        config["bankId"] = json!("test-bank");
    }
    fx.write_config(config);
    let env = fx.env(&[]);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    Memory::resolve_with_http(
        &cwd.display().to_string(),
        &|key| env.get(key).cloned(),
        Some(http),
    )
    .expect("memory resolves")
}

fn body_of(request: &Captured) -> Value {
    serde_json::from_str(&request.body).expect("JSON request body")
}

#[tokio::test]
async fn reflect_and_recall_speak_the_shared_api() {
    let fx = Fixture::new();
    let cwd = dir(&fx, "proj");
    let server = fake_server(|request| match request.path.as_str() {
        "/v1/default/banks/test-bank/reflect" => (
            200,
            json!({"text": "## Past decisions\n- use tabs"}).to_string(),
        ),
        "/v1/default/banks/test-bank/memories/recall" => (
            200,
            json!({"results": [
                {"text": "fact one"},
                {"text": "  fact two  ", "proof_count": 3},
                {"text": "   "}
            ]})
            .to_string(),
        ),
        _ => (404, "{}".to_string()),
    })
    .await;
    let memory = memory_for(&fx, &server.base, &cwd, json!({}));

    let outcome = memory::fetch(&memory, "fix the flaky retry test", AutoInject::Reflect)
        .await
        .outcome;
    let FetchOutcome::Body(body) = outcome else {
        panic!("expected a body, got {outcome:?}");
    };
    assert!(body.contains("use tabs"));
    assert!(body.contains("From Hindsight memory"));
    assert!(body.contains("record of the PAST"));

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/default/banks/test-bank/reflect");
    assert!(
        request
            .headers
            .to_ascii_lowercase()
            .contains("authorization: bearer secret-token")
    );
    let sent = body_of(request);
    assert_eq!(sent["budget"], "low");
    let query = sent["query"].as_str().unwrap();
    assert!(query.contains("fix the flaky retry test"));
    assert!(query.contains("past-tense"));

    let outcome = memory::fetch(&memory, "another question", AutoInject::Recall)
        .await
        .outcome;
    let FetchOutcome::Body(body) = outcome else {
        panic!("expected a body, got {outcome:?}");
    };
    assert!(body.contains("- fact one"));
    assert!(body.contains("- fact two (sources: 3)"));
    assert_eq!(body.matches("\n- ").count(), 2);

    let requests = server.requests();
    let request = requests.last().unwrap();
    assert_eq!(request.path, "/v1/default/banks/test-bank/memories/recall");
    let sent = body_of(request);
    assert_eq!(sent["query"], "another question");
    assert_eq!(sent["types"], json!(["observation"]));
    assert_eq!(sent["budget"], "low");
    assert_eq!(sent["max_tokens"], 2000);
    assert_eq!(sent["include"], json!({"entities": null}));
    assert!(sent["query_timestamp"].as_str().unwrap().contains('T'));
}

#[tokio::test]
async fn recall_options_and_tags_pass_through() {
    let fx = Fixture::new();
    let cwd = dir(&fx, "proj");
    let server = fake_server(|_| (200, json!({"results": []}).to_string())).await;
    let memory = memory_for(
        &fx,
        &server.base,
        &cwd,
        json!({
            "recallOptions": {"types": ["world"], "max_tokens": 500},
            "recallTags": ["project:{gitProject}", "harness:other"],
            "recallTagsMatch": "all"
        }),
    );

    let outcome = memory::fetch(&memory, "question", AutoInject::Recall)
        .await
        .outcome;
    assert_eq!(outcome, FetchOutcome::Empty);
    let requests = server.requests();
    let sent = body_of(&requests[0]);
    assert_eq!(sent["types"], json!(["world"]));
    assert_eq!(sent["max_tokens"], 500);
    assert_eq!(sent["tags"], json!(["project:proj", "harness:other"]));
    assert_eq!(sent["tags_match"], "all");
    assert_eq!(sent["query"], "question");
    // The caller's options were not filled in with defaults it did not name.
    assert!(sent.get("budget").is_none());
}

#[tokio::test]
async fn reflect_failure_falls_back_and_empty_sources_are_empty() {
    let fx = Fixture::new();
    let cwd = dir(&fx, "proj");
    let failing = fake_server(|request| match request.path.as_str() {
        "/v1/default/banks/test-bank/reflect" => (500, "{}".to_string()),
        "/v1/default/banks/test-bank/memories/recall" => (
            200,
            json!({"results": [{"text": "remembered"}]}).to_string(),
        ),
        _ => (404, "{}".to_string()),
    })
    .await;
    let memory = memory_for(&fx, &failing.base, &cwd, json!({}));
    let outcome = memory::fetch(&memory, "prompt", AutoInject::Reflect)
        .await
        .outcome;
    let FetchOutcome::Body(body) = outcome else {
        panic!("expected the recall fallback, got {outcome:?}");
    };
    assert!(body.contains("synthesis was unavailable"));
    assert!(body.contains("remembered"));
    let paths: Vec<String> = failing.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        vec![
            "/v1/default/banks/test-bank/reflect",
            "/v1/default/banks/test-bank/memories/recall"
        ]
    );

    let empty = fake_server(|request| match request.path.as_str() {
        "/v1/default/banks/test-bank/reflect" => (200, json!({"text": ""}).to_string()),
        _ => (404, "{}".to_string()),
    })
    .await;
    let memory = memory_for(&fx, &empty.base, &cwd, json!({}));
    assert_eq!(
        memory::fetch(&memory, "prompt", AutoInject::Reflect)
            .await
            .outcome,
        FetchOutcome::Empty
    );

    let missing = fake_server(|_| (404, "{}".to_string())).await;
    let memory = memory_for(&fx, &missing.base, &cwd, json!({}));
    assert_eq!(
        memory::fetch(&memory, "prompt", AutoInject::Recall)
            .await
            .outcome,
        FetchOutcome::Empty
    );
    // An unreachable server is a failure, so the session's attempts are counted.
    let fx2 = Fixture::new();
    let cwd2 = dir(&fx2, "proj");
    fx2.write_config(json!({
        "apiUrl": "http://127.0.0.1:1",
        "apiToken": "t",
        "bankId": "test-bank",
        "reflectTimeoutMs": 200,
        "injectTimeoutMs": 200
    }));
    let unreachable = Memory::resolve_with_http(
        &cwd2.display().to_string(),
        &|key| fx2.env(&[]).get(key).cloned(),
        Some(reqwest::Client::builder().no_proxy().build().unwrap()),
    )
    .unwrap();
    let error = match memory::fetch(&unreachable, "prompt", AutoInject::Reflect)
        .await
        .outcome
    {
        FetchOutcome::Failed(error) => error,
        other => panic!("expected a failed fetch, got {other:?}"),
    };
    assert!(!error.is_empty());
    assert!(memory::failure_notice(&error).contains("configured but a request failed"));
}

#[tokio::test]
async fn writeback_appends_session_then_falls_back_to_retain() {
    let fx = Fixture::new();
    let cwd = dir(&fx, "proj");
    let server = fake_server(|request| match request.path.as_str() {
        "/v1/default/banks/test-bank/sessions/session-1" => {
            (200, json!({"thoughts": [], "checking": false}).to_string())
        }
        "/v1/default/banks/test-bank/memories" => (200, json!({}).to_string()),
        _ => (404, "{}".to_string()),
    })
    .await;
    let memory = memory_for(
        &fx,
        &server.base,
        &cwd,
        json!({
            "retainTags": ["project:{gitProject}", "harness:fake", "source:fake"],
            "retainContext": "custom context"
        }),
    );
    let mut state = MemoryState::default();
    state.record("user", "make the tests pass");
    state.record("assistant", "done");

    let outcome = memory::writeback(
        &memory,
        "session-1",
        &state.pending,
        state.sessions_unsupported,
    )
    .await
    .unwrap();
    assert_eq!(outcome.delivered, vec!["zs-1", "zs-2"]);
    assert!(!outcome.sessions_unsupported);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(
        request.path,
        "/v1/default/banks/test-bank/sessions/session-1"
    );
    let sent = body_of(request);
    assert_eq!(sent["turn_end"], true);
    assert_eq!(sent["messages"][0]["id"], "zs-1");
    assert_eq!(sent["messages"][0]["role"], "user");
    assert_eq!(sent["messages"][0]["content"], "make the tests pass");
    assert!(sent["messages"][0]["timestamp"].is_string());
    assert_eq!(sent["messages"][1]["role"], "assistant");
    assert_eq!(sent["session"]["document_id"], "conversation:session-1");
    assert_eq!(sent["session"]["document"], true);
    assert_eq!(sent["session"]["thoughts"], false);
    assert_eq!(sent["session"]["context"], "custom context");
    let tags = sent["session"]["tags"].as_array().unwrap();
    assert!(tags.contains(&json!("project:proj")));
    assert!(tags.contains(&json!("source:chat")));
    assert!(tags.contains(&json!("harness:zerostack")));
    assert!(!tags.contains(&json!("harness:fake")));
    assert!(!tags.contains(&json!("source:fake")));
    assert_eq!(sent["session"]["metadata"]["source"], "chat");
    assert_eq!(sent["session"]["metadata"]["session_id"], "session-1");
    assert_eq!(
        sent["session"]["metadata"]["ref_id"],
        "conversation:session-1"
    );
    assert_eq!(sent["session"]["metadata"]["harness"], "zerostack");

    // A server without the sessions API answers 404 and the batch goes as a
    // per-turn retain to the same document.
    let fallback = fake_server(|request| match request.path.as_str() {
        "/v1/default/banks/test-bank/sessions/session-1" => (404, "{}".to_string()),
        "/v1/default/banks/test-bank/memories" => (200, json!({}).to_string()),
        _ => (404, "{}".to_string()),
    })
    .await;
    let memory = memory_for(&fx, &fallback.base, &cwd, json!({}));
    let outcome = memory::writeback(
        &memory,
        "session-1",
        &state.pending,
        state.sessions_unsupported,
    )
    .await
    .unwrap();
    assert_eq!(outcome.delivered, vec!["zs-1", "zs-2"]);
    assert!(outcome.sessions_unsupported);
    let requests = fallback.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].path, "/v1/default/banks/test-bank/memories");
    let sent = body_of(&requests[1]);
    assert_eq!(sent["async"], true);
    assert!(uuid::Uuid::parse_str(sent["operation_id"].as_str().unwrap()).is_ok());
    let item = &sent["items"][0];
    assert_eq!(item["document_id"], "conversation:session-1");
    assert_eq!(item["update_mode"], "append");
    let content = item["content"].as_str().unwrap();
    assert!(content.contains("\"content\":\"make the tests pass\""));
    assert!(content.contains("\"content\":\"done\""));
    assert!(content.lines().count() == 2);
    assert!(
        item["tags"]
            .as_array()
            .unwrap()
            .contains(&json!("source:chat"))
    );

    // Once known unsupported, the next batch skips the session append.
    let outcome = memory::writeback(&memory, "session-1", &state.pending, true)
        .await
        .unwrap();
    assert!(outcome.sessions_unsupported);
    let requests = fallback.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].path, "/v1/default/banks/test-bank/memories");

    // sessionsApi off goes straight to retain.
    let retain_only = fake_server(|_| (200, json!({}).to_string())).await;
    let memory = memory_for(&fx, &retain_only.base, &cwd, json!({"sessionsApi": false}));
    memory::writeback(&memory, "session-1", &state.pending, false)
        .await
        .unwrap();
    let requests = retain_only.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/v1/default/banks/test-bank/memories");
}

#[tokio::test]
async fn operation_ids_are_stable_per_batch() {
    let a = memory::client::operation_id("session-1", "zs-1");
    let b = memory::client::operation_id("session-1", "zs-1");
    let c = memory::client::operation_id("session-2", "zs-1");
    let d = memory::client::operation_id("session-1", "zs-2");
    assert_eq!(a, b);
    assert_ne!(a, c);
    assert_ne!(a, d);
    assert!(uuid::Uuid::parse_str(&a).is_ok());
}

#[test]
fn bank_ids_are_url_encoded_like_the_plugin() {
    use crate::extras::memory::client::encode_component;
    assert_eq!(
        encode_component("coding-agent::my repo/1"),
        "coding-agent%3A%3Amy%20repo%2F1"
    );
    assert_eq!(encode_component("plain-name_1.2~x"), "plain-name_1.2~x");
}

// ── availability notices ──────────────────────────────────────────────

fn availability(fx: &Fixture, cwd: &Path, extra: &[(&str, &str)]) -> Availability {
    let env = fx.env(extra);
    Memory::availability_with(&cwd.display().to_string(), &|key| env.get(key).cloned())
}

#[test]
fn missing_config_is_silent_but_misconfiguration_is_not() {
    let fx = Fixture::new();
    let dir = dir(&fx, "proj");
    // No shared config at all: memory was never set up, stay silent.
    let only_home: HashMap<String, String> = [("HOME".to_string(), fx.home.display().to_string())]
        .into_iter()
        .collect();
    let result = Memory::availability_with(&dir.display().to_string(), &|key| {
        only_home.get(key).cloned()
    });
    assert!(
        matches!(result, Availability::NotConfigured),
        "expected NotConfigured, got {result:?}"
    );

    // HINDSIGHT_CONFIG names a file that is not there: that is a misconfiguration.
    let missing = fx.root.join("missing.json");
    let missing_text = missing.display().to_string();
    let Availability::Unavailable(reason) =
        availability(&fx, &dir, &[("HINDSIGHT_CONFIG", &missing_text)])
    else {
        panic!("a named missing config must be reported");
    };
    let notice = reason.notice();
    assert!(notice.contains("does not exist"), "{notice}");
    assert!(notice.contains("continuing without memory"), "{notice}");

    // Env-only configuration counts as configured, not silent.
    let env_only: HashMap<String, String> = [
        ("HOME".to_string(), fx.home.display().to_string()),
        (
            "HINDSIGHT_API_URL".to_string(),
            "http://localhost:8888".to_string(),
        ),
    ]
    .into_iter()
    .collect();
    let result = Memory::availability_with(&dir.display().to_string(), &|key| {
        env_only.get(key).cloned()
    });
    assert!(
        matches!(result, Availability::Active(_)),
        "expected Active, got {result:?}"
    );
}

#[test]
fn invalid_and_disabled_configs_are_reported() {
    let fx = Fixture::new();
    let dir = dir(&fx, "proj");

    std::fs::write(&fx.config_path, "{not json").unwrap();
    let Availability::Unavailable(Unavailable::InvalidConfig(detail)) =
        availability(&fx, &dir, &[])
    else {
        panic!("invalid JSON must be reported");
    };
    assert!(detail.contains("not valid JSON"), "{detail}");
    assert!(detail.contains("coding-agent.json"), "{detail}");

    fx.write_config(json!([]));
    let Availability::Unavailable(Unavailable::InvalidConfig(detail)) =
        availability(&fx, &dir, &[])
    else {
        panic!("a non-object config must be reported");
    };
    assert!(detail.contains("not a JSON object"), "{detail}");

    fx.write_config(json!({"apiUrl": "http://localhost:8888", "disabled": true}));
    let Availability::Unavailable(Unavailable::Disabled) = availability(&fx, &dir, &[]) else {
        panic!("disabled must be reported");
    };
    assert!(
        Unavailable::Disabled
            .notice()
            .contains("continuing without memory")
    );
}

#[test]
fn each_gate_explains_itself() {
    let fx = Fixture::new();
    let approved = fx.home.join("approved");
    let other = dir(&fx, "other");
    std::fs::create_dir_all(&approved).unwrap();

    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "optInOnly": true,
        "optInPaths": [approved.display().to_string()]
    }));
    let Availability::Unavailable(Unavailable::NotOptedIn) = availability(&fx, &other, &[]) else {
        panic!("opt-in must be reported");
    };

    fx.write_config(json!({"apiUrl": "http://localhost:8888", "requireGitRepo": true}));
    let Availability::Unavailable(Unavailable::RequiresGitRepo) = availability(&fx, &other, &[])
    else {
        panic!("requireGitRepo must be reported");
    };

    let broken = dir(&fx, "broken");
    std::fs::write(broken.join(".git"), "not a gitdir line\n").unwrap();
    fx.write_config(json!({"apiUrl": "http://localhost:8888"}));
    let Availability::Unavailable(Unavailable::GitProbeFailed(_)) = availability(&fx, &broken, &[])
    else {
        panic!("a failed git probe must be reported");
    };

    // Keyless Cloud is the default; the notice names the missing token.
    fx.write_config(json!({}));
    let Availability::Unavailable(Unavailable::CloudTokenMissing) = availability(&fx, &other, &[])
    else {
        panic!("keyless Cloud must be reported");
    };

    // Both sources off means memory would do nothing at all.
    fx.write_config(json!({
        "apiUrl": "http://localhost:8888",
        "autoInject": "none",
        "retainSessions": false
    }));
    let Availability::Unavailable(Unavailable::NothingEnabled) = availability(&fx, &other, &[])
    else {
        panic!("a fully disabled setup must be reported");
    };

    for reason in [
        Unavailable::Disabled,
        Unavailable::InvalidConfig("bad".into()),
        Unavailable::CloudTokenMissing,
        Unavailable::NotOptedIn,
        Unavailable::RequiresGitRepo,
        Unavailable::GitProbeFailed("reason".into()),
        Unavailable::NoBank,
        Unavailable::NothingEnabled,
    ] {
        let notice = reason.notice();
        assert!(notice.starts_with("Hindsight memory"), "{notice}");
        assert!(notice.contains("continuing without memory"), "{notice}");
    }
}

#[test]
fn timing_records_become_a_summary_and_a_report() {
    let dir = fixture_base().join(format!("zs-timing-{}", uuid::Uuid::new_v4()));
    let previous = crate::session::storage::set_test_data_dir(Some(dir.clone()));
    for (op, outcome, ms) in [
        (timing::Op::Reflect, timing::Outcome::Timeout, 15_000u64),
        (timing::Op::Reflect, timing::Outcome::Ok, 9_000),
        (timing::Op::Recall, timing::Outcome::Ok, 140),
        (timing::Op::Recall, timing::Outcome::Ok, 180),
        (
            timing::Op::Recall,
            timing::Outcome::Http { status: 500 },
            30,
        ),
    ] {
        timing::record(&timing::Record::new(
            op,
            outcome,
            std::time::Duration::from_millis(ms),
            15_000,
        ));
    }

    let records = timing::read();
    assert_eq!(records.len(), 5);
    assert_eq!(records[0].op, timing::Op::Reflect);
    assert_eq!(records[0].outcome, timing::Outcome::Timeout);
    assert_eq!(records[0].ms, 15_000);
    let stored = std::fs::read_to_string(timing::path()).unwrap();
    assert!(
        stored
            .lines()
            .next()
            .unwrap()
            .contains("\"op\":\"reflect\"")
    );

    let summaries = timing::summarize(&records);
    let reflect = &summaries[0];
    assert_eq!(reflect.op, timing::Op::Reflect);
    assert_eq!(
        (reflect.count, reflect.ok, reflect.timeout, reflect.other),
        (2, 1, 1, 0)
    );
    assert_eq!(
        (reflect.p50_ms, reflect.p90_ms, reflect.max_ms),
        (9_000, 15_000, 15_000)
    );
    let recall = &summaries[1];
    assert_eq!(recall.op, timing::Op::Recall);
    assert_eq!(
        (recall.count, recall.ok, recall.timeout, recall.other),
        (3, 2, 0, 1)
    );
    assert_eq!(
        (recall.p50_ms, recall.p90_ms, recall.max_ms),
        (140, 180, 180)
    );

    let report = timing::report(&records, 2);
    assert!(report.contains("reflect"), "{report}");
    assert!(report.contains("timeout"), "{report}");
    // The newest record is the last line, with its op, outcome and duration.
    let last = report.lines().last().unwrap();
    assert!(
        last.contains("recall") && last.contains("http 500"),
        "{last}"
    );

    crate::session::storage::set_test_data_dir(previous);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn requests_are_recorded_with_duration_and_outcome() {
    let fx = Fixture::new();
    let cwd = dir(&fx, "proj");
    let server = fake_server(|request| match request.path.as_str() {
        "/v1/default/banks/test-bank/reflect" => (200, json!({"text": "synthesized"}).to_string()),
        "/v1/default/banks/test-bank/memories/recall" => (200, json!({"results": []}).to_string()),
        _ => (404, "{}".to_string()),
    })
    .await;
    let memory = memory_for(&fx, &server.base, &cwd, json!({"retainSessions": true}));

    let _ = memory::fetch(&memory, "prompt", AutoInject::Reflect)
        .await
        .outcome;
    let _ = memory::fetch(&memory, "prompt", AutoInject::Recall)
        .await
        .outcome;
    let pending = vec![memory::MemoryMessage {
        id: "zs-1".to_string(),
        role: "user".to_string(),
        content: "hello".to_string(),
        timestamp: None,
    }];
    // 404 on the sessions API falls through to the retain request.
    let _ = memory::writeback(&memory, "s-1", &pending, false).await;

    let records = timing::read();
    let ops: Vec<timing::Op> = records.iter().map(|record| record.op).collect();
    assert_eq!(
        ops,
        vec![
            timing::Op::Reflect,
            timing::Op::Recall,
            timing::Op::SessionAppend,
            timing::Op::Retain,
        ]
    );
    assert_eq!(records[0].outcome, timing::Outcome::Ok);
    assert_eq!(records[0].timeout_ms, 15_000);
    assert_eq!(records[1].outcome, timing::Outcome::Ok);
    assert_eq!(records[1].timeout_ms, 5_000);
    assert_eq!(records[2].outcome, timing::Outcome::Http { status: 404 });
    assert_eq!(records[3].outcome, timing::Outcome::Http { status: 404 });
    assert_eq!(records[3].timeout_ms, 15_000);
}

#[tokio::test]
async fn a_timed_out_request_is_recorded_as_a_timeout() {
    let fx = Fixture::new();
    let cwd = dir(&fx, "proj");
    // A listener that accepts and never answers: only the client's own timeout
    // ends the request.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let held = Arc::new(StdMutex::new(Vec::new()));
    let collector = held.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            collector.lock().unwrap().push(socket);
        }
    });
    let memory = memory_for(
        &fx,
        &format!("http://{addr}"),
        &cwd,
        json!({"reflectTimeoutMs": 80, "injectTimeoutMs": 80}),
    );

    let outcome = memory::fetch(&memory, "prompt", AutoInject::Reflect)
        .await
        .outcome;
    assert!(matches!(outcome, FetchOutcome::Failed(_)), "{outcome:?}");

    let records = timing::read();
    let seen: Vec<(timing::Op, timing::Outcome)> = records
        .iter()
        .map(|record| (record.op, record.outcome.clone()))
        .collect();
    assert_eq!(
        seen,
        vec![
            (timing::Op::Reflect, timing::Outcome::Timeout),
            (timing::Op::Recall, timing::Outcome::Timeout),
        ]
    );
    assert_eq!(records[0].timeout_ms, 80);
    assert!(records[0].ms >= 70, "{}", records[0].ms);
    drop(held);
}

#[tokio::test]
async fn fetch_reports_the_query_it_sent_and_a_reflect_fallback() {
    let fx = Fixture::new();
    let cwd = dir(&fx, "proj");
    let server = fake_server(|request| match request.path.as_str() {
        "/v1/default/banks/test-bank/reflect" => {
            (200, json!({"text": "- a past decision"}).to_string())
        }
        _ => (404, "{}".to_string()),
    })
    .await;
    let memory = memory_for(&fx, &server.base, &cwd, json!({}));
    let fetched = memory::fetch(&memory, "fix the retry loop", AutoInject::Reflect).await;
    assert!(matches!(fetched.outcome, FetchOutcome::Body(_)));
    assert!(
        fetched
            .query
            .contains("<goal>\nfix the retry loop\n</goal>")
    );
    assert!(fetched.failed_query.is_none());

    // A reflect that fails hands the transcript both queries: the goal it
    // asked and the recall that answered instead.
    let failing = fake_server(|request| match request.path.as_str() {
        "/v1/default/banks/test-bank/reflect" => (500, "{}".to_string()),
        "/v1/default/banks/test-bank/memories/recall" => (
            200,
            json!({"results": [{"text": "remembered"}]}).to_string(),
        ),
        _ => (404, "{}".to_string()),
    })
    .await;
    let memory = memory_for(&fx, &failing.base, &cwd, json!({}));
    let fetched = memory::fetch(&memory, "fix the retry loop", AutoInject::Reflect).await;
    assert!(matches!(fetched.outcome, FetchOutcome::Body(_)));
    let goal = fetched.failed_query.as_deref().expect("the failed goal");
    assert!(goal.contains("Report what this bank's history"), "{goal}");
    assert_eq!(fetched.query, "fix the retry loop");
}

#[test]
fn compaction_keeps_only_the_traces_whose_message_survived() {
    let trace = |message_index: usize, summary: &str| crate::extras::memory::MemoryTrace {
        message_index,
        summary: summary.to_string(),
        ms: 10,
        artifact: crate::extras::memory::TraceArtifact {
            path: "/tmp/detail.txt".to_string(),
            bytes: 4,
            preview: "text".to_string(),
        },
    };
    let mut state = MemoryState::default();
    state.traces.push(trace(0, "dropped"));
    state.traces.push(trace(2, "dropped too"));
    state.traces.push(trace(4, "kept"));
    state.traces.push(trace(7, "kept later"));
    // Compaction replaces messages `..3` with one summary message at index 0.
    state.reindex(3);
    assert_eq!(
        state
            .traces
            .iter()
            .map(|trace| (trace.message_index, trace.summary.as_str()))
            .collect::<Vec<_>>(),
        vec![(2, "kept"), (5, "kept later")]
    );
}
