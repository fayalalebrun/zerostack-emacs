//! A wake-up carries only a track ID. The daemon, not the submitting process,
//! revalidates the responsibility and owns it through durable completion.
use super::*;
use crate::extras::tracks::handoff;
use crate::extras::tracks::store::{Store, Track};
use anyhow::{Result, ensure};
use chrono::Utc;

// Install the native handoff tool only while building a regular session turn.
// This keeps print mode, background checks and subagents out of the outbox.
pub(super) fn proposer(server: &Arc<Server>) -> Option<rig::tool::DynamicTool> {
    use crate::agent::tools::{check_perm, model_visible_tool_error};
    use crate::extras::tracks::tools;
    use rig::tool::{DynamicTool, ToolExecutionError, ToolOutput};
    if server.read_only || server.cli.agent_role != crate::cli::AgentRole::Ordinary {
        return None;
    }
    let mut fields = tools::fields();
    fields.as_object_mut().unwrap().remove("session");
    let weak = Arc::downgrade(server);
    Some(DynamicTool::new(
        rig::message::ToolName::new("track_propose").unwrap(),
        "When the user asks for a future reminder, monitoring or a persistent follow-up, hand it to their personal agent. Supply a self-contained summary: relevant URLs/IDs, current state, what change or missing response matters and what to report. Never include secrets or dump the conversation. Use notify for a reminder (default), investigate for approved read-only MCP checks. Give an explicit deadline or repeat interval. Do not retry a pending handoff or claim it was created until confirmed. A timer must be enabled separately.".to_owned(),
        serde_json::json!({"type":"object","properties":fields,"required":["title","instructions"],"additionalProperties":false}),
        move |args| {
            let weak = weak.clone();
            Box::pin(async move {
                let server = weak.upgrade().ok_or_else(|| ToolExecutionError::other("session ended"))?;
                check_perm(&server.permission, &server.ask_tx, "track_propose", &args.to_string()).await.map_err(model_visible_tool_error)?;
                propose(&server, args).await.map(|result| ToolOutput::text(result.to_string())).map_err(|e| ToolExecutionError::other(e.to_string()))
            })
        },
    ))
}

fn handoff_event(proposal: &handoff::Proposal) -> Result<String> {
    Ok(format!(
        "(event :type track-handoff :session {} :id {} :proposal {})",
        sexp_quote(&proposal.session.to_string()),
        sexp_quote(&proposal.id.to_string()),
        sexp_quote(&serde_json::to_string(proposal)?)
    ))
}

pub(super) async fn propose(server: &Server, args: serde_json::Value) -> Result<serde_json::Value> {
    let session = server.current_session_id().await.parse()?;
    let proposal = handoff::Proposal::new(session, serde_json::from_value(args)?, Utc::now())?;
    let event = handoff_event(&proposal)?;
    handoff::enqueue(&proposal)?;
    // Never hold the outbox lock while waiting for the client. A disconnected
    // session still has a durable proposal for reattach or owner collection.
    let client = server.track_clients.lock().await.last().cloned();
    if let Some(client) = client
        && client.try_send(event).is_ok()
    {
        let wait = async {
            loop {
                let notified = server.track_ack.notified();
                if handoff::delivered(proposal.receipt())? {
                    return Ok::<_, anyhow::Error>(());
                }
                notified.await;
            }
        };
        let _ = timeout(Duration::from_secs(15), wait).await;
    }
    if handoff::delivered(proposal.receipt()).unwrap_or(false) {
        Ok(serde_json::json!({"status":"created", "track_id":proposal.id}))
    } else {
        Ok(
            serde_json::json!({"status":"pending", "proposal_id":proposal.id,
            "message":"Saved on the source, not confirmed by the owner. Do not resubmit. Delivery can retry on attach or through configured collection."}),
        )
    }
}

pub(super) async fn replay(server: &Server, out: &mpsc::Sender<String>) -> Result<()> {
    let session = server.current_session_id().await.parse()?;
    for proposal in handoff::pending(session)? {
        out.send(handoff_event(&proposal)?).await?;
    }
    Ok(())
}

pub(super) async fn handle_relay(
    server: &Server,
    cmd: &Command,
    out: &mpsc::Sender<String>,
) -> Result<()> {
    ensure!(
        server
            .track_clients
            .lock()
            .await
            .iter()
            .any(|c| c.same_channel(out)),
        "attach with handoff support first"
    );
    if cmd.name == "track-retry" {
        return replay(server, out).await;
    }
    let track_id = string_arg(cmd, "id")
        .context("missing track receipt")?
        .parse()?;
    let session = server.current_session_id().await.parse()?;
    handoff::acknowledge(&[handoff::Receipt { track_id, session }])?;
    server.track_ack.notify_waiters();
    Ok(())
}

