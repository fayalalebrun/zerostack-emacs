use rig::agent::{Agent, AgentBuilder};

use crate::agent::prompt::{SYSTEM_PROMPT, TODO_TOOLS_PROMPT};
use crate::agent::tools;
use crate::cli::{AgentRole, Cli};
use crate::config::Config;
use crate::context::ContextFiles;
#[cfg(feature = "mcp")]
use crate::extras::mcp::McpClientManager;
use crate::permission::ask::AskSender;
use crate::permission::checker::PermCheck;
use crate::sandbox::Sandbox;

/// The part of the preamble that never changes: the base prompt and tool guidance.
pub fn build_static_preamble() -> String {
    let mut preamble = String::with_capacity(SYSTEM_PROMPT.len() + TODO_TOOLS_PROMPT.len() + 1);
    preamble.push_str(SYSTEM_PROMPT);
    preamble.push('\n');
    preamble.push_str(TODO_TOOLS_PROMPT);
    #[cfg(feature = "veles")]
    preamble.push_str(crate::agent::prompt::CODE_SEARCH_PROMPT);
    preamble
}

/// Repository context as versioned sections, one per source.
pub fn build_sections(context: &ContextFiles) -> Vec<crate::agent::world_state::Section> {
    use crate::agent::world_state::Section;
    let mut sections = Vec::new();
    if let Some(agents) = context
        .agents
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        sections.push(Section::new("agents_md", agents));
    }
    if let Some(skills) = crate::context::skills::format_for_prompt(&context.skills)
        .filter(|text| !text.trim().is_empty())
    {
        sections.push(Section::new("skills", skills));
    }
    #[cfg(feature = "archmd")]
    if let Some(arch) = context
        .architecture
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        sections.push(Section::new("architecture", arch));
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cwd = cwd.display().to_string();
        if !cwd.is_empty() {
            sections.push(Section::new(
                "working_dir",
                format!("Current working directory: {cwd}"),
            ));
        }
    }
    let mut extra = String::new();
    for path in &context.extra_files {
        if let Ok(content) = std::fs::read_to_string(path) {
            if !extra.is_empty() {
                extra.push_str("\n\n");
            }
            extra.push_str(&format!("Content of {}:\n{}", path.display(), content));
        }
    }
    if !extra.trim().is_empty() {
        sections.push(Section::new("extra_files", extra));
    }
    if let Some(suffix) =
        crate::session::storage::load_suffix().filter(|text| !text.trim().is_empty())
    {
        sections.push(Section::new("suffix", suffix));
    }
    sections
}

/// Assemble the full system-prompt preamble: the static part plus repository
/// context, working directory, attached files, and `SUFFIX.md`.
///
/// Used by one-shot modes (print, subagent children, loop) that have no session
/// history to carry section messages. Session-based UIs instead call
/// [`build_static_preamble`] and emit [`build_sections`] through the session.
pub fn build_preamble(context: &ContextFiles, _reasoning_enabled: bool) -> String {
    one_shot_preamble(context, false)
}

fn one_shot_preamble(context: &ContextFiles, minimal: bool) -> String {
    let suffix = crate::session::storage::load_suffix();
    let context_agents = context.agents.as_deref().unwrap_or("");
    let skills_prompt = if minimal {
        None
    } else {
        crate::context::skills::format_for_prompt(&context.skills)
    };
    let context_skills = skills_prompt.as_deref().unwrap_or("");
    #[cfg(feature = "archmd")]
    let context_architecture = context.architecture.as_deref().unwrap_or("");
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // Restricted batch jobs still need scope, safety and explicit instructions,
    // but not interactive presentation, skill, goal or search guidance.
    let mut preamble = if minimal {
        crate::agent::prompt::core_instructions().to_owned()
    } else {
        build_static_preamble()
    };
    if !context_agents.is_empty() {
        preamble.push_str("\n\n");
        preamble.push_str(context_agents);
    }
    if !context_skills.is_empty() {
        preamble.push_str("\n\n");
        preamble.push_str(context_skills);
    }
    #[cfg(feature = "archmd")]
    if !context_architecture.is_empty() {
        preamble.push_str("\n\n");
        preamble.push_str(context_architecture);
    }
    if !cwd.is_empty() {
        preamble.push_str("\n\nCurrent working directory: ");
        preamble.push_str(&cwd);
    }
    for path in &context.extra_files {
        if let Ok(content) = std::fs::read_to_string(path) {
            preamble.push_str(&format!(
                "\n\n---\n\nContent of {}:\n{}",
                path.display(),
                content
            ));
        }
    }
    if let Some(s) = &suffix {
        preamble.push_str("\n\n---\n\n");
        preamble.push_str(s);
    }
    preamble
}

