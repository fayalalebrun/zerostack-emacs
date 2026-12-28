//! Each BTW buffer uses a private channel on its existing chat. Use a worker,
//! not a second runner in this process: the shell, goals, subagent event sink,
//! live tool output and model policy all belong to one interactive session.
use super::*;
use crate::extras::program::live_image;
use anyhow::{Result, ensure};
use std::os::fd::{AsFd, OwnedFd};
use std::process::Stdio;
use tokio::sync::oneshot;

#[derive(Serialize, Deserialize)]
struct Snapshot {
    cli: Cli,
    cfg: Config,
    context: ContextFiles,
    session: Session,
    trace: Vec<CompactString>,
    #[serde(default)]
    context_tokens: u64,
    scratch: PathBuf,
    runtime: crate::RuntimeOverrides,
}

impl Snapshot {
    async fn capture(server: &Server) -> Result<Self> {
        ensure!(
            !server.read_only && !server.btw,
            "open BTW from a writable main chat"
        );
        let mut cli = server.cli.clone();
        cli.emacs = true;
        cli.no_session = true;
        cli.session = None;
        #[cfg(feature = "status-signals")]
        {
            cli.status_socket = None;
        }
        let context = server.context.lock().await.clone();
        let mut session = server.session.lock().await.clone();
        let context_tokens = session.effective_context_tokens();
        let state = server.mutable.lock().await;
        // Startup CLI flags must not override changes made in the live chat.
        cli.service_tier = session.service_tier;
        session.reasoning_enabled = state.reasoning_enabled;
        session.reasoning_effort = state.reasoning_effort.clone();
        let trace = state
            .active_response
            .iter()
            .filter(|_| state.running)
            .map(|(_, text)| text.as_str().into())
            .collect();
        let runtime = crate::RuntimeOverrides {
            mode: server
                .permission
                .as_ref()
                .map(|p| p.lock().unwrap_or_else(|e| e.into_inner()).mode()),
            #[cfg(feature = "subagents")]
            models: crate::extras::subagents::try_with_config(|s| s.model_options.clone()),
            #[cfg(feature = "subagents")]
            model_override: !crate::extras::subagents::follows_main_model(),
        };
        Ok(Self {
            cli,
            cfg: server.cfg.clone(),
            context,
            session,
            context_tokens,
            trace,
            scratch: server
                .registry_dir
                .join(format!("btw-{}", uuid::Uuid::new_v4())),
            runtime,
        })
    }

    fn into_buffer(mut self) -> Self {
        let inherited_context_tokens = if self.context_tokens > 0 {
            self.context_tokens
        } else {
            // An older daemon does not send the field; its serialized usage
            // and calibration still reconstruct the reported context.
            self.session.effective_context_tokens()
        };
        // Resolve inherited media before routing new artifacts to scratch space.
        // Keep the source identity for tool ownership, but retain none of its
        // transcript as editable rows. No fork, session registration or save.
        let session = &mut self.session;
        let mut prefix = crate::agent::runner::build_btw_snapshot(session, &self.trace, true);
        prefix.push(rig::completion::Message::user(
            "This is a separate side chat. The preceding conversation is context only. Do not continue the original task. Follow the user's requests in this chat; the workspace is shared with the main assistant.",
        ));
        session.name = format!("BTW: {}", session.title()).into();
        session.btw_history = Some(Arc::new(prefix));
        // The provider-reported count includes native reasoning and fixed
        // request overhead that total_estimated_tokens does not. Keep the
        // source's reported context until this side chat gets its own usage,
        // rather than making the meter appear to collapse on launch.
        session.overhead_tokens = inherited_context_tokens;
        session.total_estimated_tokens = 0;
        session.messages.clear();
        session.compactions.clear();
        session.provider_calls.clear();
        session.goal = None;
        session.rewind_undo = None;
        session.fork_source = None;
        session.reset_calibration();
        session.total_input_tokens = 0;
        session.total_cached_input_tokens = 0;
        session.total_output_tokens = 0;
        session.total_reasoning_tokens = 0;
        session.total_cost = 0.;
        self
    }
}

/// One private channel per buffer, scoped to the source connection. Dropping
/// the sender on kill/disconnect also cancels a launch still in progress.
#[derive(Default)]
pub(super) struct Connection(HashMap<u64, Buffer>);

struct Buffer {
    commands: mpsc::Sender<String>,
    _close: oneshot::Sender<()>,
}

