use crate::auth::ProviderKind;
use crate::cli::Cli;
use crate::config::{ApiStyle, CustomProviderConfig};
use crate::provider::ModelEntry;
use crate::provider::{AnyClient, OpenAiClient};
use crate::provider::{
    create_client, create_client_allow_missing_api_key, expand_env, is_agent_model,
    merge_extra_body, openrouter_anthropic_routing, resolve_api_style, resolve_provider_config,
    serialize_conversation,
};
use crate::session::{MessageRole, SessionMessage, SessionToolCall, SessionToolResult};
use compact_str::CompactString;
use std::collections::HashMap;

#[test]
fn explicit_provider_gets_provider_default_model_over_config_default() {
    let cfg = crate::config::Config {
        provider: Some(CompactString::new("openrouter")),
        model: Some(CompactString::new("deepseek/deepseek-v4-pro")),
        ..Default::default()
    };
    let cli = Cli {
        provider: Some("openai-codex".to_string()),
        ..Default::default()
    };

    assert_eq!(cli.resolve_provider(&cfg), "openai-codex");
    assert_eq!(cli.resolve_model(&cfg), "gpt-5.5");
}

#[test]
fn explicit_model_still_overrides_explicit_provider_default() {
    let cfg = crate::config::Config {
        provider: Some(CompactString::new("openrouter")),
        model: Some(CompactString::new("deepseek/deepseek-v4-pro")),
        ..Default::default()
    };
    let cli = Cli {
        provider: Some("openai-codex".to_string()),
        model: Some("gpt-5.3-codex-spark".to_string()),
        ..Default::default()
    };

    assert_eq!(cli.resolve_model(&cfg), "gpt-5.3-codex-spark");
}

#[test]
fn allow_missing_api_key_builds_placeholder_client() {
    let custom = HashMap::new();
    let client = create_client_allow_missing_api_key("openai", None, &custom, None, None).unwrap();
    assert!(matches!(
        client,
        AnyClient::OpenAI(OpenAiClient::Responses(_))
    ));
}

fn cfg(api_style: Option<ApiStyle>) -> CustomProviderConfig {
    CustomProviderConfig {
        provider_type: "openai".into(),
        base_url: "https://gw.example/v1".to_string(),
        api_key_env: None,
        danger_accept_invalid_certs: None,
        api_style,
        headers: std::collections::HashMap::new(),
        timeout_secs: None,
        model: None,
    }
}

#[test]
fn defaults_to_responses_without_base_url() {
    assert_eq!(resolve_api_style(None, None), ApiStyle::Responses);
}

#[test]
fn defaults_to_completions_with_base_url() {
    assert_eq!(
        resolve_api_style(Some("https://gw.example/v1"), None),
        ApiStyle::Completions
    );
}

#[test]
fn explicit_style_overrides_base_url_heuristic() {
    let c = cfg(Some(ApiStyle::Responses));
    assert_eq!(
        resolve_api_style(Some("https://gw.example/v1"), Some(&c)),
        ApiStyle::Responses
    );
}

#[test]
fn explicit_completions_overrides_no_base_url() {
    let c = cfg(Some(ApiStyle::Completions));
    assert_eq!(resolve_api_style(None, Some(&c)), ApiStyle::Completions);
}

#[test]
fn expand_env_passthrough() {
    assert_eq!(expand_env("Bearer abc").unwrap(), "Bearer abc");
}

#[test]
fn expand_env_reads_var() {
    unsafe { std::env::set_var("ZS_TEST_HDR", "secret-value") };
    assert_eq!(expand_env("${ZS_TEST_HDR}").unwrap(), "secret-value");
    unsafe { std::env::remove_var("ZS_TEST_HDR") };
}

#[test]
fn expand_env_missing_var_errors() {
    assert!(expand_env("${ZS_DEFINITELY_NOT_SET_98237}").is_err());
}

// --- is_agent_model tests ---

fn model(id: &str, kind: Option<&str>) -> ModelEntry {
    ModelEntry {
        id: id.to_string(),
        display: id.to_string(),
        context_length: None,
        capabilities: None,
        kind: kind.map(|s| s.to_string()),
    }
}

