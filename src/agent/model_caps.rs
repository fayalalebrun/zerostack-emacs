//! Model metadata stored with each discovery entry.
use serde::Deserialize;

use crate::extras::truncate::TruncationPolicy;

/// One supported reasoning effort, as advertised by the models.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct ReasoningLevel {
    pub effort: String,
    #[serde(default)]
    pub description: String,
}

/// Per-model truncation policy for model-visible tool output.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct TruncationPolicySpec {
    /// `"tokens"` or `"bytes"`. Unknown modes are treated as tokens.
    #[serde(default)]
    pub mode: Option<String>,
    pub limit: u64,
}

/// Only retain the model messages used by Zerostack, not the full provider prompt.
#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct ModelMessages {
    pub persistent_instructions: Option<String>,
    pub persistent_turn_budget: Option<crate::agent::persistent::TurnBudget>,
    pub multi_agent: Option<MultiAgentMessages>,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub struct MultiAgentMessages {
    pub mode: Option<MultiAgentMode>,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub struct MultiAgentMode {
    pub hint_text: Option<String>,
    pub proactive: Option<String>,
}

/// Capabilities for one model slug.
#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct ModelCapabilities {
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_context_window: Option<u64>,
    /// Share of the window the provider actually makes available, as a
    /// percentage. Absent means the full window.
    #[serde(default)]
    pub effective_context_window_percent: Option<f64>,
    #[serde(default)]
    pub input_modalities: Option<Vec<String>>,
    #[serde(default)]
    pub truncation_policy: Option<TruncationPolicySpec>,
    #[serde(default)]
    pub supported_reasoning_levels: Option<Vec<ReasoningLevel>>,
    #[serde(default)]
    pub default_reasoning_level: Option<String>,
    pub multi_agent_reasoning_effort: Option<String>,
    pub model_messages: Option<ModelMessages>,
    #[serde(default)]
    pub auto_compact_token_limit: Option<u64>,
    #[serde(default)]
    pub supports_parallel_tool_calls: Option<bool>,
}

impl ModelCapabilities {
    /// Match Codex ModelInfo::resolve_reasoning_effort for the ultra preset.
    pub fn ultra_effort(&self) -> String {
        let levels = self.efforts().unwrap_or_default();
        self.multi_agent_reasoning_effort
            .as_ref()
            .filter(|level| level.as_str() != "ultra" && levels.contains(level))
            .or_else(|| levels.iter().find(|level| *level == "max"))
            .or_else(|| levels.iter().rev().find(|level| *level != "ultra"))
            .cloned()
            .unwrap_or_else(|| "medium".into())
    }

    pub fn persistent_section(&self) -> Option<String> {
        match self
            .model_messages
            .as_ref()
            .and_then(|m| m.persistent_instructions.as_deref())
        {
            Some("") => None,
            Some(text) => Some(format!("<persistent_mode>\n{text}\n</persistent_mode>")),
            None if self
                .model_messages
                .as_ref()
                .is_some_and(|m| m.persistent_turn_budget.is_some()) =>
            {
                None
            }
            None => crate::agent::persistent::section(),
        }
    }

    pub fn proactive_hint(&self) -> &str {
        self.model_messages.as_ref().and_then(|m| m.multi_agent.as_ref())
            .and_then(|m| m.mode.as_ref())
            .and_then(|mode| mode.hint_text.as_deref().or(mode.proactive.as_deref()))
            .unwrap_or("Use the task tool to delegate independent work when that improves results. Respect user limits on delegation. Verify each result before you use it.")
    }

    /// Window the model may fill before compaction must act, after applying the
    /// provider's effective-window percentage and the hard maximum.
    pub fn effective_window(&self) -> Option<u64> {
        let window = self.context_window?;
        let scaled = match self.effective_context_window_percent {
            Some(pct) if pct > 0.0 && pct < 100.0 => (window as f64 * pct / 100.0) as u64,
            _ => window,
        };
        Some(match self.max_context_window {
            Some(max) if max > 0 => scaled.min(max),
            _ => scaled,
        })
    }

    pub fn accepts(&self, modality: &str) -> Option<bool> {
        self.input_modalities
            .as_ref()
            .map(|list| list.iter().any(|m| m == modality))
    }

    pub fn efforts(&self) -> Option<Vec<String>> {
        self.supported_reasoning_levels.as_ref().map(|levels| {
            levels
                .iter()
                .filter_map(|level| crate::provider::effort_for_request(&level.effort))
                .collect()
        })
    }

