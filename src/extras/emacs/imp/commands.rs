//! Interactive operations shared by terminal and graphical Emacs. No command
//! is interpreted from prompt text, including pasted shell or slash commands.
use super::*;

pub(super) async fn handle(
    server: &Arc<Server>,
    cmd: &Command,
    out: &mpsc::Sender<String>,
) -> anyhow::Result<()> {
    let action = cmd.name.as_str();
    let fields = match action {
        "queue" => {
            let mut state = server.mutable.lock().await;
            let queue = state.queue.as_mut();
            match atom_arg(cmd, "action").as_deref().unwrap_or("list") {
                "clear" => {
                    if let Some(q) = queue {
                        q.clear();
                    }
                    notice("queue cleared")
                }
                "pop" => {
                    let draft = queue.and_then(|q| q.pop_back()).context("queue is empty")?;
                    format!(" :draft {}", sexp_quote(&draft))
                }
                "list" => {
                    let rows = queue
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .map(|(i, text)| format!("{}. {}", i + 1, text))
                        .collect::<Vec<_>>();
                    if rows.is_empty() {
                        notice("queue is empty")
                    } else {
                        report("Queue", &rows.join("\n"))
                    }
                }
                _ => anyhow::bail!("expected list, pop or clear"),
            }
        }
        "history" => {
            let history = crate::session::chat_history::load_history()?;
            let prompts = history
                .iter()
                .rev()
                .take(200)
                .map(|p| sexp_quote(&p.content))
                .collect::<Vec<_>>();
            format!(" :history ({})", prompts.join(" "))
        }
        "retry" => {
            let session = server.session.lock().await;
            let message = session
                .messages
                .iter()
                .rev()
                .find(|m| m.role == MessageRole::User)
                .context("no previous prompt")?;
            format!(" :draft {}", sexp_quote(&message.content))
        }
        "undo" | "clear" | "rename" => change_session(server, cmd).await?,
        "mode" => {
            use crate::permission::SecurityMode;
            let state = server.mutable.lock().await;
            let checker = server
                .permission
                .as_ref()
                .context("permission system not active")?;
            let mut checker = checker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mode) = atom_arg(cmd, "mode") {
                anyhow::ensure!(
                    session_activity(&state) == "idle",
                    "change permissions only when idle"
                );
                checker.set_mode(match mode.as_str() {
                    "standard" => SecurityMode::Standard,
                    "guarded" => SecurityMode::Guarded,
                    "restrictive" => SecurityMode::Restrictive,
                    "readonly" => SecurityMode::ReadOnly,
                    "planwrite" => SecurityMode::PlanWrite,
                    "yolo" => SecurityMode::Yolo,
                    _ => anyhow::bail!("unknown security mode"),
                });
            }
            notice(&format!("security mode: {}", checker.mode()))
        }
        "btw" => side_question(server, cmd, out).await?,
        "btw-cancel" => {
            if let Some(handle) = server.mutable.lock().await.side_question.take() {
                handle.abort();
            }
            notice("side question stopped")
        }
        "shell-command" => return shell(server, cmd, out).await,
        #[cfg(feature = "mcp")]
        "mcp-login" | "mcp-logout" => return oauth(server, cmd, out).await,
        _ => anyhow::bail!("{action} is not enabled in this build"),
    };
    send_ok(out, request_arg(cmd), fields).await;
    Ok(())
}

fn notice(text: &str) -> String {
    format!(" :message {}", sexp_quote(text))
}
fn report(title: &str, body: &str) -> String {
    format!(" :report {} :body {}", sexp_quote(title), sexp_quote(body))
}

async fn redraw(server: &Arc<Server>) {
    server.update_meta_from_session().await;
    let cols = server.mutable.lock().await.cols;
    let lines = render_session_lines(server, cols).await;
    server
        .send_render_event("session-render", 0, 0, lines)
        .await;
}

