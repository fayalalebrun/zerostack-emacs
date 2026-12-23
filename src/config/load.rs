use std::collections::HashMap;
use std::path::PathBuf;

use compact_str::CompactString;

use std::io;

use crate::config::{Config, EditSystem, QuickModelConfig};
#[cfg(feature = "mcp")]
use crate::extras::mcp::config::McpServerConfig;
use crate::session::storage;

fn resolve_config_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("ZS_CONFIG_DIR") {
        let dir = PathBuf::from(dir);
        let toml = dir.join("config.toml");
        let json = dir.join("config.json");
        if toml.exists() {
            return toml;
        }
        if json.exists() {
            return json;
        }
        return toml;
    }

    if let Some(config_dir) = dirs::config_dir() {
        let dir = config_dir.join("zerostack");
        let toml = dir.join("config.toml");
        let json = dir.join("config.json");
        if toml.exists() {
            return toml;
        }
        if json.exists() {
            return json;
        }
    }

    let dir = storage::data_dir();
    let toml = dir.join("config.toml");
    let json = dir.join("config.json");
    if toml.exists() {
        toml
    } else if json.exists() {
        json
    } else {
        toml
    }
}

pub fn config_file_path() -> PathBuf {
    resolve_config_path()
}

fn default_quick_models() -> HashMap<String, QuickModelConfig> {
    let mut map = HashMap::new();
    map.insert(
        "deepseek-v4-flash".to_string(),
        QuickModelConfig {
            provider: CompactString::new("openrouter"),
            model: CompactString::new("deepseek/deepseek-v4-flash"),
            input_token_cost: 0.0983,
            output_token_cost: 0.1966,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            reasoning_effort: None,
        },
    );
    map.insert(
        "deepseek-v4-pro".to_string(),
        QuickModelConfig {
            provider: CompactString::new("openrouter"),
            model: CompactString::new("deepseek/deepseek-v4-pro"),
            input_token_cost: 0.435,
            output_token_cost: 0.87,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            reasoning_effort: None,
        },
    );
    map
}

pub fn quick_models_map(cfg: &Config) -> HashMap<String, QuickModelConfig> {
    cfg.quick_models.clone().unwrap_or_default()
}

pub fn save_quick_model(
    name: &str,
    provider: &str,
    model: &str,
    input_token_cost: f64,
    output_token_cost: f64,
) -> std::io::Result<()> {
    let path = resolve_config_path();
    let mut cfg: Config = if path.exists() {
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        match path.extension().and_then(|e| e.to_str()) {
            Some("toml") => toml::from_str(&content).map_err(std::io::Error::other)?,
            _ => serde_json::from_str(&content).map_err(std::io::Error::other)?,
        }
    } else {
        Config::default()
    };

    let quick_models = cfg.quick_models.get_or_insert_with(HashMap::new);
    quick_models.insert(
        name.to_string(),
        QuickModelConfig {
            provider: CompactString::new(provider),
            model: CompactString::new(model),
            input_token_cost,
            output_token_cost,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            reasoning_effort: None,
        },
    );

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid config path")
    })?;
    std::fs::create_dir_all(parent)?;
    match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => {
            let content = toml::to_string(&cfg).map_err(std::io::Error::other)?;
            std::fs::write(&path, content)?;
        }
        _ => std::fs::write(&path, serde_json::to_string_pretty(&cfg)?)?,
    }
    Ok(())
}

fn rich_default_config() -> Config {
    Config {
        quick_models: Some(default_quick_models()),
        provider: Some(CompactString::new("openrouter")),
        model: Some(CompactString::new("deepseek/deepseek-v4-pro")),
        max_tokens: Some(16384),
        compact_enabled: Some(true),
        max_text_file_size: Some(1_048_576),
        edit_system: Some(EditSystem::Hashedit),
        default_permission_mode: Some("standard".to_string()),
        #[cfg(feature = "subagents")]
        subagent_max_read_lines: Some(2000),
        #[cfg(feature = "subagents")]
        subagent_max_grep_results: Some(200),
        #[cfg(feature = "subagents")]
        subagent_max_find_results: Some(200),
        ..Default::default()
    }
}

/// Project-local config override, resolved relative to the process CWD.
pub const LOCAL_CONFIG_PATH: &str = ".zerostack/config.toml";

/// Parse a config file into JSON for the unknown-key check. The typed parse
/// has already succeeded by the time this runs, so a failure here only means
/// the file cannot be inspected — never a reason to abort.
fn config_file_value(path: &std::path::Path, content: &str) -> Option<serde_json::Value> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => toml::from_str::<toml::Value>(content)
            .ok()
            .and_then(|value| serde_json::to_value(&value).ok()),
        _ => serde_json::from_str::<serde_json::Value>(content).ok(),
    }
}