    pub fn truncation_policy(&self) -> Option<TruncationPolicy> {
        let spec = self.truncation_policy.as_ref()?;
        if spec.limit == 0 {
            return None;
        }
        Some(match spec.mode.as_deref() {
            Some("bytes") => TruncationPolicy::Bytes(spec.limit as usize),
            _ => TruncationPolicy::Tokens(spec.limit),
        })
    }
}

pub fn install_model_policy(provider: &str, model: &str) {
    let policy = crate::model_discovery::capabilities(provider, model)
        .and_then(|caps| caps.truncation_policy());
    crate::extras::truncate::set_tool_truncation_policy(policy);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discovered(json: &str) -> std::collections::HashMap<String, ModelCapabilities> {
        crate::provider::parse_codex_models(json)
            .unwrap()
            .into_iter()
            .map(|m| (m.id, m.capabilities.unwrap()))
            .collect()
    }

    const SAMPLE: &str = r#"{
        "client_version": "1.2.3",
        "models": [
            {
                "slug": "gpt-audio",
                "context_window": 200000,
                "max_context_window": 400000,
                "effective_context_window_percent": 95,
                "input_modalities": ["text", "image", "audio"],
                "truncation_policy": {"mode": "tokens", "limit": 10000},
                "supported_reasoning_levels": [
                    {"effort": "low", "description": "Fast"},
                    {"effort": "persistent", "description": "Keep working"}
                ]
            },
            {
                "slug": "gpt-text",
                "context_window": 128000,
                "input_modalities": ["text"]
            }
        ]
    }"#;

    #[test]
    fn ultra_uses_only_supported_preferences_then_codex_fallbacks() {
        for (preferred, available, expected) in [
            ("high", vec!["high", "max", "ultra"], "high"),
            ("missing", vec!["max", "high", "ultra"], "max"),
            ("ultra", vec!["low", "high", "ultra"], "high"),
            ("missing", vec!["ultra"], "medium"),
        ] {
            let caps = ModelCapabilities {
                multi_agent_reasoning_effort: Some(preferred.into()),
                supported_reasoning_levels: Some(
                    available
                        .into_iter()
                        .map(|name| ReasoningLevel {
                            effort: name.into(),
                            description: String::new(),
                        })
                        .collect(),
                ),
                ..Default::default()
            };
            assert_eq!(caps.ultra_effort(), expected);
        }
    }

    #[test]
    fn empty_persistent_instructions_suppress_the_section() {
        let caps: ModelCapabilities =
            serde_json::from_str(r#"{"model_messages":{"persistent_instructions":""}}"#).unwrap();
        assert_eq!(caps.persistent_section(), None);
    }

    #[test]
    fn effective_window_applies_percentage_and_cap() {
        let models = discovered(SAMPLE);
        let model = models.get("gpt-audio").unwrap();
        // 200_000 * 95% = 190_000, below the 400_000 hard maximum.
        assert_eq!(model.effective_window(), Some(190_000));
    }

    #[test]
    fn window_cap_lowers_an_oversized_scaled_window() {
        let models = discovered(
            r#"{"models":[{"slug":"m","context_window":500000,"max_context_window":300000}]}"#,
        );
        assert_eq!(models.get("m").unwrap().effective_window(), Some(300_000));
    }

    #[test]
    fn modalities_and_persistent_follow_the_models() {
        let models = discovered(SAMPLE);
        let audio = models.get("gpt-audio").unwrap();
        assert_eq!(audio.accepts("audio"), Some(true));
        assert_eq!(audio.accepts("image"), Some(true));
        assert_eq!(audio.efforts().unwrap(), ["low", "persistent"]);
        let text = models.get("gpt-text").unwrap();
        assert_eq!(text.accepts("audio"), Some(false));
        assert_eq!(text.accepts("image"), Some(false));
        assert_eq!(text.efforts(), None);
        assert_eq!(text.effective_window(), Some(128_000));
    }

    #[test]
    fn truncation_policy_uses_mode_and_rejects_zero() {
        let models = discovered(SAMPLE);
        assert_eq!(
            models.get("gpt-audio").unwrap().truncation_policy(),
            Some(TruncationPolicy::Tokens(10_000))
        );
        let zero = discovered(
            r#"{"models":[{"slug":"m","truncation_policy":{"mode":"tokens","limit":0}}]}"#,
        );
        assert_eq!(zero.get("m").unwrap().truncation_policy(), None);
        let bytes = discovered(
            r#"{"models":[{"slug":"m","truncation_policy":{"mode":"bytes","limit":4096}}]}"#,
        );
        assert_eq!(
            bytes.get("m").unwrap().truncation_policy(),
            Some(TruncationPolicy::Bytes(4096))
        );
    }
}