impl Connection {
    pub(super) async fn handle(
        &mut self,
        server: &Server,
        cmd: &Command,
        out: &mpsc::Sender<String>,
    ) -> Result<()> {
        if cmd.name != "btw" {
            let id = u64_arg(cmd, "target").context("missing side buffer id")?;
            if cmd.name == "btw-close" {
                self.0.remove(&id);
            } else if let Some(buffer) = self.0.get(&id) {
                let line = string_arg(cmd, "line").context("missing side command")?;
                ensure!(!line.contains('\n'), "expected one side command");
                // A stuck worker must never block the main connection.
                if buffer.commands.try_send(line).is_err() {
                    self.0.remove(&id);
                    send_failure(out, id, "side buffer stopped responding").await;
                }
            }
            return Ok(());
        }
        let id = u64_arg(cmd, "request").context("missing side buffer id")?;
        ensure!(
            atom_arg(cmd, "buffer").as_deref() == Some("t"),
            "reload the Emacs client for BTW support"
        );
        self.0.retain(|_, buffer| !buffer.commands.is_closed());
        ensure!(!self.0.contains_key(&id), "duplicate side buffer id");
        let snapshot = Snapshot::capture(server).await?;
        let (close, closed) = oneshot::channel();
        let (commands, input) = mpsc::channel(32);
        self.0.insert(
            id,
            Buffer {
                commands,
                _close: close,
            },
        );
        let out = out.clone();
        tokio::spawn(async move {
            if let Err(e) = launch(snapshot, id, &out, input, closed).await {
                send_failure(&out, id, &e.to_string()).await;
            }
        });
        Ok(())
    }
}

async fn send_failure(out: &mpsc::Sender<String>, id: u64, message: &str) {
    let _ = out
        .send(format!(
            "(btw :request {id} :error {})",
            sexp_quote(message)
        ))
        .await;
}

/// Files needed by native activity and media links belong to the buffer. The
/// parent owns cleanup even if a worker fails or has to be forcibly stopped.
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn launch(
    snapshot: Snapshot,
    id: u64,
    out: &mpsc::Sender<String>,
    input: mpsc::Receiver<String>,
    mut closed: oneshot::Receiver<()>,
) -> Result<()> {
    // Only the anonymous input pipe sees the snapshot, including credentials.
    let scratch = Scratch(snapshot.scratch.clone());
    let payload = tokio::select! {
        _ = &mut closed => return Ok(()),
        encoded = tokio::task::spawn_blocking(move || serde_json::to_vec(&snapshot)) => encoded??,
    };
    // Hand the worker a connected, unnamed full-duplex stream on stdout. It
    // never binds a socket, accepts clients, or becomes independently reachable.
    let (parent, worker) = std::os::unix::net::UnixStream::pair()?;
    parent.set_nonblocking(true)?;
    let stream = tokio::net::UnixStream::from_std(parent)?;
    let mut child = ProcessCommand::new(live_image()?)
        .arg("--emacs-btw")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(OwnedFd::from(worker)))
        .kill_on_drop(true)
        .spawn()?;
    let mut pipe = child.stdin.take().context("missing worker input")?;
    let run = async move {
        pipe.write_all(&payload).await?;
        drop(pipe);
        drop(payload);
        relay(stream, id, out, input).await
    };
    let result = tokio::select! {
        biased;
        _ = &mut closed => Ok(()),
        result = run => result,
    };
    // Closing the stream interrupts tools and pending prompts. Bound cleanup
    // even if the worker was stuck initializing a provider or an MCP server.
    if timeout(Duration::from_secs(3), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    drop(scratch);
    result
}

async fn relay(
    stream: tokio::net::UnixStream,
    id: u64,
    out: &mpsc::Sender<String>,
    mut input: mpsc::Receiver<String>,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    let replies = async {
        while let Some(line) = lines.next_line().await? {
            out.send(format!("(btw :request {id} :form {line})"))
                .await?;
        }
        anyhow::bail!("side worker disconnected")
    };
    let requests = async {
        while let Some(line) = input.recv().await {
            writer.write_all(line.as_bytes()).await?;
            writer.write_all(b"\n").await?;
        }
        Ok(())
    };
    tokio::select! { result = replies => result, result = requests => result }
}

pub async fn serve_btw() -> Result<()> {
    let snapshot: Snapshot = serde_json::from_reader(std::io::stdin().lock())?;
    ensure!(
        snapshot.cli.emacs && snapshot.cli.no_session && !snapshot.cli.subagent_live,
        "invalid side buffer launch"
    );
    if snapshot.cli.agent_role == crate::cli::AgentRole::Personal {
        ensure!(
            crate::extras::tracks::is_personal_session(&snapshot.session.id, &snapshot.cfg)?,
            "not the personal session"
        );
    }
    let snapshot = snapshot.into_buffer();
    crate::session::storage::use_buffer_storage(snapshot.scratch)?;
    crate::run_session(
        snapshot.cli,
        snapshot.cfg,
        snapshot.context,
        snapshot.session,
        snapshot.runtime,
    )
    .await
}

