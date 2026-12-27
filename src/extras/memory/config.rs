//! The shared Hindsight coding-agent configuration.
//!
//! Memory settings live in one file shared by every coding agent on the
//! machine: `~/.hindsight/coding-agent.json`, or the path `HINDSIGHT_CONFIG`
//! names. `HINDSIGHT_*` environment variables are a fallback for containers
//! and CI; the file wins wherever it sets a value. Layers, later wins per
//! field:
//!
//! 1. built-in defaults
//! 2. environment variables
//! 3. the file's top level
//! 4. its `harnesses.zerostack` section
//! 5. its `paths.<prefix>` section, after the working directory is known
//! 6. its `banks.<bank id>` section, after the bank is resolved
//!
//! There is deliberately no project-local configuration: a repository must
//! not be able to steer memory by carrying a file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

pub const CLOUD_URL: &str = "https://api.hindsight.ai";
pub const DEFAULT_DAEMON_PORT: u16 = 9077;
/// The harness name this client reports in tags, metadata and templates.
pub const HARNESS: &str = "zerostack";
/// Default dynamic bank template. Harness-neutral on purpose: every coding
/// agent on a repository shares one bank.
pub const DEFAULT_BANK_TEMPLATE: &str = "coding-agent::{gitProject}";

const DEFAULT_REFLECT_TIMEOUT_MS: u64 = 15_000;
const DEFAULT_INJECT_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_REFLECT_BUDGET: &str = "low";
const TAG_MATCH_MODES: &[&str] = &["any", "all", "any_strict", "all_strict", "exact"];
const REFLECT_BUDGETS: &[&str] = &["low", "mid", "high"];

/// What the automatic injection does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutoInject {
    /// One synthesized `reflect` answer on the first prompt, then nothing.
    #[default]
    Reflect,
    /// Raw `recall` results; repeat every `autoInjectEveryTurns` turns when set.
    Recall,
    /// No automatic injection.
    None,
}

/// Settings resolved for one working directory and bank.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub api_url: String,
    pub api_token: Option<String>,
    pub api_headers: BTreeMap<String, String>,
    pub disabled: bool,
    pub auto_inject: AutoInject,
    pub auto_inject_every_turns: u32,
    pub reflect_timeout_ms: u64,
    pub inject_timeout_ms: u64,
    pub reflect_budget: String,
    pub recall_options: Map<String, Value>,
    pub recall_tags: Vec<String>,
    pub recall_tags_match: String,
    pub retain_sessions: bool,
    pub sessions_api: bool,
    pub retain_tags: Vec<String>,
    pub retain_context: Option<String>,
    pub bank_id: Option<String>,
    pub dynamic_bank_id: Option<bool>,
    pub bank_id_template: Option<String>,
    pub map_path_to_bank: BTreeMap<String, String>,
    pub resolve_worktrees: bool,
    pub opt_in_only: bool,
    pub opt_in_paths: Vec<String>,
    pub require_git_repo: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            api_url: CLOUD_URL.to_string(),
            api_token: None,
            api_headers: BTreeMap::new(),
            disabled: false,
            auto_inject: AutoInject::Reflect,
            auto_inject_every_turns: 0,
            reflect_timeout_ms: DEFAULT_REFLECT_TIMEOUT_MS,
            inject_timeout_ms: DEFAULT_INJECT_TIMEOUT_MS,
            reflect_budget: DEFAULT_REFLECT_BUDGET.to_string(),
            recall_options: default_recall_options(),
            recall_tags: Vec::new(),
            recall_tags_match: "any".to_string(),
            retain_sessions: true,
            sessions_api: true,
            retain_tags: Vec::new(),
            retain_context: None,
            bank_id: None,
            dynamic_bank_id: None,
            bank_id_template: None,
            map_path_to_bank: BTreeMap::new(),
            resolve_worktrees: true,
            opt_in_only: false,
            opt_in_paths: Vec::new(),
            require_git_repo: false,
        }
    }
}

pub fn default_recall_options() -> Map<String, Value> {
    let mut options = Map::new();
    options.insert("types".into(), json!(["observation"]));
    options.insert("budget".into(), json!("low"));
    options.insert("max_tokens".into(), json!(2000));
    options.insert("include".into(), json!({"entities": null}));
    options
}