/// Top-level keys in a parsed config file that do not map to a known `Config`
/// field — typos, or keys gated behind a cargo feature that is not compiled in.
/// The known set comes from serializing `cfg` back to JSON, so it tracks field
/// renames and needs no manual list.
pub fn unknown_keys(file: &serde_json::Value, cfg: &Config) -> Vec<String> {
    let Ok(known) = serde_json::to_value(cfg) else {
        return Vec::new();
    };
    let (Some(file_obj), Some(known_obj)) = (file.as_object(), known.as_object()) else {
        return Vec::new();
    };
    file_obj
        .keys()
        .filter(|key| !known_obj.contains_key(*key))
        .cloned()
        .collect()
}

fn warn_unknown_keys(source: &str, file: &serde_json::Value, cfg: &Config) {
    for key in unknown_keys(file, cfg) {
        eprintln!(
            "warning: {}: unknown config key '{}' (typo, or requires a cargo feature not compiled in)",
            source, key
        );
    }
}

/// Merge `.zerostack/config.toml` over the global config when it exists.
///
/// Except for board and personal agent settings, the local file can set any key,
/// including `yolo` or permission rules — so a note is printed whenever an
/// override is applied.
fn apply_local_override(cfg: &mut Config) {
    let path = std::path::Path::new(LOCAL_CONFIG_PATH);
    if !path.exists() {
        return;
    }
    let content = std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!(
            "error: failed to read project config ({}): {}\n\
             Fix the file or remove it to use the global config.",
            path.display(),
            e,
        );
        std::process::exit(1);
    });
    match merge_config_override(cfg, &content) {
        Ok(merged) => {
            tracing::info!(
                "applied project-local config override from {}",
                path.display()
            );
            eprintln!(
                "note: applied project-local config override from {}",
                path.display()
            );
            if let Some(value) = config_file_value(path, &content) {
                warn_unknown_keys(LOCAL_CONFIG_PATH, &value, &merged);
            }
            *cfg = merged;
        }
        Err(e) => {
            eprintln!(
                "error: {} is not a valid config: {}\n\
                 Fix the file or remove it to use the global config.",
                path.display(),
                e,
            );
            std::process::exit(1);
        }
    }
}

/// Merge a project-local TOML config fragment over `base`: keys present in
/// `local_toml` win, tables (`quick_models`, `mcp_servers`, ...) merge per key,
/// and scalars and arrays replace.
pub fn merge_config_override(base: &Config, local_toml: &str) -> Result<Config, String> {
    let local: toml::Value = toml::from_str(local_toml).map_err(|e| e.to_string())?;
    let mut local_json = serde_json::to_value(&local).map_err(|e| e.to_string())?;
    // Opening the board can upload a local executable. Never let a checkout
    // enable that, redirect it, or select a local file for upload.
    if let Some(fields) = local_json.as_object_mut() {
        fields.remove("board");
        fields.remove("agent");
        // A checkout cannot grant itself unattended handoffs to another
        // machine, including via the pattern-list shortcuts.
        for key in [
            "permission",
            "permission-regex",
            "permission-allow",
            "permission-ask",
            "permission-deny",
        ] {
            if let Some(map) = fields.get_mut(key).and_then(|v| v.as_object_mut()) {
                map.remove("track_propose");
                for name in ["allow_entries", "ask_entries", "deny_entries"] {
                    if let Some(entries) = map.get_mut(name).and_then(|v| v.as_object_mut()) {
                        entries.remove("track_propose");
                    }
                }
            }
        }
    }
    // `Config` skips `None` fields when serializing, so the base JSON holds
    // exactly the keys that are set and the local JSON exactly the keys the
    // project file sets.
    let mut base_json = serde_json::to_value(base).map_err(|e| e.to_string())?;
    deep_merge_json(&mut base_json, local_json);
    serde_json::from_value(base_json).map_err(|e| e.to_string())
}

/// Deep-merge `over` into `base`: objects merge recursively per key, any other
/// value replaces.
fn deep_merge_json(base: &mut serde_json::Value, over: serde_json::Value) {
    match (base, over) {
        (serde_json::Value::Object(base_map), serde_json::Value::Object(over_map)) => {
            for (key, value) in over_map {
                match base_map.get_mut(&key) {
                    Some(existing) => deep_merge_json(existing, value),
                    None => {
                        base_map.insert(key, value);
                    }
                }
            }
        }
        (slot, value) => *slot = value,
    }
}

pub fn load() -> (Config, bool) {
    load_config(true)
}

/// The board is not a project. Never pick up an OAuth server from the
/// directory in which the user happened to start Emacs (or SSH).
#[cfg(unix)]
pub(crate) fn load_global() -> Config {
    load_config(false).0
}

