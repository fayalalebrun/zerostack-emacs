use rig::agent::{Agent, AgentBuilder};

use crate::agent::prompt::{SYSTEM_PROMPT, TODO_TOOLS_PROMPT};
use crate::agent::tools;
use crate::cli::Cli;
use crate::config::Config;
use crate::context::ContextFiles;
#[cfg(feature = "mcp")]
use crate::extras::mcp::McpClientManager;
use crate::permission::ask::AskSender;
use crate::permission::checker::PermCheck;
use crate::sandbox::Sandbox;

/// When true, repository context travels as versioned section messages instead
/// of inside the system prompt. The session-based UIs enable this so a change
/// is announced once rather than re-sent on every request.
static SECTIONS_AS_MESSAGES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_sections_as_messages(enabled: bool) {
    SECTIONS_AS_MESSAGES.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub fn sections_as_messages() -> bool {
    SECTIONS_AS_MESSAGES.load(std::sync::atomic::Ordering::Relaxed)
}

/// The part of the preamble that never changes: the base prompt and tool guidance.
pub fn build_static_preamble() -> String {
    let mut preamble = String::with_capacity(SYSTEM_PROMPT.len() + TODO_TOOLS_PROMPT.len() + 1);
    preamble.push_str(SYSTEM_PROMPT);
    preamble.push('\n');
    preamble.push_str(TODO_TOOLS_PROMPT);
    #[cfg(feature = "veles")]
    preamble.push_str(crate::agent::prompt::CODE_SEARCH_PROMPT);
    #[cfg(feature = "memory")]
    preamble.push_str(crate::agent::prompt::MEMORY_TOOLS_PROMPT);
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
    #[cfg(feature = "memory")]
    {
        let mut block = String::new();
        crate::extras::memory::append_memory_block(&mut block, context.memory.as_deref());
        let block = block.trim();
        if !block.is_empty() {
            sections.push(Section::new("memory", block));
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
/// context, working directory, `/add`ed files, memory, and `SUFFIX.md`.
///
/// Used by one-shot modes (print, subagent children, loop) that have no session
/// history to carry section messages. Session-based UIs instead call
/// [`build_static_preamble`] and emit [`build_sections`] through the session.
pub fn build_preamble(context: &ContextFiles, _reasoning_enabled: bool) -> String {
    let suffix = crate::session::storage::load_suffix();
    let context_agents = context.agents.as_deref().unwrap_or("");
    let skills_prompt = crate::context::skills::format_for_prompt(&context.skills);
    let context_skills = skills_prompt.as_deref().unwrap_or("");
    #[cfg(feature = "archmd")]
    let context_architecture = context.architecture.as_deref().unwrap_or("");
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    let total_len = SYSTEM_PROMPT.len()
        + 1
        + TODO_TOOLS_PROMPT.len()
        + if context.agents.is_some() {
            2 + context_agents.len()
        } else {
            0
        }
        + if skills_prompt.is_some() {
            2 + context_skills.len()
        } else {
            0
        }
        + if !cwd.is_empty() { 30 + cwd.len() } else { 0 };

    #[cfg(feature = "veles")]
    let total_len = total_len + crate::agent::prompt::CODE_SEARCH_PROMPT.len();

    #[cfg(feature = "archmd")]
    let total_len = total_len
        + if context.architecture.is_some() {
            2 + context_architecture.len()
        } else {
            0
        };

    #[cfg(feature = "memory")]
    let total_len = total_len
        + context.memory.as_deref().map_or(0, |m| m.len() + 8) // "\n\n---\n\n" + content
        + crate::agent::prompt::MEMORY_TOOLS_PROMPT.len();

    let total_len = total_len + suffix.as_ref().map_or(0, |s| s.len() + 6); // "\n\n---\n\n"

    // Add extra files content to preamble budget
    let extra_files_content: Vec<String> = context
        .extra_files
        .iter()
        .filter_map(|p| {
            std::fs::read_to_string(p)
                .ok()
                .map(|content| format!("Content of {}:\n{}", p.display(), content))
        })
        .collect();
    let extra_files_len: usize = extra_files_content.iter().map(|s| s.len() + 2).sum();
    let total_len = total_len + extra_files_len;

    let mut preamble = String::with_capacity(total_len);

    preamble.push_str(SYSTEM_PROMPT);
    preamble.push('\n');
    preamble.push_str(TODO_TOOLS_PROMPT);
    #[cfg(feature = "veles")]
    preamble.push_str(crate::agent::prompt::CODE_SEARCH_PROMPT);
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
    for content in &extra_files_content {
        preamble.push_str("\n\n---\n\n");
        preamble.push_str(content);
    }
    #[cfg(feature = "memory")]
    {
        crate::extras::memory::append_memory_block(&mut preamble, context.memory.as_deref());
        preamble.push_str(crate::agent::prompt::MEMORY_TOOLS_PROMPT);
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
    let preamble = if sections_as_messages() {
        build_static_preamble()
    } else {
        build_preamble(context, reasoning_enabled)
    };

    let mut builder = AgentBuilder::new(model).preamble(&preamble);

    if let Some(params) = additional_params {
        builder = builder.additional_params(params);
    }

    let max_tokens = cli.resolve_max_tokens(cfg);
    builder = builder.max_tokens(max_tokens);

    let max_turns = cli.resolve_max_agent_turns(cfg);
    builder = builder.default_max_turns(max_turns);

    if let Some(temp) = temperature {
        builder = builder.temperature(temp);
    }

    if cli.resolve_no_tools(cfg) {
        builder.build()
    } else {
        let max_text_file_size = cfg.max_text_file_size;
        let max_read_lines = cfg.resolve_max_read_lines();
        let max_bash_output_lines = cfg.resolve_max_bash_output_lines();
        let max_grep_results = cfg.resolve_max_grep_results();
        let max_find_results = cfg.resolve_max_find_results();
        let max_list_dir_entries = cfg.resolve_max_list_dir_entries();
        let mut builder = builder
            .tool(tools::ReadTool::new(
                permission.clone(),
                ask_tx.clone(),
                max_text_file_size,
                max_read_lines,
            ))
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
        if let Ok(Some(client)) = tools::html::CLIENT.try_with(Clone::clone) {
            let (preview, render) = tools::html::tools(client, permission.clone(), ask_tx.clone());
            builder = builder.tool(preview).tool(render);
        }

        #[cfg(feature = "subagents")]
        if crate::extras::subagents::is_enabled() {
            use crate::extras::subagents::task_tool::TaskTool;
            builder = builder.tool(TaskTool::new(permission.clone(), ask_tx.clone()));
        }

        #[cfg(feature = "memory")]
        {
            use crate::extras::memory::{MemoryRead, MemorySearch, MemoryWrite};
            builder = builder
                .tool(MemoryWrite::new(permission.clone(), ask_tx.clone()))
                .tool(MemoryRead::new(permission.clone(), ask_tx.clone()))
                .tool(MemorySearch::new(permission.clone(), ask_tx.clone()));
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
            if !mcp_tools.is_empty() {
                let (tools, hook) = crate::extras::mcp::discovery::deferred_tools(mcp_tools);
                builder = builder.dynamic_tools(tools).add_hook(hook.clone());
                discovery_hook = Some(hook);
            }
        }

        #[cfg(feature = "advisor")]
        if crate::extras::advisor::with_config(|c| c.enabled) {
            use crate::extras::advisor::AdvisorTool;
            builder = builder.tool(AdvisorTool::new());
        }

        #[cfg(feature = "veles")]
        {
            builder = builder.tool(tools::VelesTool::new(permission.clone(), ask_tx.clone()));
        }

        let agent = builder.build();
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

/// Dedicated system prompt for the `/btw` side-assistant. Deliberately NOT the
/// main coding `SYSTEM_PROMPT`: that one is all about using read/write/bash
/// tools, so pairing it with "you have no tools" made the model refuse and tell
/// the user to wait for the main agent. This prompt frames `/btw` as a quick,
/// read-only Q&A helper whose only job is to answer the user's question.
const BTW_SYSTEM_PROMPT: &str = "\
You are a fast side-assistant for quick \"by the way\" questions during a coding \
session. The user pressed /btw to ask you something in parallel with the main \
assistant, WITHOUT interrupting it.

Your only job: answer the user's question directly, briefly, and helpfully, using \
the conversation so far and the project context below. Reply in the user's \
language.

Match your length to the question: greetings, thanks, or yes/no questions get a \
ONE-LINE reply. Do NOT volunteer project setup, build, run, or test instructions \
unless the user explicitly asks how to build or run. The project context below is \
background for answering; it is NOT a script to recite.

This is a read-only side channel: you have read-only tools (read, grep, \
find_files, list_dir) to look things up, but you CANNOT write files, run \
commands, or change anything, and your reply is NOT saved to the conversation. \
Use the read tools when answering needs a file you do not already have in \
context, and keep it to what the question asks. Do NOT attempt or plan the main \
task, and do NOT tell the user to wait for the main assistant; just answer what \
they asked.";

/// Max model turns for a `/btw` side question. Higher than 1 so it can read a
/// file (or grep) and then answer, but small to keep side questions quick.
const BTW_MAX_TURNS: usize = 8;

/// Builds the isolated `/btw` agent: a lightweight read-only Q&A helper with the
/// project context for reference, NO tools, and a single turn. Never mutates the
/// session.
#[allow(clippy::too_many_arguments)]
pub fn build_btw_agent_inner<M: Into<rig::DynModel<rig::operation::Completion>>>(
    model: M,
    cli: &Cli,
    cfg: &Config,
    context: &ContextFiles,
    permission: &Option<PermCheck>,
    ask_tx: &Option<AskSender>,
    _reasoning_enabled: bool,
    temperature: Option<f64>,
    // See `build_agent_inner`: OpenRouter `provider.order` pin for `anthropic/*`.
    additional_params: Option<serde_json::Value>,
) -> Agent {
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    let mut preamble = String::new();
    preamble.push_str(BTW_SYSTEM_PROMPT);

    // Project context, for reference only — NOT instructions to act on.
    let has_ctx = context.agents.as_deref().is_some_and(|s| !s.is_empty()) || !cwd.is_empty();
    if has_ctx {
        preamble.push_str("\n\n## Project context (for reference)\n");
    }
    if let Some(agents) = context.agents.as_deref()
        && !agents.is_empty()
    {
        preamble.push('\n');
        preamble.push_str(agents);
    }
    if !cli.resolve_no_tools(cfg)
        && let Some(skills) = crate::context::skills::format_for_prompt(&context.skills)
    {
        preamble.push_str("\n\n");
        preamble.push_str(&skills);
    }
    #[cfg(feature = "archmd")]
    if let Some(arch) = context.architecture.as_deref()
        && !arch.is_empty()
    {
        preamble.push_str("\n\n");
        preamble.push_str(arch);
    }
    if !cwd.is_empty() {
        preamble.push_str("\n\nCurrent working directory: ");
        preamble.push_str(&cwd);
    }
    #[cfg(feature = "memory")]
    crate::extras::memory::append_memory_block(&mut preamble, context.memory.as_deref());

    if let Some(s) = crate::session::storage::load_suffix() {
        preamble.push_str("\n\n---\n\n");
        preamble.push_str(&s);
    }

    let max_tokens = cli.resolve_max_tokens(cfg);

    // Honor --no-tools: fall back to a pure-context, single-turn answer.
    if cli.resolve_no_tools(cfg) {
        let mut builder = AgentBuilder::new(model)
            .preamble(&preamble)
            .default_max_turns(1)
            .max_tokens(max_tokens);
        if let Some(params) = additional_params.clone() {
            builder = builder.additional_params(params);
        }
        if let Some(temp) = temperature {
            builder = builder.temperature(temp);
        }
        return builder.build();
    }

    // Read-only tools only (read/grep/find_files/list_dir): a side question can
    // look things up, but has no write/edit/bash, so it still has no side
    // effects to roll back and never mutates the session. Allow multiple turns
    // so it can read then answer.
    let max_text_file_size = cfg.max_text_file_size;
    let max_read_lines = cfg.resolve_max_read_lines();
    let max_grep_results = cfg.resolve_max_grep_results();
    let max_find_results = cfg.resolve_max_find_results();
    let max_list_dir_entries = cfg.resolve_max_list_dir_entries();
    let mut builder = AgentBuilder::new(model)
        .preamble(&preamble)
        .default_max_turns(BTW_MAX_TURNS)
        .max_tokens(max_tokens)
        .tool(tools::ReadTool::new(
            permission.clone(),
            ask_tx.clone(),
            max_text_file_size,
            max_read_lines,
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
        ));

    if let Some(params) = additional_params {
        builder = builder.additional_params(params);
    }

    if let Some(temp) = temperature {
        builder = builder.temperature(temp);
    }

    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_context() -> ContextFiles {
        ContextFiles {
            agents: None,
            themes: Default::default(),
            skills: Vec::new(),
            current_theme_name: None,
            extra_files: Vec::new(),
            #[cfg(feature = "memory")]
            memory: None,
            #[cfg(feature = "archmd")]
            architecture: None,
        }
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