/// Fields the environment may supply as scalars, mapped to their config key.
/// List settings take a comma-separated value; map settings are file-only.
const ENV_SCALARS: &[(&str, &str, Scalar)] = &[
    ("HINDSIGHT_API_URL", "apiUrl", Scalar::Str),
    ("HINDSIGHT_API_TOKEN", "apiToken", Scalar::Str),
    ("HINDSIGHT_API_TOKEN_ENV", "apiTokenEnv", Scalar::Str),
    ("HINDSIGHT_SERVER_MODE", "serverMode", Scalar::Str),
    ("HINDSIGHT_API_PORT", "apiPort", Scalar::Int),
    ("HINDSIGHT_DISABLED", "disabled", Scalar::Bool),
    ("HINDSIGHT_BANK_ID", "bankId", Scalar::Str),
    ("HINDSIGHT_DYNAMIC_BANK_ID", "dynamicBankId", Scalar::Bool),
    ("HINDSIGHT_BANK_ID_TEMPLATE", "bankIdTemplate", Scalar::Str),
    (
        "HINDSIGHT_RESOLVE_WORKTREES",
        "resolveWorktrees",
        Scalar::Bool,
    ),
    ("HINDSIGHT_OPT_IN_ONLY", "optInOnly", Scalar::Bool),
    ("HINDSIGHT_OPT_IN_PATHS", "optInPaths", Scalar::List),
    ("HINDSIGHT_REQUIRE_GIT_REPO", "requireGitRepo", Scalar::Bool),
    ("HINDSIGHT_RETAIN_SESSIONS", "retainSessions", Scalar::Bool),
    ("HINDSIGHT_SESSIONS_API", "sessionsApi", Scalar::Bool),
    ("HINDSIGHT_AUTO_INJECT", "autoInject", Scalar::Str),
    ("HINDSIGHT_AUTO_REFLECT", "autoReflect", Scalar::Bool),
    (
        "HINDSIGHT_AUTO_INJECT_EVERY_TURNS",
        "autoInjectEveryTurns",
        Scalar::Int,
    ),
    (
        "HINDSIGHT_INJECT_TIMEOUT_MS",
        "injectTimeoutMs",
        Scalar::Int,
    ),
    (
        "HINDSIGHT_REFLECT_TIMEOUT_MS",
        "reflectTimeoutMs",
        Scalar::Int,
    ),
    ("HINDSIGHT_REFLECT_BUDGET", "reflectBudget", Scalar::Str),
    ("HINDSIGHT_RETAIN_TAGS", "retainTags", Scalar::List),
    ("HINDSIGHT_RECALL_TAGS", "recallTags", Scalar::List),
    (
        "HINDSIGHT_RECALL_TAGS_MATCH",
        "recallTagsMatch",
        Scalar::Str,
    ),
    ("HINDSIGHT_RETAIN_CONTEXT", "retainContext", Scalar::Str),
];

#[derive(Clone, Copy)]
enum Scalar {
    Str,
    Bool,
    Int,
    List,
}

/// What the shared config file holds.
pub(crate) enum Document {
    /// No file at the default location (and none named by `HINDSIGHT_CONFIG`).
    Missing,
    /// A file exists but cannot be used; the string explains why.
    Invalid(String),
    Parsed(Value),
}

/// Read the shared coding-agent config.
pub(crate) fn load_document(env: &dyn Fn(&str) -> Option<String>) -> Document {
    let (path, explicit) = match env("HINDSIGHT_CONFIG") {
        Some(path) if !path.trim().is_empty() => (PathBuf::from(path), true),
        _ => (
            home_dir(env).join(".hindsight").join("coding-agent.json"),
            false,
        ),
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) if value.is_object() => Document::Parsed(value),
            Ok(_) => Document::Invalid(format!("{} is not a JSON object", path.display())),
            Err(error) => {
                Document::Invalid(format!("{} is not valid JSON: {error}", path.display()))
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if explicit {
                // HINDSIGHT_CONFIG names a file that is not there: that is a
                // misconfiguration, not an installation without memory.
                Document::Invalid(format!(
                    "{} does not exist (HINDSIGHT_CONFIG)",
                    path.display()
                ))
            } else {
                Document::Missing
            }
        }
        Err(error) => Document::Invalid(format!("cannot read {}: {error}", path.display())),
    }
}

/// Whether any `HINDSIGHT_*` environment setting configures memory at all,
/// so an env-only setup is still treated as configured (a missing file with no
/// environment settings means the feature was never set up).
pub(crate) fn env_configured(env: &dyn Fn(&str) -> Option<String>) -> bool {
    ENV_SCALARS
        .iter()
        .any(|(name, _, _)| env(name).is_some_and(|value| !value.trim().is_empty()))
}