fn load_config(project: bool) -> (Config, bool) {
    let path = resolve_config_path();
    let is_first_startup = !path.exists();
    #[allow(unused_mut)]
    let mut cfg: Config = if is_first_startup {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let default = rich_default_config();
        if path.extension().and_then(|e| e.to_str()) == Some("toml")
            && let Ok(content) = toml::to_string(&default)
        {
            std::fs::write(&path, content).ok();
        }
        default
    } else {
        let content = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            eprintln!(
                "error: failed to read config file ({}): {}\n\
                 Fix the file or remove it to use defaults.",
                path.display(),
                e,
            );
            std::process::exit(1);
        });
        let parsed: Config = match path.extension().and_then(|e| e.to_str()) {
            Some("toml") => toml::from_str(&content).unwrap_or_else(|e| {
                eprintln!(
                    "error: {} is not a valid config: {}\n\
                      Fix the file or remove it to use defaults.",
                    path.display(),
                    e,
                );
                std::process::exit(1);
            }),
            _ => serde_json::from_str(&content).unwrap_or_else(|e| {
                eprintln!(
                    "error: {} is not a valid config: {}\n\
                      Fix the file or remove it to use defaults.",
                    path.display(),
                    e,
                );
                std::process::exit(1);
            }),
        };
        // Warn about keys the typed parse silently dropped: typos, or settings
        // that need a cargo feature this build does not have.
        if let Some(value) = config_file_value(&path, &content) {
            warn_unknown_keys(&path.display().to_string(), &value, &parsed);
        }
        parsed
    };

    // Project-local override, applied before MCP defaults so a local file can
    // switch a default server on.
    // The personal daemon must not run a checkout's MCP command under a
    // globally trusted server name, even if a local file appears in its cwd.
    #[cfg(unix)]
    let personal = crate::extras::tracks::in_agent_directory();
    #[cfg(not(unix))]
    let personal = false;
    if project && !personal {
        apply_local_override(&mut cfg);
    }

    #[cfg(feature = "mcp")]
    inject_mcp_defaults(&mut cfg);

    (cfg, is_first_startup)
}

#[cfg(feature = "mcp")]
pub fn inject_mcp_defaults(cfg: &mut Config) {
    let mut servers = cfg.mcp_servers.take().unwrap_or_default();

    if cfg.resolve_enable_exa_mcp() {
        let mut headers = HashMap::new();
        if let Ok(key) = std::env::var("EXA_API_KEY") {
            headers.insert("x-api-key".to_string(), key);
        }
        servers
            .entry("Exa Web Search".to_string())
            .or_insert(McpServerConfig::Url {
                url: "https://mcp.exa.ai/mcp".to_string(),
                headers,
                oauth: None,
                connect_timeout_secs: crate::extras::mcp::config::DEFAULT_CONNECT_TIMEOUT_SECS,
                discovery_timeout_secs: crate::extras::mcp::config::DEFAULT_DISCOVERY_TIMEOUT_SECS,
                tool_timeout_secs: crate::extras::mcp::config::DEFAULT_TOOL_TIMEOUT_SECS,
            });
    } else {
        servers.remove("Exa Web Search");
    }

    if cfg.resolve_enable_context7_mcp() {
        let mut headers = HashMap::new();
        if let Ok(key) = std::env::var("CONTEXT7_API_KEY") {
            headers.insert("authorization".to_string(), format!("Bearer {key}"));
        }
        servers
            .entry("Context7".to_string())
            .or_insert(McpServerConfig::Url {
                url: "https://mcp.context7.com/mcp".to_string(),
                headers,
                oauth: None,
                connect_timeout_secs: crate::extras::mcp::config::DEFAULT_CONNECT_TIMEOUT_SECS,
                discovery_timeout_secs: crate::extras::mcp::config::DEFAULT_DISCOVERY_TIMEOUT_SECS,
                tool_timeout_secs: crate::extras::mcp::config::DEFAULT_TOOL_TIMEOUT_SECS,
            });
    } else {
        servers.remove("Context7");
    }

    if cfg.resolve_enable_grepapp_mcp() {
        let mut headers = HashMap::new();
        if let Ok(key) = std::env::var("GREP_APP_API_KEY") {
            headers.insert("authorization".to_string(), format!("Bearer {key}"));
        }
        servers
            .entry("Grep.app".to_string())
            .or_insert(McpServerConfig::Url {
                url: "https://mcp.grep.app".to_string(),
                headers,
                oauth: None,
                connect_timeout_secs: crate::extras::mcp::config::DEFAULT_CONNECT_TIMEOUT_SECS,
                discovery_timeout_secs: crate::extras::mcp::config::DEFAULT_DISCOVERY_TIMEOUT_SECS,
                tool_timeout_secs: crate::extras::mcp::config::DEFAULT_TOOL_TIMEOUT_SECS,
            });
    } else {
        servers.remove("Grep.app");
    }

    cfg.mcp_servers = Some(servers);
}

pub fn save_config(cfg: &Config) -> io::Result<()> {
    let mut cfg = cfg.clone();
    #[cfg(feature = "mcp")]
    {
        if let Some(ref mut servers) = cfg.mcp_servers {
            servers.remove("Exa Web Search");
            servers.remove("Context7");
            servers.remove("Grep.app");
        }
    }
    let path = resolve_config_path();
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid config path"))?;
    std::fs::create_dir_all(parent)?;
    match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => {
            let content = toml::to_string(&cfg).map_err(io::Error::other)?;
            std::fs::write(&path, content)?;
        }
        _ => std::fs::write(&path, serde_json::to_string_pretty(&cfg)?)?,
    }
    Ok(())
}