pub(super) async fn serve_client(server: Arc<Server>) -> Result<()> {
    let socket =
        std::os::unix::net::UnixStream::from(std::io::stdout().as_fd().try_clone_to_owned()?);
    socket.set_nonblocking(true)?;
    handle_client(server.clone(), tokio::net::UnixStream::from_std(socket)?).await;
    interrupt_running_prompt(&server, false).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extras::emacs::imp::tests::test_server;
    use crate::permission::SecurityMode;

    #[tokio::test]
    async fn side_chat_starts_with_the_source_reported_context() {
        let (main, _registration, _listener) = test_server(Default::default());
        let expected = {
            let mut session = main.session.lock().await;
            session.add_message(MessageRole::User, "source prompt");
            session.add_message_with_reasoning_and_usage(
                MessageRole::Assistant,
                "answer",
                Vec::new(),
                Some(crate::session::SessionTokenUsage {
                    input_tokens: 840_000,
                    output_tokens: 100,
                    total_tokens: 840_100,
                    cached_input_tokens: 800_000,
                    ..Default::default()
                }),
            );
            let effective = session.effective_context_tokens();
            assert!(effective > session.total_estimated_tokens);
            effective
        };
        let wire = serde_json::to_vec(&Snapshot::capture(&main).await.unwrap()).unwrap();
        let snapshot: Snapshot = serde_json::from_slice(&wire).unwrap();
        let side = snapshot.into_buffer();
        assert_eq!(side.session.effective_context_tokens(), expected);

        // A running daemon with the previous payload still works after install.
        let mut legacy: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        legacy.as_object_mut().unwrap().remove("context_tokens");
        let legacy: Snapshot = serde_json::from_value(legacy).unwrap();
        let side = legacy.into_buffer();
        assert_eq!(side.session.effective_context_tokens(), expected);
    }

    #[tokio::test]
    async fn side_question_inherits_live_policy_and_context_but_not_running_state() {
        let (mut main, _registration, _listener) = test_server(Default::default());
        let server = Arc::get_mut(&mut main).unwrap();
        server.cli.sandbox = true;
        server.cli.no_session = false;
        server.cli.service_tier = Some(config::ServiceTier::Standard);
        server.cfg.max_read_lines = Some(123);
        server
            .context
            .get_mut()
            .extra_files
            .push("attached.txt".into());
        let (permission, _, _) = crate::build_permission_checker(&server.cli, &server.cfg, &[]);
        server.permission = permission;
        server
            .permission
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .set_mode(SecurityMode::ReadOnly);
        let session = server.session.get_mut();
        session.add_message(MessageRole::User, "main prompt");
        session.service_tier = Some(config::ServiceTier::Fast);
        session.permission_allowlist.push(PermissionAllowEntry {
            tool: "read".into(),
            pattern: "safe.txt".into(),
        });
        session.total_input_tokens = 20;
        session.total_cost = 0.3;
        let source = session.id.clone();
        let state = server.mutable.get_mut();
        state.running = true;
        state.active_response = Some((1, "in flight".into()));
        state.reasoning_enabled = false;
        state.reasoning_effort = Some("high".into());
        let snapshot = Snapshot::capture(&main).await.unwrap();
        let snapshot: Snapshot =
            serde_json::from_slice(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
        assert_eq!(snapshot.runtime.mode, Some(SecurityMode::ReadOnly));
        assert!(snapshot.cli.emacs && snapshot.cli.no_session && snapshot.cli.sandbox);
        assert_eq!(snapshot.cfg.max_read_lines, Some(123));
        assert_eq!(
            snapshot.context.extra_files,
            [PathBuf::from("attached.txt")]
        );
        let snapshot = snapshot.into_buffer();
        let mut side = snapshot.session;
        side.initialize_service_tier(&snapshot.cli, &snapshot.cfg);
        assert_eq!(side.service_tier, Some(config::ServiceTier::Fast));
        assert_eq!(side.id, source);
        assert!(side.fork_source.is_none());
        assert!(!side.reasoning_enabled);
        assert_eq!(side.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(side.permission_allowlist[0].pattern, "safe.txt");
        assert_eq!((side.total_input_tokens, side.total_cost), (0, 0.));
        assert!(side.messages.is_empty());
        side.permission_allowlist.clear();
        side.add_message(MessageRole::User, "side prompt");
        let history = format!("{:?}", convert_history(&side));
        for text in ["main prompt", "in flight", "side prompt"] {
            assert_eq!(history.matches(text).count(), 1);
        }
        assert!(!serde_json::to_string(&side).unwrap().contains("in flight"));
        assert!(main.mutable.lock().await.running);
        let original = main.session.lock().await;
        assert_eq!(original.messages.len(), 1);
        assert_eq!(original.permission_allowlist.len(), 1);
        assert_eq!(
            (original.total_input_tokens, original.total_cost),
            (20, 0.3)
        );
    }

    #[tokio::test]
    async fn side_question_runs_native_tools_and_rendering_off_the_board() {
        let (main, _registration, _listener) = test_server(Default::default());
        let mut main_events = main.events.subscribe();
        main.session
            .lock()
            .await
            .add_message(MessageRole::User, "private source history");
        let snapshot = Snapshot::capture(&main).await.unwrap().into_buffer();
        let session = snapshot.session;
        assert!(Registration::create(&session).is_err());
        assert!(crate::session::storage::save_session(&session).is_err());
        let scratch = Scratch(snapshot.scratch);
        let worker = create_server(
            scratch.0.clone(),
            main.client.lock().await.clone(),
            snapshot.cli,
            snapshot.cfg,
            snapshot.context,
            session,
            None,
            None,
            main.sandbox.clone(),
            None,
            false,
        );
        assert!(worker.socket_path.as_os_str().is_empty());
        assert!(
            !render_session_lines(&worker, 80)
                .await
                .iter()
                .any(|line| line.text.contains("session socket"))
        );
        assert!(Snapshot::capture(&worker).await.is_err());
        let (tx, mut rx) = mpsc::channel(10);
        for server in [&main, &worker] {
            handle_command(server.clone(), parse_command("(tools)").unwrap(), &tx).await;
        }
        let tools = rx.recv().await.unwrap();
        assert_eq!(tools, rx.recv().await.unwrap());
        assert!(tools.contains("bash") && tools.contains("edit") && tools.contains("write"));
        let mut events = worker.events.subscribe();
        run_prompt_once(worker.clone(), "activity".into(), 1, false).await;
        let mut wire = String::new();
        while let Ok(event) = events.try_recv() {
            wire.push_str(&event);
        }
        assert!(wire.contains(":type activity-row") && wire.contains(":kind activity-log"));
        assert!(wire.contains(":type assistant-render") && wire.contains(":type done"));
        assert!(!wire.contains("private source history"));
        handle_command(worker.clone(), parse_command("(history)").unwrap(), &tx).await;
        assert!(
            rx.recv()
                .await
                .unwrap()
                .contains(r#":history ("activity")"#)
        );
        assert!(main_events.try_recv().is_err());
        assert_eq!(main.session.lock().await.total_input_tokens, 0);
        assert_eq!(worker.session.lock().await.total_input_tokens, 1);
        assert!(!scratch.0.join("meta.json").exists());
        assert!(!scratch.0.join("sock").exists());
        assert!(scratch.0.join("artifacts").exists());
        drop(scratch);
        assert!(!worker.registry_dir.exists());
    }

    #[tokio::test]
    async fn side_question_close_is_connection_scoped_and_respects_disabled_tools() {
        let (mut main, _registration, _listener) = test_server(Default::default());
        Arc::get_mut(&mut main).unwrap().cli.no_tools = true;
        let snapshot = Snapshot::capture(&main).await.unwrap();
        assert!(snapshot.cli.resolve_no_tools(&snapshot.cfg));
        let (tx, _rx) = mpsc::channel(1);
        let mut owner = Connection::default();
        let (cancel, mut closed) = oneshot::channel();
        let (commands, mut input) = mpsc::channel(1);
        owner.0.insert(
            1,
            Buffer {
                commands,
                _close: cancel,
            },
        );
        let (stream, client) = tokio::net::UnixStream::pair().unwrap();
        let send = parse_command(r#"(btw-send :target 1 :line "(abort :request 4)")"#).unwrap();
        Connection::default()
            .handle(&main, &send, &tx)
            .await
            .unwrap();
        assert!(input.try_recv().is_err());
        owner.handle(&main, &send, &tx).await.unwrap();
        let (output, mut events) = mpsc::channel(2);
        let relay = tokio::spawn(async move { relay(stream, 1, &output, input).await });
        let (reader, mut writer) = client.into_split();
        let mut lines = BufReader::new(reader).lines();
        assert_eq!(
            lines.next_line().await.unwrap().unwrap(),
            "(abort :request 4)"
        );
        writer.write_all(b"(event :type aborted)\n").await.unwrap();
        assert_eq!(
            events.recv().await.unwrap(),
            "(btw :request 1 :form (event :type aborted))"
        );
        let stop = parse_command("(btw-close :target 1)").unwrap();
        Connection::default()
            .handle(&main, &stop, &tx)
            .await
            .unwrap();
        owner
            .handle(&main, &parse_command("(btw-close :target 2)").unwrap(), &tx)
            .await
            .unwrap();
        assert_eq!(closed.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        owner.handle(&main, &stop, &tx).await.unwrap();
        assert!(closed.await.is_err());
        relay.await.unwrap().unwrap();
        assert!(lines.next_line().await.unwrap().is_none());
        Arc::get_mut(&mut main).unwrap().read_only = true;
        assert!(Snapshot::capture(&main).await.is_err());
    }
}
