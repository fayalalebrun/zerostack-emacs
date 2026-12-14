pub mod commands;
pub mod load;
pub mod types;

use std::collections::HashMap;

use compact_str::CompactString;
use serde::{Deserialize, Serialize};

pub use load::*;
pub use types::*;

use crate::permission::{PermissionConfig, PermissionConfigs};

#[cfg(feature = "mcp")]
use crate::extras::mcp::config::McpServerConfig;

#[cfg(feature = "acp")]
use crate::extras::acp::config::AcpServerConfig;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<CompactString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<CompactString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "reasoning-effort")]
    pub reasoning_effort: Option<CompactString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<ServiceTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_tools: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_context_files: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Prefer provider discovery for the context window. Default: true.
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "use-live-model-catalog"
    )]
    pub use_live_model_catalog: Option<bool>,
    /// Tuning for the `persistent` reasoning effort. The effort itself is the
    /// switch; this only changes the size of the budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent: Option<crate::agent::persistent::Settings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reserve_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_recent_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_agent_turns: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_max_nudges: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_text_file_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_read_lines: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bash_output_lines: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_grep_results: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_find_results: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_list_dir_entries: Option<u64>,
    // --- Subagent tool limits (applied when subagents spawn) ---
    #[cfg(feature = "subagents")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_max_read_lines: Option<u64>,
    #[cfg(feature = "subagents")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_max_grep_results: Option<u64>,
    #[cfg(feature = "subagents")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_max_find_results: Option<u64>,
    #[cfg(feature = "subagents")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_max_list_dir_entries: Option<u64>,
    // --- End subagent limits ---
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_enabled: Option<bool>,
    /// Mid-turn compaction threshold as a fraction of the context window.
    /// Defaults to 0.80. Honored only when `compact_enabled` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mid_turn_compact_threshold: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub always_show_welcome: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "auto-update-themes")]
    pub auto_update_themes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_providers: Option<HashMap<String, types::CustomProviderConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "permission-regex")]
    pub permission_regex: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "permission-allow")]
    pub permission_allow: Option<HashMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "permission-ask")]
    pub permission_ask: Option<HashMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "permission-deny")]
    pub permission_deny: Option<HashMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restrictive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accept_all: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yolo: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "sandbox-backend")]
    pub sandbox_backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_all_mcp_calls: Option<bool>,
    #[cfg(feature = "mcp")]
    #[serde(skip_serializing_if = "Option::is_none", rename = "enable-exa-mcp")]
    pub enable_exa_mcp: Option<bool>,
    #[cfg(feature = "mcp")]
    #[serde(
        skip_serializing_if = "Option::is_none",
        rename = "enable-context7-mcp"
    )]
    pub enable_context7_mcp: Option<bool>,
    #[cfg(feature = "mcp")]
    #[serde(skip_serializing_if = "Option::is_none", rename = "enable-grepapp-mcp")]
    pub enable_grepapp_mcp: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_permission_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "permission-modes")]
    pub permission_modes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_tool_details: Option<ShowToolDetails>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_reasoning: Option<bool>,
    /// Configurable status-bar (up to 3 lines). When absent, a built-in
    /// default layout is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statusline: Option<types::StatusLineConfig>,
    /// Left padding (columns) for the chat area. Default: 0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_left_margin: Option<u16>,

    #[cfg(feature = "git-worktree")]
    #[serde(skip_serializing_if = "Option::is_none", rename = "wt-auto-merge")]
    pub wt_auto_merge: Option<bool>,
    #[cfg(feature = "git-worktree")]
    #[serde(skip_serializing_if = "Option::is_none", rename = "wt-base-dir")]
    pub wt_base_dir: Option<String>,

    #[cfg(feature = "git-worktree")]
    #[serde(skip_serializing_if = "Option::is_none", rename = "wt-force")]
    pub wt_force: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_keys: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quick_models: Option<HashMap<String, types::QuickModelConfig>>,
    #[cfg(feature = "mcp")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<HashMap<String, McpServerConfig>>,
    #[cfg(feature = "acp")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_servers: Option<HashMap<String, AcpServerConfig>>,
    #[cfg(feature = "acp")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_host: Option<String>,
    #[cfg(feature = "acp")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_system: Option<types::EditSystem>,
    #[cfg(feature = "subagents")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_max_turns: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_repeated_reads: Option<bool>,
    /// Show the session cost in the status bar even when it is $0.0000 (e.g. when
    /// the model has no per-token pricing configured). Default: false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_cost_always: Option<bool>,
    #[cfg(feature = "subagents")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_enabled: Option<bool>,
    #[cfg(feature = "subagents")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_model: Option<CompactString>,
    #[cfg(feature = "subagents")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_models: Option<Vec<CompactString>>,
    #[cfg(feature = "subagents")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_provider: Option<CompactString>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colors: Option<types::ColorsConfig>,

    #[cfg(feature = "advisor")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advisor: Option<types::AdvisorConfig>,
}

