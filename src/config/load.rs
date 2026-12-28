use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use compact_str::CompactString;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{Config, QuickModelConfig};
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
        compact_enabled: Some(true),
        max_text_file_size: Some(1_048_576),
        default_permission_mode: Some("standard".to_string()),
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

/// Unknown keys already reported in this process. One command can load the same
/// config several times, and the board snapshot reads only stdout, so a stale
/// key should not fill the diagnostics with copies of itself.
static REPORTED_UNKNOWN: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<(String, String)>>,
> = std::sync::LazyLock::new(Default::default);

/// Report SOURCE's unknown key KEY, unless this process already did.
pub(crate) fn report_unknown_key(source: &str, key: &str) -> bool {
    let mut reported = REPORTED_UNKNOWN.lock().unwrap_or_else(|e| e.into_inner());
    reported.insert((source.to_string(), key.to_string()))
}

/// What replaces a key a newer zerostack no longer reads.
fn removed_key_hint(key: &str) -> Option<&'static str> {
    match key {
        "accept_all" => Some("set default_permission_mode = \"standard\""),
        "restrictive" => Some("set default_permission_mode = \"restrictive\""),
        "edit_system" => Some("hashedit is the only edit system"),
        "deny_repeated_reads" => Some("repeated reads are always permitted"),
        "subagent_max_read_lines"
        | "subagent_max_grep_results"
        | "subagent_max_find_results"
        | "subagent_max_list_dir_entries" => Some("subagents use the main tool limits"),
        "enable-exa-mcp" | "enable-context7-mcp" | "enable-grepapp-mcp" => {
            Some("add the server under mcp_servers")
        }
        _ => None,
    }
}

fn warn_unknown_keys(source: &str, file: &serde_json::Value, cfg: &Config) {
    for key in unknown_keys(file, cfg) {
        if !report_unknown_key(source, &key) {
            continue;
        }
        match removed_key_hint(&key) {
            Some(hint) => {
                eprintln!("warning: {source}: config key '{key}' was removed ({hint})")
            }
            None => eprintln!(
                "warning: {source}: unknown config key '{key}' (typo, or requires a cargo feature not compiled in)"
            ),
        }
    }
}

fn filter_project(local_json: &mut Value) {
    // Opening the board can upload a local executable. Never let a checkout
    // enable that, redirect it, or select a local file for upload.
    if let Some(fields) = local_json.as_object_mut() {
        // The summarizer receives private conversation history.
        fields.remove("compaction");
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

#[cfg(test)]
mod tests;
