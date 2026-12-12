pub(crate) mod add;
mod content;
mod features;
mod goal;
mod help;
pub(crate) mod init;
mod memory;
mod providers;
pub(crate) mod review;
pub(crate) mod session;
pub(crate) mod settings;
mod timing;

pub(crate) use providers::{quick_model_names_for_provider, warm_model_cache};

use smallvec::SmallVec;

use crate::cli::Cli;
use crate::config::Config;
use crate::context::ContextFiles;
use crate::permission::ask::AskSender;
use crate::permission::checker::PermCheck;
use crate::provider::{AnyAgent, AnyClient};
use crate::sandbox::Sandbox;
use crate::session::{MessageRole, Session};
use crate::ui::events::render_session;
use crate::ui::input::InputEditor;
use crate::ui::renderer::Renderer;

pub(crate) const C_AGENT: crossterm::style::Color = crossterm::style::Color::White;
pub(crate) const C_RESULT: crossterm::style::Color = crossterm::style::Color::DarkGrey;
pub(crate) const C_ERROR: crossterm::style::Color = crossterm::style::Color::Red;

pub struct SlashCtx<'a> {
    pub agent: &'a mut Option<AnyAgent>,
    pub client: &'a mut AnyClient,
    pub renderer: &'a mut Renderer,
    pub session: &'a mut Session,
    pub cli: &'a Cli,
    pub cfg: &'a Config,
    pub context: &'a mut ContextFiles,
    pub show_reasoning: &'a mut bool,
    pub reasoning_enabled: &'a mut bool,
    pub is_running: &'a mut bool,
    pub input: &'a mut InputEditor,
    pub permission: &'a Option<PermCheck>,
    pub ask_tx: &'a Option<AskSender>,
    pub todo_tools_enabled: &'a mut bool,
    pub sandbox: &'a Sandbox,
    #[cfg(feature = "loop")]
    pub loop_state: &'a mut Option<crate::extras::r#loop::LoopState>,
    #[cfg(feature = "mcp")]
    pub mcp_manager: Option<&'a crate::extras::mcp::McpClientManager>,
}

impl SlashCtx<'_> {
    pub async fn rebuild_agent(&mut self) {
        #[cfg(feature = "subagents")]
        crate::extras::subagents::set_enabled(self.session.resolve_subagents_enabled(self.cfg));
        let model = self.client.completion_model(self.session.model.to_string());
        let temperature =
            crate::config::resolve_temperature(self.cli, self.cfg, &self.session.model);
        let extra_body = crate::config::resolve_extra_body(self.cfg, &self.session.model);
        #[cfg(feature = "advisor")]
        {
            crate::extras::advisor::update_client(self.client.clone());
            crate::extras::advisor::set_session_messages(self.session.messages.clone());
        }
        let reasoning_effort = self.session.reasoning_effort.clone().or_else(|| {
            crate::config::resolve_reasoning_effort(
                self.cli,
                self.cfg,
                &self.session.provider,
                &self.session.model,
            )
            .map(Into::into)
        });
        *self.agent = Some(
            crate::provider::build_agent(
                model,
                self.cli,
                self.cfg,
                self.context,
                self.permission.clone(),
                self.ask_tx.clone(),
                self.sandbox.clone(),
                *self.reasoning_enabled,
                reasoning_effort.as_deref(),
                temperature,
                extra_body,
                self.session.service_tier,
                #[cfg(feature = "mcp")]
                self.mcp_manager,
            )
            .await,
        );
    }

    pub async fn rebuild_agent_with_client(
        &mut self,
        provider: &str,
        new_reasoning: bool,
    ) -> Result<(), anyhow::Error> {
        #[cfg(feature = "subagents")]
        crate::extras::subagents::set_enabled(self.session.resolve_subagents_enabled(self.cfg));
        *self.client = crate::provider::create_client(
            provider,
            self.cli.api_key.as_deref(),
            &self.cfg.custom_providers_map(),
            self.cfg.api_keys.as_ref(),
            Some(self.session.id.as_str()),
        )?;
        let model = self.client.completion_model(self.session.model.to_string());
        let temperature =
            crate::config::resolve_temperature(self.cli, self.cfg, &self.session.model);
        let extra_body = crate::config::resolve_extra_body(self.cfg, &self.session.model);
        #[cfg(feature = "advisor")]
        {
            crate::extras::advisor::update_client(self.client.clone());
            crate::extras::advisor::set_session_messages(self.session.messages.clone());
        }
        let reasoning_effort = self.session.reasoning_effort.clone().or_else(|| {
            crate::config::resolve_reasoning_effort(
                self.cli,
                self.cfg,
                provider,
                &self.session.model,
            )
            .map(Into::into)
        });
        *self.agent = Some(
            crate::provider::build_agent(
                model,
                self.cli,
                self.cfg,
                self.context,
                self.permission.clone(),
                self.ask_tx.clone(),
                self.sandbox.clone(),
                new_reasoning,
                reasoning_effort.as_deref(),
                temperature,
                extra_body,
                self.session.service_tier,
                #[cfg(feature = "mcp")]
                self.mcp_manager,
            )
            .await,
        );
        Ok(())
    }
}