impl Config {
    pub fn resolve_goal_max_nudges(&self) -> usize {
        self.goal_max_nudges.unwrap_or(10)
    }

    pub fn custom_providers_map(&self) -> HashMap<String, types::CustomProviderConfig> {
        self.custom_providers.clone().unwrap_or_default()
    }

    /// Whether requests for `provider` go through the Anthropic-native API
    /// route. This is the route that enables prompt caching and reports
    /// `input_tokens` *excluding* cached/cache-creation tokens, so it is the
    /// only one whose context accounting must add the cache fields back in
    /// (see [`Session::real_input_tokens`](crate::session::Session::real_input_tokens)).
    ///
    /// Keyed on the resolved provider *kind*, not the user-facing name: a
    /// custom provider registered under any name but with
    /// `provider_type = "anthropic"` still hits the native route, while
    /// OpenRouter — even when serving a Claude model — normalizes usage to the
    /// OpenAI shape (`input_tokens` already includes cached) and must not.
    pub fn is_anthropic_native(&self, provider: &str) -> bool {
        let kind_name = self
            .custom_providers
            .as_ref()
            .and_then(|m| m.get(provider))
            .map(|c| c.provider_type.as_str())
            .unwrap_or(provider);
        matches!(
            crate::auth::ProviderKind::from_name(kind_name),
            Some(crate::auth::ProviderKind::Anthropic)
        )
    }

    pub fn resolve_context_window(&self, provider: &str, model_id: &str) -> u64 {
        self.known_context_window(provider, model_id)
            .unwrap_or(128_000)
    }

    pub fn known_context_window(&self, provider: &str, model_id: &str) -> Option<u64> {
        if let Some(cw) = self.context_window {
            return Some(cw);
        }
        if self.use_live_model_catalog.unwrap_or(true)
            && let Some(window) = crate::model_discovery::capabilities(provider, model_id)
                .and_then(|caps| caps.effective_window())
        {
            return Some(window);
        }
        Self::catalog_context_window(provider, model_id)
    }

    fn codex_effective_input_window(model_id: &str) -> Option<u64> {
        if model_id.starts_with("gpt-5.6-") {
            Some(362_000)
        } else if model_id == "gpt-5.5"
            || model_id.starts_with("gpt-5.5-")
            || model_id.contains("codex")
        {
            Some(272_000)
        } else {
            None
        }
    }

    /// The model's context window straight from the static catalog, or `None`
    /// when the provider/model is not listed (custom gateways, ollama, or an id
    /// without a `context` entry). Unlike [`resolve_context_window`], this
    /// ignores the config override and the 128k fallback, so callers can tell a
    /// real catalog value apart from the default.
    pub fn catalog_context_window(provider: &str, model_id: &str) -> Option<u64> {
        let entries = crate::models_catalog::catalog_entries(provider)?;
        let catalog = entries
            .iter()
            .find(|e| e.id == model_id)
            .and_then(|e| e.context_length)
            .map(|cl| cl as u64);
        if matches!(provider, "openai-codex" | "codex")
            && let Some(window) = Self::codex_effective_input_window(model_id)
        {
            return Some(catalog.map_or(window, |cw| cw.min(window)));
        }
        catalog
    }

    pub fn resolve_reserve_tokens(
        &self,
        model_id: &str,
        qm: &HashMap<String, types::QuickModelConfig>,
    ) -> u64 {
        if let Some(rt) = self.reserve_tokens {
            return rt;
        }
        for qmc in qm.values() {
            if qmc.model.as_str() == model_id
                && let Some(rt) = qmc.reserve_tokens
            {
                return rt;
            }
        }
        8_192
    }

