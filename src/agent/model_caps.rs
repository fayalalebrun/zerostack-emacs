//! Live per-model capabilities from the local Codex model catalog.
//!
//! The Codex backend publishes a model catalog that the Codex CLI caches in
//! `$CODEX_HOME/models_cache.json`. The file carries per-model facts the harness
//! must obey: context window, input modalities, truncation policy, reasoning
//! levels, and auto-compaction limits.
//!
//! Reading it means zerostack does not hardcode windows or capabilities. A model
//! the backend starts serving is usable at its real window without a release,
//! and a modality the model does not accept (audio, images) is refused instead
//! of being sent and rejected upstream.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Deserialize;

use crate::extras::truncate::TruncationPolicy;

/// One supported reasoning effort, as advertised by the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReasoningLevel {
    pub effort: String,
    #[serde(default)]
    pub description: String,
}

/// Per-model truncation policy for model-visible tool output.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TruncationPolicySpec {
    /// `"tokens"` or `"bytes"`. Unknown modes are treated as tokens.
    #[serde(default)]
    pub mode: Option<String>,
    pub limit: u64,
}

/// Capabilities for one model slug.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModelCapabilities {
    pub slug: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_context_window: Option<u64>,
    /// Share of the window the provider actually makes available, as a
    /// percentage. Absent means the full window.
    #[serde(default)]
    pub effective_context_window_percent: Option<f64>,
    #[serde(default)]
    pub input_modalities: Vec<String>,
    #[serde(default)]
    pub truncation_policy: Option<TruncationPolicySpec>,
    #[serde(default)]
    pub supported_reasoning_levels: Vec<ReasoningLevel>,
    #[serde(default)]
    pub default_reasoning_level: Option<String>,
    #[serde(default)]
    pub auto_compact_token_limit: Option<u64>,
    #[serde(default)]
    pub supports_parallel_tool_calls: Option<bool>,
}

impl ModelCapabilities {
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

    pub fn accepts_audio(&self) -> bool {
        self.input_modalities.iter().any(|m| m == "audio")
    }

    pub fn accepts_image(&self) -> bool {
        self.input_modalities.iter().any(|m| m == "image")
    }

    /// Whether the catalog advertises a reasoning effort named `persistent`.
    /// Only such models run the proactivity instructions.
    pub fn supports_persistent(&self) -> bool {
        self.supported_reasoning_levels
            .iter()
            .any(|level| level.effort == "persistent")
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

#[derive(Debug, Default, Deserialize)]
struct CacheFile {
    #[serde(default)]
    models: Vec<ModelCapabilities>,
}

/// The parsed catalog. Empty when the file is absent or malformed.
#[derive(Debug, Default)]
pub struct Catalog {
    models: Vec<ModelCapabilities>,
}

impl Catalog {
    fn from_json(bytes: &[u8]) -> Self {
        match serde_json::from_slice::<CacheFile>(bytes) {
            Ok(file) => Self {
                models: file.models,
            },
            Err(_) => Self::default(),
        }
    }

    fn read(path: &Path) -> Self {
        match std::fs::read(path) {
            Ok(bytes) => Self::from_json(&bytes),
            Err(_) => Self::default(),
        }
    }

    pub fn lookup(&self, slug: &str) -> Option<&ModelCapabilities> {
        self.models.iter().find(|m| m.slug == slug)
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    pub fn len(&self) -> usize {
        self.models.len()
    }
}

/// `$CODEX_HOME/models_cache.json`, else `~/.codex/models_cache.json`.
pub fn catalog_path() -> Option<PathBuf> {
    if let Ok(home) = std::env::var("CODEX_HOME")
        && !home.is_empty()
    {
        let path = PathBuf::from(home).join("models_cache.json");
        if path.is_file() {
            return Some(path);
        }
    }
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty())?;
    let path = PathBuf::from(home).join(".codex").join("models_cache.json");
    path.is_file().then_some(path)
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| match catalog_path() {
        Some(path) => Catalog::read(&path),
        None => Catalog::default(),
    })
}

/// Capabilities for one model slug, when the local catalog lists it.
pub fn lookup(slug: &str) -> Option<&'static ModelCapabilities> {
    catalog().lookup(slug)
}

/// Window the model may fill before compaction, from the live catalog.
pub fn effective_context_window(slug: &str) -> Option<u64> {
    lookup(slug).and_then(ModelCapabilities::effective_window)
}

/// Whether the model accepts audio input, per the catalog. Models missing from
/// the catalog are treated as text-only so no unsupported part is ever sent.
pub fn accepts_audio(slug: &str) -> bool {
    lookup(slug).is_some_and(ModelCapabilities::accepts_audio)
}

/// Whether the model accepts image input, per the catalog.
pub fn accepts_image(slug: &str) -> bool {
    lookup(slug).is_some_and(ModelCapabilities::accepts_image)
}

