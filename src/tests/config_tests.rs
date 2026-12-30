use crate::config::Config;
use crate::config::types::CustomProviderConfig;
use compact_str::CompactString;
use std::collections::HashMap;

fn custom_provider(provider_type: &str) -> CustomProviderConfig {
    CustomProviderConfig {
        provider_type: CompactString::new(provider_type),
        base_url: "https://gateway.example.com".to_string(),
        api_key_env: None,
        danger_accept_invalid_certs: None,
        api_style: None,
        headers: HashMap::new(),
        timeout_secs: None,
        model: None,
    }
}

#[test]
fn legacy_prompt_configuration_is_ignored_without_affecting_security() {
    let json = r#"{
        "default_prompt": "ask",
        "auto-update-prompts": true,
        "chain": { "plan-to-code": true },
        "default_permission_mode": "readonly"
    }"#;
    let toml = r#"
        default_prompt = "ask"
        auto-update-prompts = true
        default_permission_mode = "readonly"
        [chain]
        plan-to-code = true
    "#;
    for cfg in [
        serde_json::from_str::<Config>(json).unwrap(),
        toml::from_str::<Config>(toml).unwrap(),
    ] {
        assert_eq!(cfg.default_permission_mode.as_deref(), Some("readonly"));
        let serialized = serde_json::to_value(&cfg).unwrap();
        for removed in ["default_prompt", "auto-update-prompts", "chain"] {
            assert!(serialized.get(removed).is_none());
        }
    }
}

#[test]
fn cli_rejects_prompt_modes_and_preserves_security_flags() {
    use clap::Parser;
    assert!(crate::cli::Cli::try_parse_from(["zerostack", "--load-prompt", "code"]).is_err());
    let cli = crate::cli::Cli::try_parse_from(["zerostack", "--read-only"]).unwrap();
    assert!(cli.read_only);
}

#[test]
fn cli_mode_flag_wins_over_the_yolo_config_key() {
    use crate::permission::SecurityMode;
    use clap::Parser;
    let plain = crate::cli::Cli::try_parse_from(["zerostack"]).unwrap();
    let read_only = crate::cli::Cli::try_parse_from(["zerostack", "--read-only"]).unwrap();
    let yolo = Config {
        yolo: Some(true),
        default_permission_mode: Some("guarded".to_string()),
        ..Default::default()
    };
    assert_eq!(crate::resolve_mode(&plain, &yolo), SecurityMode::Yolo);
    assert_eq!(
        crate::resolve_mode(&read_only, &yolo),
        SecurityMode::ReadOnly
    );
    let not_yolo = Config {
        yolo: Some(false),
        default_permission_mode: Some("guarded".to_string()),
        ..Default::default()
    };
    assert_eq!(
        crate::resolve_mode(&plain, &not_yolo),
        SecurityMode::Guarded
    );
}

#[test]
fn is_anthropic_native_builtin_providers() {
    let cfg = Config::default();
    assert!(cfg.is_anthropic_native("anthropic"));
    assert!(cfg.is_anthropic_native("Anthropic")); // case-insensitive
    for p in ["openai", "gemini", "google", "openrouter", "ollama"] {
        assert!(!cfg.is_anthropic_native(p), "{p} is not anthropic-native");
    }
}

#[test]
fn is_anthropic_native_resolves_custom_provider_type() {
    // A custom gateway named anything but routing through the Anthropic-native
    // protocol must be treated as anthropic-native (so cache fields are added),
    // while an OpenAI-style gateway must not.
    let mut providers = HashMap::new();
    providers.insert("my-claude-proxy".to_string(), custom_provider("anthropic"));
    providers.insert("my-oai-gateway".to_string(), custom_provider("openai"));
    let cfg = Config {
        custom_providers: Some(providers),
        ..Config::default()
    };
    assert!(cfg.is_anthropic_native("my-claude-proxy"));
    assert!(!cfg.is_anthropic_native("my-oai-gateway"));
    // Unknown name with no custom entry falls back to the literal kind.
    assert!(!cfg.is_anthropic_native("totally-unknown"));
}