#[test]
fn agent_model_plain_chat() {
    assert!(is_agent_model(&model("gpt-4", None)));
    assert!(is_agent_model(&model("claude-sonnet", None)));
}

#[test]
fn non_agent_embedding_kind() {
    assert!(!is_agent_model(&model("text-embedding-3", Some("embed"))));
}

#[test]
fn non_agent_image_kind() {
    assert!(!is_agent_model(&model("dall-e-3", Some("image"))));
}

#[test]
fn non_agent_audio_kind() {
    assert!(!is_agent_model(&model("whisper-1", Some("audio"))));
}

#[test]
fn non_agent_speech_kind() {
    assert!(!is_agent_model(&model("tts-1", Some("speech"))));
}

#[test]
fn non_agent_by_id_deny_list() {
    assert!(!is_agent_model(&model("text-embedding-ada-002", None)));
    assert!(!is_agent_model(&model("whisper-large", None)));
    assert!(!is_agent_model(&model("dall-e-3", None)));
    assert!(!is_agent_model(&model("imagen-3", None)));
}

#[test]
fn non_agent_by_id_deny_list_partial_match() {
    assert!(!is_agent_model(&model("some-embed-model", None)));
    assert!(!is_agent_model(&model("tts-model-v2", None)));
    assert!(!is_agent_model(&model("veo-video-gen", None)));
}

// --- serialize_conversation tests ---

#[test]
fn serialize_empty() {
    let result = serialize_conversation(&[]);
    assert!(result.is_empty());
}

#[test]
fn serialize_single_user_message() {
    let msgs = vec![SessionMessage {
        role: MessageRole::User,
        content: CompactString::new("hello"),
        estimated_tokens: 1,
        attachments: Vec::new(),
        provider_reasoning: Vec::new(),
        provider_usage: None,
        tool_call: None,
        tool_result: None,
    }];
    let result = serialize_conversation(&msgs);
    assert!(result.contains("[User]: hello"));
}

#[test]
fn serialize_multiple_roles() {
    let msgs = vec![
        SessionMessage {
            role: MessageRole::User,
            content: CompactString::new("hi"),
            estimated_tokens: 1,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: None,
            tool_result: None,
        },
        SessionMessage {
            role: MessageRole::Assistant,
            content: CompactString::new("hey"),
            estimated_tokens: 1,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: None,
            tool_result: None,
        },
        SessionMessage {
            role: MessageRole::System,
            content: CompactString::new("note"),
            estimated_tokens: 1,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: None,
            tool_result: None,
        },
        SessionMessage {
            role: MessageRole::ToolCall,
            content: CompactString::new("read {path}"),
            estimated_tokens: 1,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: Some(SessionToolCall {
                id: CompactString::new("call_1"),
                call_id: None,
                name: CompactString::new("read"),
                arguments: serde_json::json!({ "path": "file" }),
            }),
            tool_result: None,
        },
        SessionMessage {
            role: MessageRole::ToolResult,
            content: CompactString::new("read:\ncontents"),
            estimated_tokens: 1,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: None,
            tool_result: Some(SessionToolResult {
                id: CompactString::new("call_1"),
                status: None,
                call_id: None,
                name: CompactString::new("read"),
                attachments: Vec::new(),
                loaded_context: Vec::new(),
                output_path: None,
                display_path: None,
                duration_ms: 0,
            }),
        },
    ];
    let result = serialize_conversation(&msgs);
    assert!(result.contains("[User]: hi"));
    assert!(result.contains("[Assistant]: hey"));
    assert!(result.contains("[System]: note"));
    assert!(result.contains("[ToolCall]: read {path}"));
    assert!(result.contains("[ToolResult]: read:\ncontents"));
}

#[test]
fn serialize_skips_legacy_text_only_tool_events() {
    let msgs = vec![
        SessionMessage {
            role: MessageRole::User,
            content: CompactString::new("keep me"),
            estimated_tokens: 1,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: None,
            tool_result: None,
        },
        SessionMessage {
            role: MessageRole::ToolCall,
            content: CompactString::new("legacy call"),
            estimated_tokens: 1,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: None,
            tool_result: None,
        },
        SessionMessage {
            role: MessageRole::ToolResult,
            content: CompactString::new("legacy result"),
            estimated_tokens: 1,
            attachments: Vec::new(),
            provider_reasoning: Vec::new(),
            provider_usage: None,
            tool_call: None,
            tool_result: None,
        },
    ];

    let result = serialize_conversation(&msgs);
    assert!(result.contains("[User]: keep me"));
    assert!(!result.contains("legacy call"));
    assert!(!result.contains("legacy result"));
}