/// Three-state modality answer: `None` when the catalog says nothing about the
/// model.
///
/// Callers that gate user data must use this instead of [`accepts_audio`]: a
/// model absent from an optional catalog is unknown, not text-only, so dropping
/// the user's attachment on that guess would lose work.
pub fn audio_support(slug: &str) -> Option<bool> {
    lookup(slug).map(ModelCapabilities::accepts_audio)
}

/// Three-state image answer. See [`audio_support`].
pub fn image_support(slug: &str) -> Option<bool> {
    lookup(slug).map(ModelCapabilities::accepts_image)
}

/// Whether `slug` advertises the `persistent` reasoning effort.
pub fn supports_persistent(slug: &str) -> bool {
    lookup(slug).is_some_and(ModelCapabilities::supports_persistent)
}

/// Model-declared truncation policy for tool output.
pub fn truncation_policy(slug: &str) -> Option<TruncationPolicy> {
    lookup(slug).and_then(ModelCapabilities::truncation_policy)
}

/// Auto-compaction threshold published for the model, when present.
pub fn auto_compact_token_limit(slug: &str) -> Option<u64> {
    lookup(slug).and_then(|m| m.auto_compact_token_limit.filter(|limit| *limit > 0))
}

/// The reasoning efforts the catalog advertises for `slug`.
///
/// `None` means the catalog does not describe the model, so the caller must
/// fall back to its baked table rather than assuming the model takes nothing.
pub fn reasoning_efforts(slug: &str) -> Option<&'static [ReasoningLevel]> {
    lookup(slug).map(|model| model.supported_reasoning_levels.as_slice())
}

/// Whether the catalog advertises a reasoning effort named `effort`.
pub fn supports_reasoning_effort(slug: &str, effort: &str) -> bool {
    lookup(slug).is_some_and(|m| {
        m.supported_reasoning_levels
            .iter()
            .any(|level| level.effort == effort)
    })
}

/// Install the catalog's truncation policy for `slug` as the process-wide
/// tool-output ceiling. Call once the model is known, before any tool runs.
pub fn install_model_policy(slug: &str) {
    crate::extras::truncate::set_tool_truncation_policy(truncation_policy(slug));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog_from(json: &str) -> Catalog {
        Catalog::from_json(json.as_bytes())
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
    fn effective_window_applies_percentage_and_cap() {
        let catalog = catalog_from(SAMPLE);
        let model = catalog.lookup("gpt-audio").unwrap();
        // 200_000 * 95% = 190_000, below the 400_000 hard maximum.
        assert_eq!(model.effective_window(), Some(190_000));
    }

    #[test]
    fn window_cap_lowers_an_oversized_scaled_window() {
        let catalog = catalog_from(
            r#"{"models":[{"slug":"m","context_window":500000,"max_context_window":300000}]}"#,
        );
        assert_eq!(
            catalog.lookup("m").unwrap().effective_window(),
            Some(300_000)
        );
    }

    #[test]
    fn modalities_and_persistent_follow_the_catalog() {
        let catalog = catalog_from(SAMPLE);
        let audio = catalog.lookup("gpt-audio").unwrap();
        assert!(audio.accepts_audio());
        assert!(audio.accepts_image());
        assert!(audio.supports_persistent());
        let text = catalog.lookup("gpt-text").unwrap();
        assert!(!text.accepts_audio());
        assert!(!text.accepts_image());
        assert!(!text.supports_persistent());
        assert_eq!(text.effective_window(), Some(128_000));
    }

    #[test]
    fn truncation_policy_uses_mode_and_rejects_zero() {
        let catalog = catalog_from(SAMPLE);
        assert_eq!(
            catalog.lookup("gpt-audio").unwrap().truncation_policy(),
            Some(TruncationPolicy::Tokens(10_000))
        );
        let zero = catalog_from(
            r#"{"models":[{"slug":"m","truncation_policy":{"mode":"tokens","limit":0}}]}"#,
        );
        assert_eq!(zero.lookup("m").unwrap().truncation_policy(), None);
        let bytes = catalog_from(
            r#"{"models":[{"slug":"m","truncation_policy":{"mode":"bytes","limit":4096}}]}"#,
        );
        assert_eq!(
            bytes.lookup("m").unwrap().truncation_policy(),
            Some(TruncationPolicy::Bytes(4096))
        );
    }

    #[test]
    fn malformed_catalog_reads_as_empty_not_a_panic() {
        let catalog = catalog_from("{\"models\": \"not-a-list\"}");
        assert!(catalog.is_empty());
        assert!(catalog.lookup("anything").is_none());
    }

    #[test]
    fn missing_models_field_is_empty() {
        let catalog = catalog_from(r#"{"client_version":"1"}"#);
        assert_eq!(catalog.len(), 0);
    }
}