#[test]
fn mid_turn_threshold_defaults_to_eighty_percent() {
    let cfg = Config::default();
    assert_eq!(cfg.resolve_mid_turn_compact_threshold(), Some(0.80));
}

#[test]
fn mid_turn_threshold_valid_value_passes_through() {
    let cfg = Config {
        mid_turn_compact_threshold: Some(0.80),
        ..Config::default()
    };
    assert_eq!(cfg.resolve_mid_turn_compact_threshold(), Some(0.80));
}

#[test]
fn mid_turn_threshold_upper_bound_inclusive() {
    let cfg = Config {
        mid_turn_compact_threshold: Some(1.0),
        ..Config::default()
    };
    assert_eq!(cfg.resolve_mid_turn_compact_threshold(), Some(1.0));
}

#[test]
fn mid_turn_threshold_out_of_range_treated_as_unset() {
    // Zero would compact constantly; negatives and >1 are nonsense. All map to
    // "unset" so a misconfigured value silently disables the feature rather
    // than wedging the agent.
    for bad in [0.0, -0.1, 1.5, 2.0] {
        let cfg = Config {
            mid_turn_compact_threshold: Some(bad),
            ..Config::default()
        };
        assert_eq!(
            cfg.resolve_mid_turn_compact_threshold(),
            None,
            "threshold {bad} should be treated as unset"
        );
    }
}

#[test]
fn compact_enabled_default_true() {
    // Master switch defaults on; mid-turn compaction layers on top of it.
    assert!(Config::default().resolve_compact_enabled());
}

#[test]
fn catalog_context_window_reads_known_model() {
    // deepseek-v4-pro is a 1M-context model in the baked openrouter catalog.
    assert_eq!(
        Config::catalog_context_window("openrouter", "deepseek/deepseek-v4-pro"),
        Some(1_048_576)
    );
}

#[test]
fn catalog_context_window_none_for_unknown() {
    assert!(Config::catalog_context_window("openrouter", "no/such-model").is_none());
    // Providers without a baked catalog (custom gateways, ollama) return None.
    assert!(Config::catalog_context_window("ollama", "llama3.1").is_none());
}