async fn change_session(server: &Arc<Server>, cmd: &Command) -> anyhow::Result<String> {
    let state = server.mutable.lock().await;
    anyhow::ensure!(session_activity(&state) == "idle", "session is busy");
    let mut session = server.session.lock().await;
    let mut next = session.clone();
    let reply = match cmd.name.as_str() {
        "rename" => {
            anyhow::ensure!(!server.cli.no_session, "rename requires a saved session");
            let name = string_arg(cmd, "name").context("missing session name")?;
            let name = name.trim();
            anyhow::ensure!(
                !name.is_empty() && !name.contains(char::is_control),
                "invalid session name"
            );
            if let Some(other) = crate::session::storage::find_session_by_name(name)? {
                anyhow::ensure!(other.id == next.id, "session name already in use");
            }
            next.name = name.into();
            format!(" :renamed {}", sexp_quote(name))
        }
        "undo" => {
            let user = next
                .messages
                .iter()
                .rposition(|msg| msg.role == MessageRole::User)
                .context("no turn to undo")?;
            next.rewind_to(user);
            notice("last turn removed; redo restores it")
        }
        "clear" => {
            next.truncate_to(0);
            next.reset_calibration();
            next.provider_calls.clear();
            next.compactions.clear();
            next.world_state.clear();
            next.rewind_undo = None;
            notice("conversation cleared")
        }
        _ => unreachable!(),
    };
    if !server.cli.no_session {
        crate::session::storage::save_session(&next)?;
    }
    *session = next;
    drop(session);
    drop(state);
    redraw(server).await;
    Ok(reply)
}

async fn side_question(
    server: &Arc<Server>,
    cmd: &Command,
    out: &mpsc::Sender<String>,
) -> anyhow::Result<String> {
    use crate::event::BtwEvent;
    let text = string_arg(cmd, "text")
        .filter(|s| !s.trim().is_empty())
        .context("missing side question")?;
    let (running, trace, reasoning_enabled, effort) = {
        let state = server.mutable.lock().await;
        let trace: Vec<CompactString> = state
            .active_response
            .iter()
            .map(|(_, s)| s.as_str().into())
            .collect();
        (
            state.running,
            trace,
            state.reasoning_enabled,
            state.reasoning_effort.clone(),
        )
    };
    let (provider, model, history) = {
        let session = server.session.lock().await;
        (
            session.provider.clone(),
            session.model.clone(),
            crate::agent::runner::build_btw_snapshot(&session, &trace, running),
        )
    };
    let effort = effort.or_else(|| {
        config::resolve_reasoning_effort(&server.cli, &server.cfg, &provider, &model)
            .map(Into::into)
    });
    let client = server.client.lock().await.clone();
    let context = server.context.lock().await.clone();
    let agent = crate::provider::build_btw_agent(
        client.completion_model(model.to_string()),
        &server.cli,
        &server.cfg,
        &context,
        &server.permission,
        &server.ask_tx,
        reasoning_enabled,
        effort.as_deref(),
        config::resolve_temperature(&server.cli, &server.cfg, &model),
        config::resolve_extra_body(&server.cfg, &model),
    );
    let (tx, mut rx) = mpsc::channel(1);
    let mut state = server.mutable.lock().await;
    anyhow::ensure!(
        state
            .side_question
            .as_ref()
            .is_none_or(|task| task.is_finished()),
        "a side question is already running"
    );
    state.side_question = Some(agent.spawn_btw(text.clone(), history, tx, 1).abort_handle);
    let out = out.clone();
    tokio::spawn(async move {
        let reply = match rx.recv().await {
            Some(BtwEvent::Done {
                response, usage, ..
            }) => report(
                "Side question",
                &format!(
                    "{text}\n\n{response}\n\n{} input · {} output tokens",
                    usage.input_tokens, usage.output_tokens
                ),
            ),
            Some(BtwEvent::Error { message, .. }) => notice(&format!("side question: {message}")),
            None => return,
        };
        send_ok(&out, None, reply).await;
    });
    Ok(notice("asking side question…"))
}

