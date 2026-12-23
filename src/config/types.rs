use std::collections::HashMap;

use compact_str::CompactString;
use serde::{Deserialize, Serialize};

/// Personal agent routing and unattended grants are global-only settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct AgentConfig {
    pub host: Option<String>,
    /// Explicitly trusted SSH sources for unattended proposal collection.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub collect_from: Vec<String>,
    /// Original MCP server name -> exact read-only tools trusted by the user.
    pub check_tools: HashMap<String, Vec<String>>,
}

/// SSH destinations must come from the user's global config, not a checkout.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct BoardConfig {
    pub remote_enabled: bool,
    pub ssh_hosts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_binary: Option<std::path::PathBuf>,
}

impl BoardConfig {
    pub(crate) fn valid_alias(host: &str) -> bool {
        host.starts_with(|c: char| c.is_ascii_alphanumeric())
            && host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    }

    pub fn hosts(&self) -> impl Iterator<Item = &str> {
        self.ssh_hosts
            .iter()
            .map(String::as_str)
            .filter(|host| self.remote_enabled && Self::valid_alias(host))
    }
}

/// Processing tier requested for the Codex subscription provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ServiceTier {
    Standard,
    Fast,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickModelConfig {
    pub provider: CompactString,
    pub model: CompactString,
    #[serde(default)]
    pub input_token_cost: f64,
    #[serde(default)]
    pub output_token_cost: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_tokens: Option<u64>,
    /// Per-model temperature override (0.0–2.0). Takes precedence over the
    /// global `temperature` setting but is overridden by `--temperature`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "reasoning-effort"
    )]
    pub reasoning_effort: Option<CompactString>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApiStyle {
    Responses,
    Completions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomProviderConfig {
    pub provider_type: CompactString,
    pub base_url: String,
    pub api_key_env: Option<CompactString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub danger_accept_invalid_certs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_style: Option<ApiStyle>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<CompactString>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditSystem {
    #[default]
    #[serde(alias = "similarity")]
    Hashedit,
}

impl std::fmt::Display for EditSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditSystem::Hashedit => write!(f, "hashedit"),
        }
    }
}

impl std::str::FromStr for EditSystem {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "similarity" => Ok(EditSystem::Hashedit),
            "hashedit" => Ok(EditSystem::Hashedit),
            _ => Err(format!("unknown edit system '{}' (valid: hashedit)", s)),
        }
    }
}