    pub fn resolve_keep_recent_tokens(&self) -> u64 {
        self.keep_recent_tokens.unwrap_or(10_000)
    }

    pub fn resolve_chat_left_margin(&self) -> u16 {
        self.chat_left_margin.unwrap_or(0)
    }

    /// Resolves temperature: CLI `--temperature` > quick-model `temperature` >
    /// global `temperature`. Returns `None` when no temperature is configured.
    pub fn resolve_temperature(
        &self,
        cli: &crate::cli::Cli,
        model_id: &str,
        qm: &HashMap<String, types::QuickModelConfig>,
    ) -> Option<f64> {
        if let Some(temp) = cli.temperature {
            return Some(temp.clamp(0.0, 2.0));
        }
        for qmc in qm.values() {
            if qmc.model.as_str() == model_id
                && let Some(temp) = qmc.temperature
            {
                return Some(temp.clamp(0.0, 2.0));
            }
        }
        self.temperature.map(|t| t.clamp(0.0, 2.0))
    }

    pub fn resolve_extra_body(
        &self,
        model_id: &str,
        qm: &HashMap<String, types::QuickModelConfig>,
    ) -> Option<serde_json::Value> {
        for qmc in qm.values() {
            if qmc.model.as_str() == model_id
                && let Some(eb) = &qmc.extra_body
            {
                return Some(eb.clone());
            }
        }
        self.extra_body.clone()
    }

