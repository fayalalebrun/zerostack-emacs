use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use compact_str::CompactString;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{Config, EditSystem, QuickModelConfig};
#[cfg(feature = "mcp")]
use crate::extras::mcp::config::McpServerConfig;
use crate::session::storage;

/// The system file supplies defaults, never a save destination. In particular
/// ZS_CONFIG_DIR changes the user layer, not the location of machine defaults.
#[cfg(unix)]
const SYSTEM_FILE: Option<&str> = Some("/etc/zerostack/config.toml");
#[cfg(not(unix))]
const SYSTEM_FILE: Option<&str> = None;

/// Keep the old search order for existing files, including legacy JSON. A
/// first explicit save goes to the user config directory, not the data store.
pub fn config_file_path() -> PathBuf {
    fn existing(dir: &Path) -> Option<PathBuf> {
        ["config.toml", "config.json"].into_iter().map(|name| dir.join(name))
            // Don't silently bypass inaccessible files or dangling managed links.
            .find(|path| !matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
    }
    if let Some(dir) = std::env::var_os("ZS_CONFIG_DIR") {
        let dir = PathBuf::from(dir);
        return existing(&dir).unwrap_or_else(|| dir.join("config.toml"));
    }
    let data = storage::data_dir();
    let user = dirs::config_dir()
        .map(|dir| dir.join("zerostack"))
        .unwrap_or_else(|| data.clone());
    existing(&user)
        .or_else(|| existing(&data))
        .unwrap_or_else(|| user.join("config.toml"))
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

/// Patch only explicit user choices. Never serialize the effective Config:
/// even its nested structures contain defaults not present in the input.
pub async fn save_user_settings(patch: Value) -> Result<()> {
    write_patch(&config_file_path(), SYSTEM_FILE.map(Path::new), patch).await
}

async fn write_patch(user: &Path, system: Option<&Path>, patch: Value) -> Result<()> {
    ensure!(
        system != Some(user),
        "refusing to write the system configuration"
    );
    let dir = user.parent().context("config file has no parent")?;
    std::fs::create_dir_all(dir)?;
    // Cooperate with concurrent setters. Atomic replacement alone would let
    // two independent board changes overwrite each other. Keep dotfile links.
    let (target, _lock) = crate::fs::lock_file_path(user).await?;
    if let Some(path) = system {
        ensure!(
            target != path && path.canonicalize().ok().as_ref() != Some(&target),
            "refusing to write the system configuration"
        );
    }
    if user.is_symlink() || target.try_exists()? {
        ensure!(
            !target.metadata()?.permissions().readonly(),
            "{} is read-only",
            user.display()
        );
    }
    let mut document = read_document(user)?.unwrap_or_else(|| json!({}));
    if let Some(models) = patch.get("quick_models").and_then(Value::as_object) {
        // A disabled name still exists. Merging a new shortcut into it
        // would silently leave the newly saved model disabled.
        let shared = system
            .map(read_document)
            .transpose()?
            .flatten()
            .unwrap_or_default();
        for name in models.keys() {
            ensure!(
                document["quick_models"].get(name).is_none()
                    && shared["quick_models"].get(name).is_none(),
                "quick model already exists: {name}"
            );
        }
    }
    deep_merge_json(&mut document, patch);
    let text = if user.extension().is_some_and(|ext| ext == "toml") {
        toml::to_string(&document)?
    } else {
        serde_json::to_string_pretty(&document)?
    };
    storage::atomic_write(&target, text.as_bytes())
        .with_context(|| format!("save {}", user.display()))
}

fn builtin_config() -> Config {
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

/// Parse fragments before typed deserialization: a user can set just one
/// timeout or header on a server whose URL was supplied by the system.
fn read_document(path: &Path) -> Result<Option<Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {
            return Ok(None);
        }
        Err(e) => return Err(e).with_context(|| format!("read config {}", path.display())),
    };
    // Avoid echoing complete lines (possibly with credentials) on syntax errors.
    let doc: Value = if path.extension().is_some_and(|ext| ext == "toml") {
        let value = toml::from_str::<toml::Table>(&text).map_err(|e| {
            let line = e.span().map_or(1, |span| {
                1 + text.as_bytes()[..span.start]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
            });
            anyhow::anyhow!("invalid TOML in {} near line {line}", path.display())
        })?;
        serde_json::to_value(value)?
    } else {
        serde_json::from_str(&text)
            .with_context(|| format!("invalid JSON in {}", path.display()))?
    };
    ensure!(
        doc.is_object(),
        "{} must contain a configuration object",
        path.display()
    );
    Ok(Some(doc))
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

fn filter_project(local_json: &mut Value) {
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
}

#[cfg(test)]
pub fn merge_config_override(base: &Config, local_toml: &str) -> Result<Config, String> {
    let mut doc: Value = toml::from_str(local_toml).map_err(|e| e.to_string())?;
    filter_project(&mut doc);
    let mut merged = serde_json::to_value(base).map_err(|e| e.to_string())?;
    merge_layer(&mut merged, &doc, &mut [])
        .and_then(|_| decode(&merged))
        .map_err(|e| e.to_string())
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

/// Keep the actual fragments for `config sources`. Serializing each one as
/// a Config would invent values (e.g. empty board.ssh-hosts) at every layer.
pub(super) struct Loaded {
    pub config: Config,
    pub layers: Vec<(String, Value)>,
}

pub fn load() -> Result<Config> {
    Ok(load_layers(true)?.config)
}

pub fn load_global() -> Result<Config> {
    Ok(load_layers(false)?.config)
}

pub(super) fn load_layers(project: bool) -> Result<Loaded> {
    // Never let a checkout supply a command for an unattended check.
    #[cfg(unix)]
    let project = project && !crate::extras::tracks::in_agent_directory();
    from_paths(
        SYSTEM_FILE.map(Path::new),
        &config_file_path(),
        project.then(|| Path::new(LOCAL_CONFIG_PATH)),
    )
}

pub(super) fn from_paths(
    system: Option<&Path>,
    user: &Path,
    project: Option<&Path>,
) -> Result<Loaded> {
    let mut merged = serde_json::to_value(builtin_config())?;
    let mut config = decode(&merged)?;
    let mut layers = Vec::new();
    for (path, local) in [(system, false), (Some(user), false), (project, true)] {
        let Some(path) = path else { continue };
        let Some(mut doc) = read_document(path)? else {
            continue;
        };
        if local {
            filter_project(&mut doc);
        }
        if let Some(Value::Object(settings)) = doc.get_mut("persistent") {
            for key in ["budget_seconds", "refresh_seconds"] {
                if let Some(value) = settings.remove(&key.replace('_', "-")) {
                    ensure!(
                        settings.insert(key.into(), value).is_none(),
                        "duplicate {key} in {}",
                        path.display()
                    );
                }
            }
        }
        config = merge_layer(&mut merged, &doc, &mut layers)
            .and_then(|_| decode(&merged))
            .with_context(|| format!("{} is not a valid config", path.display()))?;
        warn_unknown_keys(&path.display().to_string(), &doc, &config);
        if local {
            eprintln!(
                "note: applied project-local config override from {}",
                path.display()
            );
        }
        layers.push((path.display().to_string(), doc));
    }
    #[cfg(feature = "mcp")]
    finish_mcp_defaults(&mut config, &merged, &mut layers);
    Ok(Loaded { config, layers })
}

fn merge_layer(base: &mut Value, layer: &Value, _prior: &mut [(String, Value)]) -> Result<()> {
    // A provider switch without an explicit model uses that provider's
    // fallback, not an incompatible model id from the previous provider.
    if let Some(provider) = layer.get("provider")
        && provider != &base["provider"]
    {
        base.as_object_mut().unwrap().remove("model");
    }
    // A legacy boolean mode and default_permission_mode express the same
    // choice. An inherited yolo=true must not defeat a higher readonly mode.
    let modes = ["yolo", "accept_all", "restrictive"];
    if layer.get("default_permission_mode").is_some() || modes.iter().any(|key| layer[*key] == true)
    {
        for key in modes {
            base.as_object_mut().unwrap().remove(key);
        }
    }
    #[cfg(feature = "mcp")]
    if let Some(servers) = layer.get("mcp_servers").and_then(Value::as_object) {
        for (name, server) in servers {
            let command = server.get("command").is_some();
            let url = server.get("url").is_some();
            ensure!(
                !(command && url),
                "MCP server {name} has both command and url"
            );
            // Switching transports replaces the entry. Otherwise serde's
            // untagged enum could silently select the inherited command.
            if (command && base["mcp_servers"][name].get("url").is_some())
                || (url && base["mcp_servers"][name].get("command").is_some())
            {
                // Timeouts and credentials belonged to the old transport.
                // Keep only an explicit enable/disable decision, including
                // in the provenance used to explain the new defaults.
                for doc in std::iter::once(&mut *base).chain(_prior.iter_mut().map(|(_, doc)| doc))
                {
                    if let Some(fields) = doc
                        .get_mut("mcp_servers")
                        .and_then(|v| v.get_mut(name))
                        .and_then(Value::as_object_mut)
                    {
                        fields.retain(|key, _| key == "enabled");
                    }
                }
            }
        }
    }
    deep_merge_json(base, layer.clone());
    Ok(())
}

/// A disabled entry need not re-declare the service. Keep the definition in
/// the raw merge so a higher layer can explicitly opt back in.
fn decode(merged: &Value) -> Result<Config> {
    let mut active = merged.clone();
    // Fill in only the transport when overriding a built-in by name. Don't
    // merge environment credentials here: a later layer can replace its URL.
    #[cfg(feature = "mcp")]
    if active["mcp_servers"].is_object() || active["mcp_servers"].is_null() {
        for builtin in BUILTIN_MCP {
            let server = &mut active["mcp_servers"][builtin.name];
            if server.is_null()
                || (server.is_object()
                    && server.get("command").is_none()
                    && server.get("url").is_none())
            {
                server["url"] = json!(builtin.url);
            }
        }
    }
    for &key in NAMED_ENTRIES {
        if let Some(entries) = active.get_mut(key).and_then(Value::as_object_mut) {
            for (name, entry) in entries.iter() {
                if let Some(flag) = entry.get("enabled") {
                    ensure!(flag.is_boolean(), "{key}.{name}.enabled must be a boolean");
                }
            }
            entries.retain(|_, entry| entry["enabled"] != false);
        }
    }
    // Serde errors may quote a secret value. Locate the invalid top-level
    // field only on failure; never expose the offending input on stderr.
    Config::deserialize(&active).map_err(|_| {
        let key = active
            .as_object()
            .unwrap()
            .iter()
            .find(|(key, value)| {
                serde_json::from_value::<Config>(json!({ (key.as_str()): value })).is_err()
            })
            .map_or("configuration", |(key, _)| key.as_str());
        anyhow::anyhow!("invalid value for {key}")
    })
}

pub(super) const NAMED_ENTRIES: &[&str] = &[
    "quick_models",
    "custom_providers",
    #[cfg(feature = "mcp")]
    "mcp_servers",
];

#[cfg(feature = "mcp")]
struct BuiltinMcp {
    name: &'static str,
    url: &'static str,
    enabled: fn(&Config) -> bool,
    env: &'static str,
    header: &'static str,
    prefix: &'static str,
}

#[cfg(feature = "mcp")]
const BUILTIN_MCP: &[BuiltinMcp] = &[
    BuiltinMcp {
        name: "Exa Web Search",
        url: "https://mcp.exa.ai/mcp",
        enabled: Config::resolve_enable_exa_mcp,
        env: "EXA_API_KEY",
        header: "x-api-key",
        prefix: "",
    },
    BuiltinMcp {
        name: "Context7",
        url: "https://mcp.context7.com/mcp",
        enabled: Config::resolve_enable_context7_mcp,
        env: "CONTEXT7_API_KEY",
        header: "authorization",
        prefix: "Bearer ",
    },
    BuiltinMcp {
        name: "Grep.app",
        url: "https://mcp.grep.app",
        enabled: Config::resolve_enable_grepapp_mcp,
        env: "GREP_APP_API_KEY",
        header: "authorization",
        prefix: "Bearer ",
    },
];

#[cfg(feature = "mcp")]
fn finish_mcp_defaults(cfg: &mut Config, merged: &Value, layers: &mut Vec<(String, Value)>) {
    let mut servers = cfg.mcp_servers.take().unwrap_or_default();
    for builtin in BUILTIN_MCP {
        let name = builtin.name;
        if !(builtin.enabled)(cfg) {
            servers.remove(name);
            continue;
        }
        // An explicitly configured endpoint, even under a built-in name,
        // never receives the built-in service's environment credentials.
        if let Some(McpServerConfig::Url { headers, .. }) = servers.get_mut(name)
            && merged["mcp_servers"][name].get("url").is_none()
            && !headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case(builtin.header))
            && let Ok(secret) = std::env::var(builtin.env)
        {
            headers.insert(builtin.header.into(), format!("{}{secret}", builtin.prefix));
            // Record the source, not a second copy of the key.
            layers.push((
                builtin.env.into(),
                json!({"mcp_servers": { (name): {"headers": { (builtin.header): null }}}}),
            ));
        }
    }
    cfg.mcp_servers = Some(servers);
}

#[cfg(test)]
mod tests;