// --- resolve_provider_config tests ---

#[test]
fn resolve_builtin_openai() {
    let cfg = resolve_provider_config("openai", &HashMap::new()).unwrap();
    assert_eq!(cfg.kind, ProviderKind::OpenAI);
    assert!(cfg.base_url.is_none());
}

#[test]
fn resolve_builtin_anthropic() {
    let cfg = resolve_provider_config("anthropic", &HashMap::new()).unwrap();
    assert_eq!(cfg.kind, ProviderKind::Anthropic);
}

#[test]
fn resolve_builtin_gemini() {
    let cfg = resolve_provider_config("gemini", &HashMap::new()).unwrap();
    assert_eq!(cfg.kind, ProviderKind::Gemini);
}

#[test]
fn resolve_builtin_google_alias() {
    let cfg = resolve_provider_config("google", &HashMap::new()).unwrap();
    assert_eq!(cfg.kind, ProviderKind::Gemini);
}

#[test]
fn resolve_builtin_ollama() {
    let cfg = resolve_provider_config("ollama", &HashMap::new()).unwrap();
    assert_eq!(cfg.kind, ProviderKind::Ollama);
}

#[test]
fn resolve_builtin_openrouter() {
    let cfg = resolve_provider_config("openrouter", &HashMap::new()).unwrap();
    assert_eq!(cfg.kind, ProviderKind::OpenRouter);
}

#[test]
fn resolve_builtin_deepseek() {
    let cfg = resolve_provider_config("deepseek", &HashMap::new()).unwrap();
    assert_eq!(cfg.kind, ProviderKind::DeepSeek);
    assert!(cfg.base_url.is_none());
}

#[test]
fn deepseek_client_builds_as_openai_compatible() {
    let client = create_client("deepseek", Some("sk-test"), &HashMap::new(), None, None).unwrap();
    assert_eq!(client.provider_name(), "deepseek");
    assert!(matches!(
        client,
        AnyClient::OpenAI(OpenAiClient::DeepSeek(_))
    ));
}

#[tokio::test]
async fn deepseek_lists_live_models_instead_of_static_defaults() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            headers.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        let body = r#"{"object":"list","data":[{"id":"new-deepseek-model","object":"model","created":0,"owned_by":"deepseek"}]}"#;
        reader.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        headers
    });
    let custom: CustomProviderConfig =
        serde_json::from_value(serde_json::json!({"provider_type":"deepseek","base_url":base}))
            .unwrap();
    let client = create_client(
        "deepseek-test",
        Some("test-key"),
        &HashMap::from([("deepseek-test".into(), custom)]),
        None,
        None,
    )
    .unwrap();
    let models = client.list_models().await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "new-deepseek-model");
    let headers = server.await.unwrap().to_ascii_lowercase();
    assert!(headers.starts_with("get /models "));
    assert!(headers.contains("authorization: bearer test-key"));
}

#[test]
fn resolve_builtin_openai_codex() {
    let cfg = resolve_provider_config("openai-codex", &HashMap::new()).unwrap();
    assert_eq!(cfg.kind, ProviderKind::OpenAICodex);
    assert!(cfg.base_url.is_none());
}

#[test]
fn openai_codex_client_builds_without_static_api_key() {
    let client = create_client("openai-codex", None, &HashMap::new(), None, None).unwrap();
    assert_eq!(client.provider_name(), "openai-codex");
    assert!(matches!(client, AnyClient::OpenAI(OpenAiClient::Codex(_))));
}