pub async fn wake_track(session: &str, id: &str) -> Result<String> {
    uuid::Uuid::parse_str(session)?;
    uuid::Uuid::parse_str(id)?;
    let command = format!("(track-check :request 1 :id {})\n", sexp_quote(id));
    let reply = request_at(&session_socket_path(session), command).await?;
    string_arg(&parse_command(&reply)?, "dispatch").context("missing track acknowledgement")
}

pub(super) async fn handle(
    server: &Arc<Server>,
    cmd: &Command,
    out: &mpsc::Sender<String>,
) -> Result<()> {
    ensure!(
        server.cli.agent_role == crate::cli::AgentRole::Personal,
        "not the personal agent"
    );
    let id = string_arg(cmd, "id").context("track-check requires :id")?;
    let session = server.current_session_id().await;
    let mut state = server.mutable.lock().await;
    let dispatch = if session_activity(&state) != "idle" {
        "busy"
    } else if let Some(check) = Store::write(|s| s.claim(&session, &id, Utc::now()))? {
        state.running = true;
        state.queue = None;
        state.turn = state.turn.saturating_add(1);
        let task = tokio::spawn(run(server.clone(), check, state.turn));
        state.driver_abort_handle = Some(task.abort_handle());
        "accepted"
    } else {
        "skipped"
    };
    drop(state);
    server.update_meta_from_session().await;
    send_ok(
        out,
        request_arg(cmd),
        format!(" :dispatch {}", sexp_quote(dispatch)),
    )
    .await;
    Ok(())
}

async fn run(server: Arc<Server>, check: Track, turn: u64) {
    let result = timeout(Duration::from_secs(180), investigate(&server, &check))
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("investigation timed out")));
    // Interrupting the driver leaves the claim due. Serialize publication with
    // abort so a canceled task cannot clear a subsequent interactive turn.
    let mut state = server.mutable.lock().await;
    if state.turn != turn || !state.running {
        return;
    }
    if let Err(error) = Store::write(|s| s.settle(&check, Utc::now(), result)) {
        tracing::error!(%error, "could not commit check; remains due");
    }
    state.running = false;
    state.driver_abort_handle = None;
    drop(state);
    server.update_meta_from_session().await;
}

#[cfg(not(feature = "mcp"))]
async fn investigate(_: &Server, _: &Track) -> Result<String> {
    anyhow::bail!("investigations require a build with MCP support")
}

#[cfg(feature = "mcp")]
async fn investigate(server: &Server, check: &Track) -> Result<String> {
    use crate::extras::mcp::McpClientManager;
    let cfg = &server.cfg;
    ensure!(!server.cli.resolve_no_tools(cfg), "tools are disabled");
    let approved: HashMap<_, _> = cfg
        .mcp_servers
        .iter()
        .flatten()
        .filter(|(name, _)| {
            cfg.agent
                .as_ref()
                .and_then(|a| a.check_tools.get(*name))
                .is_some_and(|tools| !tools.is_empty())
        })
        .map(|(name, config)| (name.clone(), config.clone()))
        .collect();
    ensure!(
        !approved.is_empty(),
        "no sources configured in [agent.check-tools]"
    );
    let manager = McpClientManager::connect_all(&approved).await;
    ensure!(
        !manager.handles.is_empty(),
        "could not connect to any approved MCP source"
    );

    // A scheduled turn shares the personal model, not its chat, attachments,
    // prompt queue, interactive MCP connections, permissions or goal driver.
    let mut cli = server.cli.clone();
    cli.agent_role = crate::cli::AgentRole::TrackCheck;
    cli.max_agent_turns = Some(8.min(cli.resolve_max_agent_turns(cfg)));
    let model = server.session.lock().await.model.to_string();
    let model = server.client.lock().await.completion_model(model);
    let context = server.context.lock().await.clone();
    let agent = build_agent(
        model,
        &cli,
        cfg,
        &context,
        None,
        None,
        server.sandbox.clone(),
        false,
        None,
        None,
        None,
        None,
        Some(&manager),
    )
    .await;
    let prompt = serde_json::json!({
        "now": Utc::now(), "title": check.title, "instructions": check.instructions,
        "last_check": check.last_check, "previous_observation": check.history.last(),
    })
    .to_string();
    let mut runner = agent.spawn_runner(prompt, vec![]);
    // Dropping an event receiver alone does not stop provider and tool calls.
    struct Cancel(tokio::task::AbortHandle);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _cancel = Cancel(runner.abort_handle);
    let mut observed = false;
    while let Some(event) = runner.event_rx.recv().await {
        match event {
            AgentEvent::ToolResult { is_error, .. } => {
                ensure!(!is_error, "a source query failed");
                observed = true;
            }
            AgentEvent::Done { response, .. } => {
                ensure!(observed, "no approved source was queried successfully");
                ensure!(!response.trim().is_empty(), "empty model response");
                return Ok(response.to_string());
            }
            AgentEvent::Error { message, .. } => {
                tracing::warn!(%message, "track provider error");
                anyhow::bail!("model request failed; check the personal session log");
            }
            _ => {}
        }
    }
    anyhow::bail!("check ended without a final response")
}