#[test]
fn resolve_context_window_caps_known_model_and_never_raises_it() {
    let cfg: Config = serde_json::from_str(r#"{ "context_window": 128000 }"#).unwrap();
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-v4-pro"),
        128_000
    );
    // A cap above the model's window cannot raise it: the provider would
    // reject the request after compaction had already used the larger budget.
    let raised: Config = serde_json::from_str(r#"{ "context_window": 2000000 }"#).unwrap();
    assert_eq!(
        raised.resolve_context_window("openrouter", "deepseek/deepseek-v4-pro"),
        1_048_576
    );
    // A model no catalog describes keeps the configured value: there is
    // nothing to cap it against.
    assert_eq!(
        raised.resolve_context_window("ollama", "llama3.1"),
        2_000_000
    );
    // Without a cap, the catalog's 1M wins.
    let cfg = Config::default();
    assert_eq!(
        cfg.resolve_context_window("openrouter", "deepseek/deepseek-v4-pro"),
        1_048_576
    );
}

#[test]
fn opencode_go_context_limits_cover_every_bundled_model() {
    let groups: &[(u64, &[&str])] = &[
        (
            1_000_000,
            &[
                "glm-5.2",
                "glm-5.3",
                "glm-5.3-flash",
                "longcat-2.0",
                "longcat-2.5-preview-free",
                "step-5-preview-free",
                "mimo-v2.5",
                "minimax-m3",
                "qwen3.8-max",
                "qwen3.8-flash",
                "qwen3.7-max",
                "qwen3.7-plus",
                "qwen3.6-plus",
                "deepseek-flash",
                "deepseek-v4-pro",
                "deepseek-v4-flash",
                "deepseek-v4.1-flash",
                "deepseek-v4-flash-vision-exp",
                "claude-haiku-5-5",
            ],
        ),
        (
            1_048_576,
            &[
                "kimi-k3",
                "mimo-v2-pro",
                "mimo-v2.5-pro",
                "mimo-v2.6-flash",
                "mimo-v2.6-pro",
                "muse-spark-1.2-contributor",
                "muse-spark-1.3-contributor",
            ],
        ),
        (
            262_144,
            &[
                "kimi-k2.5",
                "kimi-k2.6",
                "kimi-k2.7-code",
                "mimo-v2-omni",
                "qwen3.5-plus",
            ],
        ),
        (204_800, &["minimax-m2.5", "minimax-m2.7"]),
        (202_752, &["glm-5", "glm-5.1"]),
        (500_000, &["grok-4.5", "grok-4.6", "grok-4.7", "omen-alpha"]),
        (1_024_000, &["hy4-preview"]),
        (256_000, &["hy3-preview"]),
        (192_000, &["hy3"]),
        (524_288, &["space-bunny"]),
        (922_000, &["gpt-5.6-luna", "gpt-6-luna"]),
    ];
    let cfg = Config::default();
    let catalog = crate::models_catalog::catalog_entries("opencode-go").unwrap();
    assert_eq!(
        catalog.len(),
        groups.iter().map(|(_, models)| models.len()).sum::<usize>()
    );
    for &(window, models) in groups {
        for model in models {
            assert_eq!(
                Config::catalog_context_window("opencode-go", model),
                Some(window),
                "{model}"
            );
            assert_eq!(
                cfg.resolve_context_window("opencode-go", model),
                window,
                "{model}"
            );
        }
    }
}

#[test]
fn opencode_go_context_override_and_unknown_model_fallback() {
    let pinned = Config {
        context_window: Some(64_000),
        ..Config::default()
    };
    assert_eq!(
        pinned.resolve_context_window("opencode-go", "gpt-5.6-luna"),
        64_000
    );
    assert_eq!(
        pinned.resolve_context_window("opencode-go", "unknown-model"),
        64_000
    );
    assert_eq!(
        Config::default().resolve_context_window("opencode-go", "unknown-model"),
        128_000
    );
    assert_eq!(
        Config::catalog_context_window("opencode-go", "unknown-model"),
        None
    );
}

#[test]
fn openai_codex_gpt_55_uses_codex_input_window() {
    // Pin the baked table: the live catalog, when present, would win.
    let cfg = Config {
        use_live_model_catalog: Some(false),
        ..Config::default()
    };
    assert_eq!(cfg.resolve_context_window("openai", "gpt-5.5"), 1_050_000);
    assert_eq!(
        cfg.resolve_context_window("openai-codex", "gpt-5.5"),
        272_000
    );
    assert_eq!(cfg.resolve_context_window("codex", "gpt-5.5"), 272_000);
}

#[test]
fn openai_codex_gpt_56_reserves_truncation_tokens() {
    let cfg = Config {
        use_live_model_catalog: Some(false),
        ..Config::default()
    };
    for model in ["gpt-5.6-luna", "gpt-5.6-sol", "gpt-5.6-terra"] {
        assert_eq!(cfg.resolve_context_window("openai", model), 372_000);
        assert_eq!(cfg.resolve_context_window("openai-codex", model), 362_000);
        assert_eq!(cfg.resolve_context_window("codex", model), 362_000);
    }
}

#[test]
fn openai_codex_keeps_smaller_catalog_limits() {
    let cfg = Config {
        use_live_model_catalog: Some(false),
        ..Config::default()
    };
    assert_eq!(
        cfg.resolve_context_window("openai-codex", "gpt-5.3-codex-spark"),
        128_000
    );
}

#[test]
fn project_override_replaces_scalars_and_keeps_untouched_keys() {
    let base = Config {
        provider: Some(CompactString::new("anthropic")),
        model: Some(CompactString::new("claude-sonnet-4-5")),
        max_agent_turns: Some(8192),
        ..Default::default()
    };
    let merged =
        crate::config::load::merge_config_override(&base, "model = \"claude-opus-4-8\"\n").unwrap();
    assert_eq!(merged.model.as_deref(), Some("claude-opus-4-8"));
    // Untouched keys survive the merge.
    assert_eq!(merged.provider.as_deref(), Some("anthropic"));
    assert_eq!(merged.max_agent_turns, Some(8192));
}

#[test]
fn project_override_merges_tables_per_key() {
    let mut quick = HashMap::new();
    quick.insert(
        "fast".to_string(),
        crate::config::QuickModelConfig {
            provider: CompactString::new("openrouter"),
            model: CompactString::new("deepseek/deepseek-v4-flash"),
            input_token_cost: 0.1,
            output_token_cost: 0.2,
            reserve_tokens: None,
            temperature: None,
            extra_body: None,
            reasoning_effort: None,
        },
    );
    let base = Config {
        quick_models: Some(quick),
        ..Default::default()
    };
    let merged = crate::config::load::merge_config_override(
        &base,
        "[quick_models.fast]\nprovider = \"anthropic\"\nmodel = \"claude-haiku-4-5\"\ninput_token_cost = 1.0\noutput_token_cost = 5.0\n",
    )
    .unwrap();
    let models = merged.quick_models.unwrap();
    // The existing entry is overridden per field, not replaced wholesale.
    assert_eq!(models["fast"].provider.as_str(), "anthropic");
    assert_eq!(models["fast"].model.as_str(), "claude-haiku-4-5");
}

#[test]
fn project_override_rejects_invalid_toml() {
    let error = crate::config::load::merge_config_override(&Config::default(), "model = [")
        .expect_err("invalid TOML must not merge");
    assert!(!error.is_empty());
}

#[test]
fn unknown_keys_reports_typos_and_accepts_known_keys() {
    let cfg: Config = toml::from_str("model = \"claude-haiku-4-5\"\n").unwrap();
    let file: toml::Value = toml::from_str(
        "model = \"claude-haiku-4-5\"\nmax_token = 5\nchain = { plan-to-code = true }\n",
    )
    .unwrap();
    let file_json = serde_json::to_value(&file).unwrap();
    let mut unknown = crate::config::load::unknown_keys(&file_json, &cfg);
    unknown.sort();
    assert_eq!(unknown, vec!["chain".to_string(), "max_token".to_string()]);
}

#[test]
fn unknown_keys_is_empty_for_a_clean_file() {
    let cfg: Config = toml::from_str("model = \"claude-haiku-4-5\"\n").unwrap();
    let file: toml::Value = toml::from_str("model = \"claude-haiku-4-5\"\n").unwrap();
    let file_json = serde_json::to_value(&file).unwrap();
    assert!(crate::config::load::unknown_keys(&file_json, &cfg).is_empty());
}

#[test]
fn an_unknown_key_is_reported_once_per_source() {
    // One command can load the same layers several times; the board snapshot
    // reads only stdout, so diagnostics must not repeat themselves.
    let source = "/tmp/zerostack-once-config.toml";
    assert!(crate::config::load::report_unknown_key(source, "bogus"));
    assert!(!crate::config::load::report_unknown_key(source, "bogus"));
    assert!(crate::config::load::report_unknown_key(source, "chain"));
}

#[test]
fn compaction_route_cannot_be_set_by_project() {
    let global: Config =
        toml::from_str("[compaction]\nprovider='opencode-go'\nmodel='flash'").unwrap();
    let local = "[compaction]\nprovider='other'\nmodel='other'";
    let merged = crate::config::merge_config_override(&global, local).unwrap();
    let route = merged.compaction.unwrap();
    assert_eq!(route.provider, "opencode-go");
    assert_eq!(route.model, "flash");
    assert!(
        crate::config::merge_config_override(&Config::default(), local)
            .unwrap()
            .compaction
            .is_none()
    );
}