pub(crate) fn write_ok(renderer: &mut Renderer, msg: impl std::fmt::Display) {
    let _ = renderer.write_line(&msg.to_string(), C_AGENT);
}

pub(crate) fn write_result(renderer: &mut Renderer, msg: impl std::fmt::Display) {
    let _ = renderer.write_line(&msg.to_string(), C_RESULT);
}

pub(crate) fn write_error(renderer: &mut Renderer, msg: impl std::fmt::Display) {
    let _ = renderer.write_line(&msg.to_string(), C_ERROR);
}

pub fn undo_last(session: &mut Session) -> usize {
    let mut removed = 0;
    while session.messages.last().is_some_and(|m| {
        matches!(
            m.role,
            MessageRole::ToolCall | MessageRole::ToolResult | MessageRole::SubagentToolCall
        )
    }) {
        session.messages.pop();
        removed += 1;
    }
    if session
        .messages
        .last()
        .is_some_and(|m| m.role == MessageRole::Assistant)
    {
        session.messages.pop();
        removed += 1;
    }
    while session.messages.last().is_some_and(|m| {
        matches!(
            m.role,
            MessageRole::ToolCall | MessageRole::ToolResult | MessageRole::SubagentToolCall
        )
    }) {
        session.messages.pop();
        removed += 1;
    }
    if session
        .messages
        .last()
        .is_some_and(|m| m.role == MessageRole::User)
    {
        session.messages.pop();
        removed += 1;
    }
    if removed > 0 {
        session.truncate_to(session.messages.len());
    }
    removed
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_compress(
    instructions: Option<&str>,
    auto: bool,
    agent: &mut Option<AnyAgent>,
    client: &mut AnyClient,
    renderer: &mut Renderer,
    session: &mut Session,
    cli: &Cli,
    cfg: &Config,
    context: &mut ContextFiles,
    reasoning_enabled: bool,
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    sandbox: &Sandbox,
    #[cfg(feature = "mcp")] mcp_manager: Option<&crate::extras::mcp::McpClientManager>,
) -> anyhow::Result<()> {
    // Mirror the auto-compaction trigger's reserve exactly (including memory's
    // effective_reserve) so the budget gate here can never disagree with the
    // gate that decided to call us.
    let qm = crate::config::quick_models_map(cfg);
    #[cfg(feature = "memory")]
    let reserve = crate::extras::memory::effective_reserve(
        cfg.resolve_reserve_tokens(&session.model, &qm),
        context.memory.as_deref(),
    );
    #[cfg(not(feature = "memory"))]
    let reserve = cfg.resolve_reserve_tokens(&session.model, &qm);
    let keep_recent = cfg.resolve_keep_recent_tokens();
    let max_tokens = session.context_window.saturating_sub(reserve);

    // Auto-compaction only makes sense when actually over budget; manual
    // /compress is the user's explicit intent, so it skips the budget gate and
    // proceeds regardless of how full the context is.
    if auto && session.effective_context_tokens() <= max_tokens {
        return Ok(());
    }

    let cut_idx = crate::session::Session::select_compaction_cut(&session.messages, keep_recent);

    // Nothing old enough to summarize (everything is within keep_recent). This
    // is a real physical limit even when forced, so report it for manual runs;
    // stay silent under auto so an over-budget-but-unsummarizable turn does not
    // announce a no-op on every completion.
    if cut_idx == 0 {
        if !auto {
            renderer.write_line("not enough conversation history to compact yet", C_AGENT)?;
        }
        return Ok(());
    }

    // Announce only once we know compression will actually run.
    if auto {
        renderer.write_line("auto-compacting...", crossterm::style::Color::DarkGrey)?;
    } else {
        renderer.write_line("compressing...", C_AGENT)?;
    }
    renderer.write_line("", crossterm::style::Color::White)?;

    let messages_to_summarize = &session.messages[..cut_idx];
    let tokens_before: u64 = messages_to_summarize
        .iter()
        .map(|m| m.estimated_tokens)
        .sum();
    let previous_summary = session.compactions.last().map(|c| c.summary.as_str());

    let compression = client
        .compress_messages(
            &session.model,
            messages_to_summarize,
            previous_summary,
            instructions,
        )
        .await?;
    if let Some(call) = compression.provider_call {
        session.add_compaction_provider_call(call.call_index, call.usage, call.duration_ms);
    }
    // The model's summary covers the narrative; goal, todos, and recent tool
    // output live outside it and would otherwise be lost with the dropped
    // messages. Append them so the next turn starts from known state.
    let state = session.compaction_state_block(6, 12_000);
    let summary = if state.is_empty() {
        compression.summary
    } else {
        format!(
            "{}\n\n---\n\n[Retained state]\n{state}",
            compression.summary.trim_end()
        )
    };

    if !cli.no_session {
        crate::session::storage::archive_pre_compaction(session)?;
    }

    #[cfg(feature = "memory")]
    crate::extras::memory::flush_compaction_summary(
        &crate::extras::memory::Mem::open(),
        &summary,
        Some(cut_idx), // = first_kept_index: how many messages were summarized
    );
    session.compress(summary, cut_idx, tokens_before);
    if !cli.no_session {
        crate::session::storage::save_session(session)?;
    }

    let model = client.completion_model(session.model.to_string());
    let temperature = crate::config::resolve_temperature(cli, cfg, &session.model);
    let extra_body = crate::config::resolve_extra_body(cfg, &session.model);
    *agent = Some(
        crate::provider::build_agent(
            model,
            cli,
            cfg,
            context,
            permission.clone(),
            ask_tx.clone(),
            sandbox.clone(),
            reasoning_enabled,
            crate::config::resolve_reasoning_effort(cli, cfg, &session.provider, &session.model)
                .as_deref(),
            temperature,
            extra_body,
            session.service_tier,
            #[cfg(feature = "mcp")]
            mcp_manager,
        )
        .await,
    );

    render_session(renderer, session, cli, cfg, context)?;
    renderer.write_line(
        &format!(
            "compressed {} messages (saved ~{} tokens)",
            cut_idx, tokens_before,
        ),
        C_AGENT,
    )?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_slash(
    text: &str,
    agent: &mut Option<AnyAgent>,
    client: &mut AnyClient,
    renderer: &mut Renderer,
    session: &mut Session,
    cli: &Cli,
    cfg: &Config,
    context: &mut ContextFiles,
    show_reasoning: &mut bool,
    reasoning_enabled: &mut bool,
    is_running: &mut bool,
    input: &mut InputEditor,
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    todo_tools_enabled: &mut bool,
    sandbox: &Sandbox,
    #[cfg(feature = "loop")] loop_state: &mut Option<crate::extras::r#loop::LoopState>,
    #[cfg(feature = "mcp")] mcp_manager: Option<&crate::extras::mcp::McpClientManager>,
) -> anyhow::Result<()> {
    let parts: SmallVec<[&str; 3]> = text.trim().splitn(3, ' ').collect();
    let mut ctx = SlashCtx {
        agent,
        client,
        renderer,
        session,
        cli,
        cfg,
        context,
        show_reasoning,
        reasoning_enabled,
        is_running,
        input,
        permission,
        ask_tx,
        todo_tools_enabled,
        sandbox,
        #[cfg(feature = "loop")]
        loop_state,
        #[cfg(feature = "mcp")]
        mcp_manager,
    };

    match parts[0] {
        "/provider" | "/model" | "/models" | "/models-add" | "/model-subagent"
        | "/models-subagent" => providers::handle(&parts, &mut ctx).await,
        "/theme" | "/regen-themes" => content::handle(&parts, &mut ctx).await,
        "/fast" | "/reasoning" | "/thinking" | "/mode" | "/toggle" | "/mcp" | "/editsys"
        | "/advisor" | "/subagents" => settings::handle(&parts, &mut ctx).await,
        "/sessions" | "/rename" | "/clear" | "/new" | "/undo" | "/retry" | "/quit" | "/exit"
        | "/history" | "/rewind" | "/fork" => session::handle(&parts, &mut ctx).await,
        "/goal" => goal::handle(&parts, &mut ctx).await,
        "/timing" => timing::handle(&mut ctx).await,
        "/help" => {
            help::handle(&parts, &mut ctx);
            Ok(())
        }
        "/welcome" | "/tutorial" => {
            help::handle_welcome(ctx.renderer);
            Ok(())
        }
        "/add" | "/drop" | "/drop-all" => add::handle(&parts, &mut ctx).await,
        "/init" => init::handle(&parts, &mut ctx).await,
        "/review" => review::handle(&parts, &mut ctx).await,
        "/memory" => memory::handle(&parts, &mut ctx).await,
        "/compress" | "/compact" | "/loop" | "/worktree" | "/wt-merge" | "/wt-exit" => {
            features::handle(&parts, &mut ctx).await
        }
        _ => {
            write_error(
                ctx.renderer,
                format!("unknown command: {} (try /help)", parts[0]),
            );
            Ok(())
        }
    }
}