pub(crate) fn home_dir(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    env("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// The environment layer: one config key per `HINDSIGHT_*` scalar.
fn env_layer(env: &dyn Fn(&str) -> Option<String>) -> Value {
    let mut layer = Map::new();
    for (name, key, kind) in ENV_SCALARS {
        let Some(raw) = env(name) else { continue };
        let value = match kind {
            Scalar::Str => (!raw.trim().is_empty()).then(|| json!(raw)),
            Scalar::Bool => parse_bool(&raw).map(|value| json!(value)),
            Scalar::Int => raw.trim().parse::<u64>().ok().map(|value| json!(value)),
            Scalar::List => {
                let items: Vec<String> = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_string)
                    .collect();
                (!items.is_empty()).then(|| json!(items))
            }
        };
        if let Some(value) = value {
            layer.insert((*key).to_string(), value);
        }
    }
    Value::Object(layer)
}

pub(crate) fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Shallow merge: every field of `overlay` replaces the one in `base`.
pub(crate) fn merge(base: &mut Value, overlay: &Value) {
    let (Some(base), Some(overlay)) = (base.as_object_mut(), overlay.as_object()) else {
        return;
    };
    for (key, value) in overlay {
        base.insert(key.clone(), value.clone());
    }
}

/// Merge one layer and resolve its `apiTokenEnv` over a token inherited from
/// a less specific layer, as the shared config does: a layer naming its own
/// token variable overrides the inherited token when that variable is set.
pub(crate) fn merge_layer(base: &mut Value, layer: &Value, env: &dyn Fn(&str) -> Option<String>) {
    let names_token = layer
        .get("apiToken")
        .and_then(Value::as_str)
        .is_some_and(|token| !token.trim().is_empty());
    merge(base, layer);
    if names_token {
        return;
    }
    if let Some(name) = layer.get("apiTokenEnv").and_then(Value::as_str)
        && let Some(token) = env(name)
            .map(|token| token.trim().to_string())
            .filter(|token| !token.is_empty())
        && let Some(object) = base.as_object_mut()
    {
        object.insert("apiToken".to_string(), json!(token));
    }
}

/// A `harnesses.<name>` section: any setting except the nested layers.
fn harness_fields(section: &Value) -> Value {
    strip_nested(section, &["harnesses", "paths", "banks"])
}

/// A `paths` or `banks` override: nested layers and the fields that decide the
/// bank or approval are dropped, since the overrides run too late to change them.
fn override_fields(section: &Value) -> Value {
    strip_nested(
        section,
        &[
            "harnesses",
            "paths",
            "banks",
            "bank",
            "mapPathToBank",
            "bankId",
            "bankIdTemplate",
            "dynamicBankId",
            "resolveWorktrees",
            "optInOnly",
            "optInPaths",
            "requireGitRepo",
        ],
    )
}

fn strip_nested(section: &Value, excluded: &[&str]) -> Value {
    let Some(object) = section.as_object() else {
        return Value::Object(Map::new());
    };
    Value::Object(
        object
            .iter()
            .filter(|(key, _)| !excluded.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )
}

/// Environment + file top level + `harnesses.zerostack`.
pub(crate) fn base_value(doc: &Value, env: &dyn Fn(&str) -> Option<String>) -> Value {
    let mut value = Value::Object(Map::new());
    merge_layer(&mut value, &env_layer(env), env);
    if let Some(top) = doc.as_object() {
        let mut top = top.clone();
        for key in ["harnesses", "paths", "banks"] {
            top.remove(key);
        }
        merge_layer(&mut value, &Value::Object(top), env);
    }
    if let Some(harness) = doc
        .get("harnesses")
        .and_then(|harnesses| harnesses.get(HARNESS))
    {
        merge_layer(&mut value, &harness_fields(harness), env);
    }
    value
}

/// The `paths.<prefix>` section that applies to `cwd` (longest prefix wins).
pub(crate) fn path_section(doc: &Value, directories: &[PathBuf], home: &Path) -> Option<Value> {
    let paths = doc.get("paths")?.as_object()?;
    let mut best: Option<(usize, Value)> = None;
    for (configured, section) in paths {
        let dir = configured_dir(configured, home);
        if directories.iter().any(|cwd| is_within(cwd, &dir)) {
            let len = dir.as_os_str().len();
            if best.as_ref().is_none_or(|(best_len, _)| len > *best_len) {
                best = Some((len, override_fields(section)));
            }
        }
    }
    best.map(|(_, section)| section)
}

/// The `banks.<bank id>` section, if the document names one.
pub(crate) fn bank_section(doc: &Value, bank: &str) -> Option<Value> {
    doc.get("banks")
        .and_then(|banks| banks.get(bank))
        .map(override_fields)
}

/// Expand a configured directory (`~` and `~/...`) and normalize it without
/// resolving symlinks.
pub(crate) fn configured_dir(configured: &str, home: &Path) -> PathBuf {
    let expanded = if configured == "~" {
        home.to_path_buf()
    } else if let Some(rest) = configured.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(configured)
    };
    normalize(&expanded)
}

/// Lexical normalization: collapse `.` and `..` without touching the disk.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `directory` is `configured` or lives under it.
pub(crate) fn is_within(directory: &Path, configured: &Path) -> bool {
    directory == configured || directory.starts_with(configured)
}

fn string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn boolean(value: &Value, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool)
}