/// Estimate the token cost of the fixed request overhead (the preamble from
/// [`build_preamble`]). Stored on the session and added to the context figure
/// before the first real calibration. Does not yet include tool-schema tokens;
/// the provider's first usage report folds those into the calibration anchor.
pub fn estimate_overhead(context: &ContextFiles, reasoning_enabled: bool) -> u64 {
    crate::session::Session::estimate_tokens(&build_preamble(context, reasoning_enabled))
}

#[allow(clippy::too_many_arguments)]
pub async fn build_agent_inner<M: Into<rig::DynModel<rig::operation::Completion>>>(
    model: M,
    audio_route: tools::read::AudioRoute,
    image_route: tools::ImageRoute,
    cli: &Cli,
    cfg: &Config,
    context: &ContextFiles,
    permission: Option<PermCheck>,
    ask_tx: Option<AskSender>,
    sandbox: Sandbox,
    reasoning_enabled: bool,
    temperature: Option<f64>,
    // Provider-specific extra body params (e.g. OpenRouter `provider.order` to
    // pin Claude to the Anthropic direct route so `cache_control` is honored).
    // `None` for providers that need no extra routing.
    additional_params: Option<serde_json::Value>,
    #[cfg(feature = "mcp")] mcp_manager: Option<&McpClientManager>,
) -> Agent {
    let preamble = match cli.agent_role {
        #[cfg(unix)]
        AgentRole::Personal => build_static_preamble() + crate::extras::tracks::tools::GUIDANCE,
        _ if cli.emacs => build_static_preamble(),
        _ if cli.print
            && cli.resolve_no_context_files(cfg)
            && (cli.resolve_no_tools(cfg) || cli.tools == ["read"]) =>
        {
            one_shot_preamble(context, true)
        }
        _ => build_preamble(context, reasoning_enabled),
    };

    let model = model.into();
    let model_id = model.id().unwrap_or_default().to_owned();
    #[cfg(not(feature = "multimodal"))]
    let _ = image_route;
    let mut builder = AgentBuilder::new(model).preamble(&preamble);

    if let Some(params) = additional_params {
        builder = builder.additional_params(params);
    }

    let max_turns = cli.resolve_max_agent_turns(cfg);
    builder = builder.default_max_turns(max_turns);

    if let Some(temp) = temperature {
        builder = builder.temperature(temp);
    }

    if cli.resolve_no_tools(cfg) {
        builder.build()
    } else {
        #[cfg(unix)]
        if cli.agent_role == AgentRole::Personal {
            builder = builder.dynamic_tools(crate::extras::tracks::tools::management(
                permission.clone(),
                ask_tx.clone(),
            ));
        }
        #[cfg(unix)]
        if let Ok(Some(tool)) = crate::extras::tracks::tools::PROPOSER.try_with(Clone::clone) {
            builder = builder.dynamic_tools(vec![tool]);
        }
        let max_text_file_size = cfg.max_text_file_size;
        let max_read_lines = cfg.resolve_max_read_lines();
        let max_bash_output_lines = cfg.resolve_max_bash_output_lines();
        let max_grep_results = cfg.resolve_max_grep_results();
        let max_find_results = cfg.resolve_max_find_results();
        let max_list_dir_entries = cfg.resolve_max_list_dir_entries();
        let mut builder = builder
            .tool(
                tools::ReadTool::new(
                    permission.clone(),
                    ask_tx.clone(),
                    max_text_file_size,
                    max_read_lines,
                )
                .with_audio(audio_route, &model_id),
            )
            .tool(tools::WriteTool::new(
                permission.clone(),
                ask_tx.clone(),
                max_text_file_size,
            ))
            .tool(
                tools::EditTool::new(permission.clone(), ask_tx.clone())
                    .with_max_text_file_size(max_text_file_size),
            )
            .tool(tools::BashTool::new(
                permission.clone(),
                ask_tx.clone(),
                sandbox.clone(),
                max_bash_output_lines,
            ))
            .tool(tools::ShellTool::new(
                permission.clone(),
                ask_tx.clone(),
                sandbox.clone(),
            ))
            .tool(tools::GrepTool::new(
                permission.clone(),
                ask_tx.clone(),
                max_grep_results,
            ))
            .tool(tools::FindFilesTool::new(
                permission.clone(),
                ask_tx.clone(),
                max_find_results,
            ))
            .tool(tools::ListDirTool::new(
                permission.clone(),
                ask_tx.clone(),
                max_list_dir_entries,
            ))
            .tool(tools::WriteTodoList::new(
                permission.clone(),
                ask_tx.clone(),
            ))
            .tool(tools::UpdateGoal::new(permission.clone(), ask_tx.clone()))
            .tool(tools::SleepTool::new(permission.clone(), ask_tx.clone()))
            .tool(tools::RequestUserInputTool::new(
                permission.clone(),
                ask_tx.clone(),
            ))
            .tool(tools::context_remaining::ContextRemainingTool::new());

        #[cfg(feature = "multimodal")]
        if image_route == tools::ImageRoute::Codex {
            let accepts_image = crate::extras::multimodal::media_refusal(
                "openai-codex",
                &model_id,
                crate::session::AttachmentKind::Image,
                None,
            )
            .is_none();
            builder = builder.tool(tools::GenerateImageTool::new(
                permission.clone(),
                ask_tx.clone(),
                accepts_image,
            ));
        }
        if let Ok(Some(client)) = tools::html::CLIENT.try_with(Clone::clone) {
            let (preview, render) = tools::html::tools(client, permission.clone(), ask_tx.clone());
            builder = builder.tool(preview).tool(render);
        }

        #[cfg(feature = "subagents")]
        if (cli.tools.is_empty() || cli.tools.iter().any(|name| name == "task"))
            && crate::extras::subagents::is_enabled()
        {
            use crate::extras::subagents::task_tool::TaskTool;
            builder = builder.tool(TaskTool::new(permission.clone(), ask_tx.clone()));
        }

        #[cfg(feature = "mcp")]
        let mut discovery_hook = None;
        #[cfg(feature = "mcp")]
        if let Some(manager) = &mcp_manager {
            let allow_all = cfg.allow_all_mcp_calls.unwrap_or(false);
            if allow_all && let Some(ref perm) = permission {
                perm.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_allow_all_mcp_calls(true);
            }
            let mcp_tools = manager
                .collect_tools(permission.clone(), ask_tx.clone())
                .await;
            if !cli.tools.is_empty() {
                // Explicit MCP names need no discovery round trip. Do not
                // install discovery for servers outside the allowlist.
                for tool in mcp_tools {
                    let name = crate::extras::mcp::discovery::qualified_name(
                        &tool.server_name,
                        &tool.definition.name,
                    );
                    if cli.tools.contains(&name)
                        && let Ok(tool) = tool.into_dynamic_named(&name)
                    {
                        builder = builder.dynamic_tool(tool);
                    }
                }
            } else if !mcp_tools.is_empty() {
                let (tools, hook) = crate::extras::mcp::discovery::deferred_tools(mcp_tools);
                builder = builder.dynamic_tools(tools).add_hook(hook.clone());
                discovery_hook = Some(hook);
            }
        }

        #[cfg(feature = "veles")]
        {
            builder = builder.tool(tools::VelesTool::new(permission.clone(), ask_tx.clone()));
        }

        builder = builder.add_hook(crate::agent::runner::InvalidToolFeedbackHook);
        let agent = builder.build();
        // Remove handlers as well as definitions, before the first snapshot
        // used by a request. Permissions still apply to the retained tools.
        if !cli.tools.is_empty() {
            let server = agent.tool_server_handle();
            for definition in server.snapshot().definitions() {
                if !cli
                    .tools
                    .iter()
                    .any(|name| name == definition.name.as_str())
                {
                    server.remove_tool(definition.name.as_str());
                }
            }
        }
        #[cfg(feature = "mcp")]
        if let Some(hook) = discovery_hook {
            crate::extras::mcp::discovery::eager_names(
                &agent.tool_server_handle().snapshot().definitions(),
                &hook,
            );
        }
        agent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_context() -> ContextFiles {
        ContextFiles {
            agents: None,
            skills: Vec::new(),
            extra_files: Vec::new(),
            #[cfg(feature = "archmd")]
            architecture: None,
        }
    }

    #[tokio::test]
    async fn read_only_batch_has_only_read_in_its_actual_registry() {
        use clap::Parser;
        let cli = Cli::try_parse_from([
            "zerostack",
            "--tools",
            "read",
            "--read-only",
            "--no-context-files",
            "--no-session",
            "-p",
            "listen",
        ])
        .unwrap();
        let client = rig::providers::openai::OpenAIConfig::new("test")
            .connect(rig::http_client::ReqwestClient::from(reqwest::Client::new()));
        let agent = build_agent_inner(
            client.chat("test"),
            tools::read::AudioRoute::Codex,
            tools::ImageRoute::Codex,
            &cli,
            &Config::default(),
            &empty_context(),
            None,
            None,
            Sandbox::new(false, "bwrap"),
            false,
            None,
            None,
            #[cfg(feature = "mcp")]
            None,
        )
        .await;
        let names = agent
            .tool_server_handle()
            .snapshot()
            .definitions()
            .iter()
            .map(|d| d.name.to_string())
            .collect::<Vec<_>>();
        assert_eq!(names, ["read"]);
        let minimal = one_shot_preamble(&empty_context(), true);
        assert!(minimal.contains("## Safety and context"));
        assert!(!minimal.contains("html_preview"));
        assert!(!minimal.contains(TODO_TOOLS_PROMPT));
    }

    #[test]
    fn preamble_starts_with_core_prompt_regardless_of_reasoning() {
        let context = empty_context();
        for reasoning_enabled in [false, true] {
            let preamble = build_preamble(&context, reasoning_enabled);
            assert!(preamble.starts_with(SYSTEM_PROMPT));
            assert!(preamble.contains(TODO_TOOLS_PROMPT));
        }
    }

    #[test]
    fn core_prompt_preserves_local_file_links_without_reasoning_directives() {
        assert!(SYSTEM_PROMPT.contains("Do not use `sandbox:` URLs."));
        assert!(SYSTEM_PROMPT.contains("file:///absolute/path"));
        assert!(!SYSTEM_PROMPT.contains("think step-by-step"));
        assert!(!SYSTEM_PROMPT.contains("Coding Mode"));
    }

    #[test]
    fn core_prompt_guides_explanations_without_changing_technical_content() {
        assert!(SYSTEM_PROMPT.contains("Default to the broad strokes"));
        assert!(SYSTEM_PROMPT.contains("When the reader asks for depth"));
        assert!(SYSTEM_PROMPT.contains("Choose the medium before drafting"));
        assert!(SYSTEM_PROMPT.contains("html_preview and html_render"));
        assert!(SYSTEM_PROMPT.contains("lose only styling, use Markdown"));
        assert!(SYSTEM_PROMPT.contains("Prefer connected paragraphs"));
        assert!(SYSTEM_PROMPT.contains("If the question is answered, stop"));
        assert!(SYSTEM_PROMPT.contains("cause and effect"));
        assert!(SYSTEM_PROMPT.contains("active voice"));
        assert!(SYSTEM_PROMPT.contains("safety conditions"));
        assert!(
            SYSTEM_PROMPT
                .contains("Do not change code, identifiers, commands, paths, or quoted text")
        );
        assert!(SYSTEM_PROMPT.contains("Respond in the user's language"));
        assert!(!SYSTEM_PROMPT.contains("ASD-STE100"));
    }

    #[test]
    fn preamble_preserves_repository_instructions() {
        let mut context = empty_context();
        context.agents = Some("Repository policy: run the project tests.".to_string());
        let preamble = build_preamble(&context, false);
        assert!(preamble.contains(context.agents.as_deref().unwrap()));
        assert!(preamble.contains("Do not claim success without supporting evidence."));
    }
}