/// Explicit user command, separate from prompts. Use normal shell permissions,
/// cancellation and sandboxing; never block the socket waiting for approval.
async fn shell(
    server: &Arc<Server>,
    cmd: &Command,
    out: &mpsc::Sender<String>,
) -> anyhow::Result<()> {
    let command = string_arg(cmd, "command")
        .filter(|s| !s.trim().is_empty())
        .context("empty command")?;
    anyhow::ensure!(
        !server.cli.resolve_no_tools(&server.cfg),
        "tools are disabled"
    );
    let mut state = server.mutable.lock().await;
    anyhow::ensure!(session_activity(&state) == "idle", "session is busy");
    state.running = true;
    state.turn += 1;
    let turn = state.turn;
    if let Some(signals) = &server.status_signals {
        signals.send_start();
    }
    let owner = server.clone();
    let task = tokio::spawn(async move {
        let server = owner;
        let result = run_shell(&server, &command).await;
        if let Err(error) = result {
            server
                .broadcast_event("error", notice(&error.to_string()))
                .await;
        } else {
            redraw(&server).await;
            server
                .broadcast_event("done", format!(" :turn {turn}"))
                .await;
        }
        {
            let mut state = server.mutable.lock().await;
            if state.turn == turn {
                state.permission_wait = None;
                if let Some(signals) = &server.status_signals {
                    signals.send_stop();
                }
                state.running = false;
            }
        }
        finish_driver(&server, turn).await;
    });
    state.driver_abort_handle = Some(task.abort_handle());
    drop(state);
    server.update_meta_from_session().await;
    send_ok(out, request_arg(cmd), notice("running command…")).await;
    Ok(())
}

async fn run_shell(server: &Arc<Server>, command: &str) -> anyhow::Result<()> {
    for part in crate::agent::tools::bash::split_bash_commands(command) {
        crate::agent::tools::check_perm(&server.permission, &server.ask_tx, "bash", &part).await?;
    }
    let output = server.sandbox.output_command(command).await?;
    let text = format!(
        "{}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        output.status
    );
    let text = crate::extras::truncate::apply_tool_policy(&sanitize_output(&text));
    let mut session = server.session.lock().await;
    session.add_message(MessageRole::User, &format!("!{command}"));
    session.add_message(MessageRole::Assistant, &text);
    if !server.cli.no_session {
        crate::session::storage::save_session(&session)?;
    }
    Ok(())
}

#[cfg(feature = "mcp")]
async fn oauth(
    server: &Arc<Server>,
    cmd: &Command,
    out: &mpsc::Sender<String>,
) -> anyhow::Result<()> {
    use crate::extras::mcp::{config::McpServerConfig, oauth};
    let name = string_arg(cmd, "server").context("missing MCP server name")?;
    let Some(McpServerConfig::Url {
        url,
        oauth: Some(auth),
        ..
    }) = server.cfg.mcp_servers.as_ref().and_then(|s| s.get(&name))
    else {
        anyhow::bail!("no OAuth server named {name}")
    };
    let settings = auth.settings().context("OAuth is disabled")?;
    if cmd.name == "mcp-logout" {
        oauth::logout(&name)?;
        if let Some(manager) = &mut *server.mcp_manager.lock().await {
            manager.handles.retain(|h| h.server_name != name);
        }
        send_ok(
            out,
            request_arg(cmd),
            notice(&format!("logged out of {name}")),
        )
        .await;
        return Ok(());
    }
    let (url, server, out, request) = (url.clone(), server.clone(), out.clone(), request_arg(cmd));
    tokio::spawn(async move {
        let login = async {
            let login = oauth::begin_login(&name, &url, &settings).await?;
            send_ok(
                &out,
                request.clone(),
                report("MCP authorization", &login.auth_url),
            )
            .await;
            login.wait_for_callback(Duration::from_secs(300)).await?;
            if let Some(manager) = &mut *server.mcp_manager.lock().await {
                manager
                    .reconnect(&name, &server.cfg.mcp_servers.as_ref().unwrap()[&name])
                    .await?;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        match login {
            Ok(()) => send_ok(&out, request, notice(&format!("authorized {name}"))).await,
            Err(e) => send_error(&out, request, &e.to_string()).await,
        }
    });
    Ok(())
}