fn integer(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn string_map(value: &Value, key: &str) -> BTreeMap<String, String> {
    value
        .get(key)
        .and_then(Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn string_list(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Parse a fully merged layer into settings.
pub(crate) fn parse(value: &Value) -> Settings {
    let defaults = Settings::default();
    let server_mode = string(value, "serverMode").unwrap_or_else(|| "cloud".to_string());
    let api_port = integer(value, "apiPort")
        .and_then(|port| u16::try_from(port).ok())
        .unwrap_or(DEFAULT_DAEMON_PORT);
    let api_url = if server_mode == "daemon" {
        format!("http://127.0.0.1:{api_port}")
    } else {
        string(value, "apiUrl").unwrap_or_else(|| CLOUD_URL.to_string())
    };
    let api_url = api_url.trim_end_matches('/').to_string();

    let api_token = string(value, "apiToken");

    let auto_inject = match value.get("autoInject").and_then(Value::as_str) {
        Some("reflect") => AutoInject::Reflect,
        Some("recall") | Some("pages") => AutoInject::Recall,
        Some("none") => AutoInject::None,
        // The live-session mode needs a tool hook this client does not have;
        // like the plugin on a host without one, it falls back to reflect.
        Some("thoughts") => AutoInject::Reflect,
        Some(_) => AutoInject::Reflect,
        None => match boolean(value, "autoReflect") {
            Some(false) => AutoInject::None,
            _ => AutoInject::Reflect,
        },
    };

    let reflect_budget = string(value, "reflectBudget")
        .filter(|budget| REFLECT_BUDGETS.contains(&budget.as_str()))
        .unwrap_or_else(|| DEFAULT_REFLECT_BUDGET.to_string());
    let recall_tags_match = string(value, "recallTagsMatch")
        .filter(|mode| TAG_MATCH_MODES.contains(&mode.as_str()))
        .unwrap_or_else(|| "any".to_string());

    let recall_options = value
        .get("recallOptions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(default_recall_options);

    Settings {
        api_url,
        api_token,
        api_headers: string_map(value, "apiHeaders"),
        disabled: boolean(value, "disabled").unwrap_or(defaults.disabled),
        auto_inject,
        auto_inject_every_turns: integer(value, "autoInjectEveryTurns")
            .map(|turns| turns.min(u32::MAX as u64) as u32)
            .unwrap_or(defaults.auto_inject_every_turns),
        reflect_timeout_ms: integer(value, "reflectTimeoutMs")
            .filter(|ms| *ms > 0)
            .unwrap_or(defaults.reflect_timeout_ms),
        inject_timeout_ms: integer(value, "injectTimeoutMs")
            .filter(|ms| *ms > 0)
            .unwrap_or(defaults.inject_timeout_ms),
        reflect_budget,
        recall_options,
        recall_tags: string_list(value, "recallTags"),
        recall_tags_match,
        retain_sessions: boolean(value, "retainSessions").unwrap_or(defaults.retain_sessions),
        sessions_api: boolean(value, "sessionsApi").unwrap_or(defaults.sessions_api),
        retain_tags: string_list(value, "retainTags"),
        retain_context: string(value, "retainContext"),
        bank_id: string(value, "bankId"),
        dynamic_bank_id: boolean(value, "dynamicBankId"),
        bank_id_template: string(value, "bankIdTemplate"),
        map_path_to_bank: string_map(value, "mapPathToBank"),
        resolve_worktrees: boolean(value, "resolveWorktrees").unwrap_or(defaults.resolve_worktrees),
        opt_in_only: boolean(value, "optInOnly").unwrap_or(defaults.opt_in_only),
        opt_in_paths: string_list(value, "optInPaths"),
        require_git_repo: boolean(value, "requireGitRepo").unwrap_or(defaults.require_git_repo),
    }
}
