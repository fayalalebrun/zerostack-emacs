//! Offline configuration inspection. Never initialize a provider, load
//! auth.json, or print an unfiltered configuration (including on errors).
use anyhow::Result;
use clap::{ArgMatches, parser::ValueSource};
use serde_json::{Value, json};

use super::load::{Loaded, NAMED_ENTRIES, load_layers};
use crate::cli::Cli;

const BUILTIN: &str = "built-in";
const CLI: &str = "command line";
const REDACTED: &str = "[redacted]";

pub fn print(cli: &Cli, matches: &ArgMatches, sources: bool) -> Result<()> {
    let loaded = load_layers(true)?;
    let output = describe(&loaded, cli, matches, sources)?;
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

/// Start from the typed configuration, not the input files: this excludes
/// unknown/ignored settings and includes built-in servers and serde defaults.
/// Match exact leaves, not values: even an override equal to its default wins.
fn provenance(value: &mut Value, path: &mut String, loaded: &Loaded) {
    if let Value::Object(map) = value
        && !map.is_empty()
    {
        for (key, child) in map {
            let len = path.len();
            path.push('/');
            path.push_str(&key.replace('~', "~0").replace('/', "~1"));
            provenance(child, path, loaded);
            path.truncate(len);
        }
        return;
    }
    let source = loaded
        .layers
        .iter()
        .rev()
        .find(|(_, doc)| doc.pointer(path).is_some());
    *value = match source {
        Some((file, _)) => json!(file),
        None => json!(BUILTIN),
    };
}

pub(super) fn describe(
    loaded: &Loaded,
    cli: &Cli,
    matches: &ArgMatches,
    sources: bool,
) -> Result<Value> {
    let cfg = &loaded.config;
    let mut result = serde_json::to_value(cfg)?;
    // Include implicit host defaults for settings that are otherwise
    // resolved only when constructing a session or running a tool.
    for (key, value) in [
        ("max_agent_turns", json!(cli.resolve_max_agent_turns(cfg))),
        ("max_read_lines", json!(cfg.resolve_max_read_lines())),
        ("max_find_results", json!(cfg.resolve_max_find_results())),
        ("max_grep_results", json!(cfg.resolve_max_grep_results())),
        (
            "max_list_dir_entries",
            json!(cfg.resolve_max_list_dir_entries()),
        ),
        ("no_context_files", json!(cli.resolve_no_context_files(cfg))),
        ("no_tools", json!(cli.resolve_no_tools(cfg))),
        ("shell", json!(cli.resolve_shell(cfg))),
        ("sandbox", json!(cli.resolve_sandbox(cfg))),
        ("sandbox-backend", json!(cli.resolve_sandbox_backend(cfg))),
        #[cfg(feature = "mcp")]
        ("enable-exa-mcp", json!(cfg.resolve_enable_exa_mcp())),
        #[cfg(feature = "mcp")]
        (
            "enable-context7-mcp",
            json!(cfg.resolve_enable_context7_mcp()),
        ),
        #[cfg(feature = "mcp")]
        (
            "enable-grepapp-mcp",
            json!(cfg.resolve_enable_grepapp_mcp()),
        ),
    ] {
        result[key] = value;
    }
    // Enabled switches belong to the overlay, not the runtime service
    // types. Show why an entry disappeared, without reviving its contents.
    for (_, doc) in &loaded.layers {
        for &group in NAMED_ENTRIES {
            if let Some(entries) = doc[group].as_object() {
                for (name, entry) in entries {
                    if let Some(flag) = entry.get("enabled") {
                        result[group][name]["enabled"] = flag.clone();
                    }
                }
            }
        }
        // This vector is omitted when empty by AgentConfig's serializer.
        if let Some(agent) = cfg.agent.as_ref()
            && doc["agent"].get("collect-from").is_some()
        {
            result["agent"]["collect-from"] = json!(agent.collect_from);
        }
    }
    if sources {
        provenance(&mut result, &mut String::new(), loaded);
    } else {
        redact(&mut result);
    }
    let (provider, model) = cli.resolve_provider_model(cfg);
    let arg_source = |key, env| match matches.value_source(key) {
        Some(ValueSource::EnvVariable) => json!(env),
        _ => json!(CLI),
    };
    if !sources {
        result["provider"] = json!(provider);
        result["model"] = json!(model);
    } else if cli.resolve_quick_model(cfg).is_some() {
        result["provider"] = json!(CLI);
        result["model"] = json!(CLI);
    } else {
        if cli.provider.is_some() {
            result["provider"] = arg_source("provider", "ZS_PROVIDER");
        } else if cfg.provider.is_none() {
            result["provider"] = json!(BUILTIN);
        }
        if cli.model.is_some() {
            result["model"] = arg_source("model", "ZS_MODEL");
        } else if cli.provider.is_some() || cfg.model.is_none() {
            let custom = &result["custom_providers"][provider.as_str()]["model"];
            result["model"] = if !custom.is_null() {
                custom.clone()
            } else if let Some((name, _)) = cfg.first_quick_model(&provider) {
                result["quick_models"][name]["model"].clone()
            } else {
                json!(BUILTIN)
            };
        }
    }
    if cli.api_key.is_some() {
        if sources {
            if !result["api_keys"].is_object() {
                result["api_keys"] = json!({});
            }
            result["api_keys"][provider.as_str()] = json!(CLI);
        } else {
            result["api_keys"] = json!(REDACTED);
        }
    }
    let mut set = |key: &str, value: Value| {
        result[key] = if sources { json!(CLI) } else { value };
    };
    for (key, value) in [
        ("max_tokens", json!(cli.max_tokens)),
        ("max_agent_turns", json!(cli.max_agent_turns)),
        (
            "temperature",
            json!(cli.temperature.map(|t| t.clamp(0.0, 2.0))),
        ),
        ("reasoning-effort", json!(cli.reasoning_effort)),
        ("service_tier", json!(cli.service_tier)),
        ("sandbox-backend", json!(cli.sandbox_backend)),
        ("shell", json!(cli.shell)),
        (
            "edit_system",
            json!(
                cli.edit_system
                    .as_deref()
                    .and_then(|v| v.parse::<super::EditSystem>().ok())
            ),
        ),
        #[cfg(feature = "git-worktree")]
        ("wt-base-dir", json!(cli.wt_base_dir)),
    ] {
        if !value.is_null() {
            set(key, value);
        }
    }
    for (key, enabled) in [
        ("no_tools", cli.no_tools),
        ("no_context_files", cli.no_context_files),
        ("sandbox", cli.sandbox),
    ] {
        if enabled {
            set(key, json!(true));
        }
    }
    if cli.dangerously_skip_permissions
        || cli.restrictive
        || cli.guarded
        || cli.read_only
        || cli.accept_all
        || cli.yolo
    {
        let mode = if cli.dangerously_skip_permissions {
            "dangerously-skip-permissions".to_owned()
        } else {
            crate::resolve_mode(cli, cfg).to_string()
        };
        set("default_permission_mode", json!(mode));
        for key in ["yolo", "accept_all", "restrictive"] {
            result.as_object_mut().unwrap().remove(key);
        }
    } else if let Some((key, _)) = [
        ("yolo", cfg.yolo),
        ("accept_all", cfg.accept_all),
        ("restrictive", cfg.restrictive),
    ]
    .into_iter()
    .find(|(_, enabled)| *enabled == Some(true))
    {
        result["default_permission_mode"] = if sources {
            result[key].clone()
        } else {
            json!(crate::resolve_mode(cli, cfg).to_string())
        };
    }
    Ok(result)
}

/// Fields whose contents can be arbitrary credentials are opaque even when
/// their keys don't look sensitive. This also covers headers injected from
/// environment variables and URLs containing passwords, paths or query keys.
fn redact(doc: &mut Value) {
    fn mask(object: &mut Value, keys: &[&str]) {
        for key in keys {
            if let Some(value) = object.get_mut(*key)
                && !value.is_null()
            {
                *value = json!(REDACTED);
            }
        }
    }
    mask(doc, &["api_keys", "extra_body"]);
    for group in ["mcp_servers", "quick_models", "custom_providers"] {
        if let Some(entries) = doc.get_mut(group).and_then(Value::as_object_mut) {
            for entry in entries.values_mut() {
                if let Some(oauth) = entry.get_mut("oauth") {
                    mask(oauth, &["client_id"]);
                }
                mask(
                    entry,
                    &[
                        "headers",
                        "env",
                        "args",
                        "command",
                        "url",
                        "base_url",
                        "extra_body",
                    ],
                );
            }
        }
    }
}