    pub fn resolve_reasoning_effort(
        &self,
        cli: &crate::cli::Cli,
        provider: &str,
        model_id: &str,
        qm: &HashMap<String, types::QuickModelConfig>,
    ) -> Option<CompactString> {
        if !crate::provider::supports_reasoning_effort(provider, model_id) {
            crate::agent::persistent::deactivate();
            return None;
        }
        let quick_effort = qm.values().find_map(|qmc| {
            (qmc.provider.as_str() == provider && qmc.model.as_str() == model_id)
                .then(|| qmc.reasoning_effort.as_deref())
                .flatten()
        });
        let default = crate::model_discovery::capabilities(provider, model_id)
            .and_then(|caps| caps.default_reasoning_level);
        let configured = cli
            .reasoning_effort
            .as_deref()
            .or(quick_effort)
            .or(self.reasoning_effort.as_deref())
            .or(default.as_deref());
        // Resolve without an early return: the budget must be cleared when the
        // effort is unset, not only when it changes to another value.
        let resolved = configured.and_then(|effort| {
            crate::provider::normalize_reasoning_effort_value(provider, model_id, effort)
        });
        // Every caller resolves the effort as an argument to the agent build, so this
        // is the one place that knows which effort the next turn will use. The
        // persistent budget follows it: started here, kept while unchanged, and
        // cleared when the effort moves away from it.
        if configured.is_some() && resolved.is_none() {
            // A typo or an effort the model does not list would otherwise vanish
            // silently, and the session would run at the default effort.
            static WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                eprintln!(
                    "reasoning effort '{}' is not supported by {provider}/{model_id}; using the default",
                    configured.unwrap_or_default()
                );
            }
        }
        let settings = self.persistent.clone().unwrap_or_default();
        crate::agent::persistent::activate(resolved.as_deref(), &settings);
        resolved.map(CompactString::new)
    }

    pub fn resolve_compact_enabled(&self) -> bool {
        self.compact_enabled.unwrap_or(true)
    }

    /// Mid-turn compaction pressure threshold as a fraction of the context
    /// window. Defaults to 80% to protect long tool-call sequences. Invalid
    /// explicit values disable this check. The caller must also check
    /// [`resolve_compact_enabled`](Self::resolve_compact_enabled).
    pub fn resolve_mid_turn_compact_threshold(&self) -> Option<f64> {
        match self.mid_turn_compact_threshold {
            Some(t) if t > 0.0 && t <= 1.0 => Some(t),
            None => Some(0.80),
            _ => None,
        }
    }

    pub fn resolve_max_read_lines(&self) -> u64 {
        self.max_read_lines.unwrap_or(2000)
    }

    /// Returns `None` when no cap is configured — preserves the historical
    /// "no bash output truncation" behaviour.
    pub fn resolve_max_bash_output_lines(&self) -> Option<u64> {
        self.max_bash_output_lines
    }

    pub fn resolve_max_grep_results(&self) -> u64 {
        self.max_grep_results.unwrap_or(150)
    }

    pub fn resolve_max_find_results(&self) -> u64 {
        self.max_find_results.unwrap_or(150)
    }

    pub fn resolve_max_list_dir_entries(&self) -> Option<u64> {
        self.max_list_dir_entries.or(Some(150))
    }

    #[cfg(feature = "subagents")]
    pub fn resolve_subagent_max_read_lines(&self) -> u64 {
        self.subagent_max_read_lines.unwrap_or(2000)
    }

    #[cfg(feature = "subagents")]
    pub fn resolve_subagent_max_grep_results(&self) -> u64 {
        self.subagent_max_grep_results.unwrap_or(200)
    }

    #[cfg(feature = "subagents")]
    pub fn resolve_subagent_max_find_results(&self) -> u64 {
        self.subagent_max_find_results.unwrap_or(200)
    }

    #[cfg(feature = "subagents")]
    pub fn resolve_subagent_max_list_dir_entries(&self) -> Option<u64> {
        self.subagent_max_list_dir_entries
    }

    pub fn resolve_always_show_welcome(&self) -> bool {
        self.always_show_welcome.unwrap_or(false)
    }

    pub fn resolve_show_reasoning(&self) -> bool {
        self.show_reasoning.unwrap_or(false)
    }

    pub fn resolve_auto_update_themes(&self) -> Option<bool> {
        self.auto_update_themes
    }

    pub fn resolve_show_cost_always(&self) -> bool {
        self.show_cost_always.unwrap_or(false)
    }

    #[cfg(feature = "mcp")]
    pub fn resolve_enable_exa_mcp(&self) -> bool {
        self.enable_exa_mcp.unwrap_or(true)
    }

    #[cfg(feature = "mcp")]
    pub fn resolve_enable_context7_mcp(&self) -> bool {
        self.enable_context7_mcp.unwrap_or(false)
    }

    #[cfg(feature = "mcp")]
    pub fn resolve_enable_grepapp_mcp(&self) -> bool {
        self.enable_grepapp_mcp.unwrap_or(false)
    }

    pub fn build_permission_config(&self) -> PermissionConfigs {
        let glob: PermissionConfig = self
            .permission
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();

        let regex: PermissionConfig = self
            .permission_regex
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();

        let mut perm_configs = PermissionConfigs { glob, regex };

        if let Some(allow) = &self.permission_allow {
            perm_configs.glob.allow_entries = Some(allow.clone());
        }
        if let Some(ask) = &self.permission_ask {
            perm_configs.glob.ask_entries = Some(ask.clone());
        }
        if let Some(deny) = &self.permission_deny {
            perm_configs.glob.deny_entries = Some(deny.clone());
        }

        perm_configs
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ShowToolDetails {
    Bool(bool),
    Lines(usize),
}

impl Default for ShowToolDetails {
    fn default() -> Self {
        ShowToolDetails::Lines(1)
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ResolvedShowToolDetails {
    Off,
    Limited(usize),
    Unlimited,
}

/// Convenience: resolves temperature with all sources (CLI, quick model, global config).
pub fn resolve_temperature(cli: &crate::cli::Cli, cfg: &Config, model_id: &str) -> Option<f64> {
    let qm = quick_models_map(cfg);
    cfg.resolve_temperature(cli, model_id, &qm)
}

pub fn resolve_extra_body(cfg: &Config, model_id: &str) -> Option<serde_json::Value> {
    let qm = quick_models_map(cfg);
    cfg.resolve_extra_body(model_id, &qm)
}

pub fn resolve_reasoning_effort(
    cli: &crate::cli::Cli,
    cfg: &Config,
    provider: &str,
    model_id: &str,
) -> Option<CompactString> {
    let qm = quick_models_map(cfg);
    cfg.resolve_reasoning_effort(cli, provider, model_id, &qm)
}

impl ShowToolDetails {
    pub fn resolve(&self) -> ResolvedShowToolDetails {
        match self {
            ShowToolDetails::Bool(false) => ResolvedShowToolDetails::Off,
            ShowToolDetails::Bool(true) => ResolvedShowToolDetails::Unlimited,
            ShowToolDetails::Lines(n) => ResolvedShowToolDetails::Limited(*n),
        }
    }
}