#[test]
fn codex_parses_account_model_listing_without_adding_static_models() {
    let models = crate::provider::parse_codex_models(r#"{"models":[
        {"slug":"new-codex","display_name":"New Codex","context_window":500000,"visibility":"list","supported_in_api":true},
        {"slug":"hidden","visibility":"hide"},
        {"slug":"not-supported","supported_in_api":false}
    ]}"#).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "new-codex");
    assert_eq!(models[0].display, "New Codex");
    assert_eq!(models[0].context_length, Some(500000));
    assert!(crate::provider::parse_codex_models(r#"{"data":[]}"#).is_err());
}

#[test]
fn resolve_unknown_provider_errors() {
    let result = resolve_provider_config("nonexistent_provider_xyz", &HashMap::new());
    assert!(result.is_err());
}

#[test]
fn resolve_custom_provider() {
    let mut custom = HashMap::new();
    custom.insert(
        "my-gw".to_string(),
        CustomProviderConfig {
            provider_type: "openai".into(),
            base_url: "https://mygw.example/v1".to_string(),
            api_key_env: None,
            danger_accept_invalid_certs: None,
            api_style: None,
            headers: HashMap::new(),
            timeout_secs: None,
            model: None,
        },
    );
    let cfg = resolve_provider_config("my-gw", &custom).unwrap();
    assert_eq!(cfg.kind, ProviderKind::OpenAI);
    assert_eq!(cfg.base_url.as_deref(), Some("https://mygw.example/v1"));
}

#[test]
fn merge_extra_body_combines_routing_and_user_keys() {
    // OpenRouter routing (provider.order) plus a user `plugins` preset must both
    // survive in the request body.
    let routing = serde_json::json!({
        "provider": { "order": ["Anthropic"], "allow_fallbacks": true }
    });
    let user = serde_json::json!({ "plugins": { "preset": "general-budget" } });
    let merged = merge_extra_body(Some(routing), Some(user)).unwrap();
    assert_eq!(merged["provider"]["order"][0], "Anthropic");
    assert_eq!(merged["plugins"]["preset"], "general-budget");
}

#[test]
fn merge_extra_body_user_key_overrides_base() {
    let base = serde_json::json!({ "provider": { "order": ["Anthropic"] } });
    let user = serde_json::json!({ "provider": { "order": ["OpenAI"] } });
    let merged = merge_extra_body(Some(base), Some(user)).unwrap();
    assert_eq!(merged["provider"]["order"][0], "OpenAI");
}

#[test]
fn merge_extra_body_handles_absent_sides() {
    let val = serde_json::json!({ "plugins": { "preset": "quality" } });
    assert_eq!(merge_extra_body(None, Some(val.clone())), Some(val.clone()));
    assert_eq!(merge_extra_body(Some(val.clone()), None), Some(val));
    assert_eq!(merge_extra_body(None, None), None);
}

// --- openrouter_anthropic_routing tests ---

#[test]
fn pins_anthropic_namespaced_openrouter_models() {
    for id in [
        "anthropic/claude-sonnet-4.6",
        "anthropic/claude-opus-4.8",
        "anthropic/claude-3.5-haiku",
    ] {
        let extra = openrouter_anthropic_routing(id).expect("should pin {id}");
        assert_eq!(extra["provider"]["order"][0], "Anthropic");
        assert_eq!(extra["provider"]["allow_fallbacks"], true);
    }
}

#[test]
fn pins_tilde_prefixed_latest_aliases() {
    // OpenRouter floating aliases carry a leading `~` that is part of the
    // real slug; they must still be pinned to the Anthropic route.
    for id in [
        "~anthropic/claude-sonnet-latest",
        "~anthropic/claude-opus-latest",
        "~anthropic/claude-haiku-latest",
    ] {
        assert!(
            openrouter_anthropic_routing(id).is_some(),
            "{id} should be pinned"
        );
    }
}

#[test]
fn leaves_non_anthropic_openrouter_models_untouched() {
    for id in [
        "openai/gpt-4o",
        "deepseek/deepseek-chat",
        "google/gemini-2.5-pro",
        "openrouter/auto",
        // A non-Anthropic model that merely mentions claude in its path
        // is not in the anthropic namespace and must not be pinned.
        "somegateway/not-claude",
    ] {
        assert!(
            openrouter_anthropic_routing(id).is_none(),
            "{id} should not be pinned"
        );
    }
}
