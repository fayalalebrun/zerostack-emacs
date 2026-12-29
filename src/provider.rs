pub(crate) mod cache_trace;
use crate::agent::persistent;
use std::collections::HashMap;
#[cfg(test)]
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use compact_str::CompactString;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use rig::agent::Agent;
use rig::completion::Message;
use rig::http_client;
use rig::http_client::{HttpClientExt, MultipartForm};
use rig::providers::{anthropic, gemini, ollama, openai};
use tokio::sync::mpsc;

use crate::agent::builder;
use crate::agent::prompt;
use crate::agent::runner::{self, AgentRunner};
use crate::auth::{AuthResolver, ProviderKind};
use crate::cli::Cli;
use crate::config::{ApiStyle, Config, CustomProviderConfig};
use crate::context::ContextFiles;
use crate::event::AgentEvent;
#[cfg(feature = "mcp")]
use crate::extras::mcp::McpClientManager;
use crate::permission::ask::AskSender;
use crate::permission::checker::PermCheck;
use crate::sandbox::Sandbox;
use crate::session::SessionMessage;

pub(crate) const OPENAI_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
pub(crate) const OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/zen/go/v1";
const DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com";

pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub base_url: Option<String>,
    pub api_key_env: Option<CompactString>,
    pub danger_accept_invalid_certs: bool,
}

pub fn resolve_provider_config(
    name: &str,
    custom_providers: &HashMap<String, CustomProviderConfig>,
) -> anyhow::Result<ProviderConfig> {
    if let Some(custom) = custom_providers.get(name) {
        let kind = ProviderKind::from_name(&custom.provider_type)
            .ok_or_else(|| anyhow::anyhow!("Unknown provider type: {}", custom.provider_type))?;
        return Ok(ProviderConfig {
            kind,
            base_url: Some(custom.base_url.clone()),
            api_key_env: custom.api_key_env.clone(),
            danger_accept_invalid_certs: custom.danger_accept_invalid_certs.unwrap_or(false),
        });
    }
    let kind = ProviderKind::from_name(name).ok_or_else(|| {
        anyhow::anyhow!(
            "Unknown provider: '{}'. Supported: openrouter, openai, openai-codex, opencode-go, deepseek, anthropic, gemini, ollama",
            name
        )
    })?;

    Ok(ProviderConfig {
        kind,
        base_url: None,
        api_key_env: None,
        danger_accept_invalid_certs: false,
    })
}

/// Re-exported for compatibility with existing code
pub fn parse_provider(name: &str) -> Option<ProviderKind> {
    ProviderKind::from_name(name)
}

/// Pick a sensible default model when targeting `provider`. Priority:
/// a custom gateway's configured `model`, then a quick model targeting this
/// provider (carrying its pricing), then a built-in fallback. Returns
/// (model, Option<(input_cost, output_cost)>), or None if `provider` is unknown
/// and has no configured default. Used both by `/provider` and at startup so a
/// chosen provider never keeps an id that is invalid on it.
pub(crate) fn default_model_for_provider(
    provider: &str,
    cfg: &Config,
) -> Option<(String, Option<(f64, f64)>)> {
    if let Some(c) = cfg.custom_providers.as_ref().and_then(|m| m.get(provider))
        && let Some(m) = &c.model
    {
        return Some((m.to_string(), None));
    }
    if let Some((_, q)) = cfg.first_quick_model(provider) {
        return Some((
            q.model.to_string(),
            Some((q.input_token_cost, q.output_token_cost)),
        ));
    }
    let m = match provider {
        "anthropic" => "claude-sonnet-4-6",
        "openai" => "gpt-5.1",
        "openai-codex" | "codex" => "gpt-5.5",
        "opencode-go" => "kimi-k2.7-code",
        "deepseek" => "deepseek-v4-pro",
        "gemini" | "google" => "gemini-2.5-pro",
        "openrouter" => "openrouter/auto", // OpenRouter's always-valid auto-router
        "ollama" => "llama3.1",
        _ => return None,
    };
    Some((m.to_string(), None))
}

fn resolve_base_url(config: &ProviderConfig) -> Option<String> {
    config.base_url.clone()
}

/// rig 0.37 exposes two distinct OpenAI client types:
/// - `openai::OpenAI`            -> Responses API (`/responses`). Real OpenAI,
///   including GPT-5; rig maps `max_tokens` to `max_output_tokens`, so it does
///   not hit the GPT-5 400.
/// - `openai::OpenAI` -> Chat Completions API (`/chat/completions`).
///   Most OpenAI-compatible gateways (vLLM / LiteLLM / self-hosted) implement
///   only this endpoint.
///
/// The two cannot share a single type, so we wrap them in an inner enum and let
/// `ApiStyle` decide which one to build.
#[derive(Clone)]
pub enum OpenAiClient {
    Responses(openai::OpenAI),
    Completions(openai::OpenAI),
    DeepSeek(openai::OpenAI),
    Codex(openai::OpenAI),
}

impl OpenAiClient {
    fn completion_model(&self, name: String) -> OpenAiModel {
        match self {
            OpenAiClient::Responses(c) => OpenAiModel::Responses(c.responses(name).into()),
            OpenAiClient::Completions(c) => OpenAiModel::Completions(c.chat(name).into()),
            OpenAiClient::DeepSeek(c) => OpenAiModel::Completions(c.chat(name).into()),
            OpenAiClient::Codex(c) => OpenAiModel::Codex(c.responses(name).into()),
        }
    }
}

pub enum OpenAiModel {
    Responses(rig::DynModel<rig::operation::Completion>),
    Completions(rig::DynModel<rig::operation::Completion>),
    Codex(rig::DynModel<rig::operation::Completion>),
    OpenCodeGoResponses(rig::DynModel<rig::operation::Completion>, String),
    OpenCodeGoCompletions(rig::DynModel<rig::operation::Completion>, String),
}

#[derive(Clone)]
pub enum OpenAiAgent {
    Responses(Agent),
    Completions(Agent),
    OpenCodeGoCompletions(Agent),
    Codex(Agent, Option<persistent::Settings>),
}

#[derive(Clone)]
pub struct OpenCodeGoClient {
    completions: openai::OpenAI,
    responses: openai::OpenAI,
    messages: anthropic::Anthropic,
    models_url: String,
    http_client: reqwest::Client,
    api_key: String,
    headers: HeaderMap,
    oauth: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OpenCodeGoApi {
    Completions,
    Responses,
    Messages,
}

fn opencode_go_api(model: &str) -> OpenCodeGoApi {
    match model {
        "gpt-6-luna"
        | "gpt-5.6-luna"
        | "grok-4.7"
        | "grok-4.6"
        | "muse-spark-1.3-contributor"
        | "muse-spark-1.2-contributor" => OpenCodeGoApi::Responses,
        "claude-haiku-5-5" | "minimax-m3" | "minimax-m2.7" | "minimax-m2.5" | "qwen3.8-max"
        | "qwen3.8-flash" | "qwen3.7-max" | "qwen3.7-plus" | "qwen3.6-plus" | "qwen3.5-plus" => {
            OpenCodeGoApi::Messages
        }
        _ => OpenCodeGoApi::Completions,
    }
}

fn parse_opencode_go_models(body: &str) -> anyhow::Result<Vec<ModelEntry>> {
    #[derive(serde::Deserialize)]
    struct Response {
        data: Vec<Model>,
    }
    #[derive(serde::Deserialize)]
    struct Model {
        id: String,
    }

    Ok(serde_json::from_str::<Response>(body)?
        .data
        .into_iter()
        .map(|model| ModelEntry {
            display: model.id.clone(),
            context_length: crate::models_catalog::catalog_entries("opencode-go")
                .and_then(|models| models.iter().find(|entry| entry.id == model.id))
                .and_then(|entry| entry.context_length),
            id: model.id,
            capabilities: None,
            kind: None,
        })
        .collect())
}

#[derive(Clone, Debug, Default)]
pub struct OpenCodeGoHttpClient {
    inner: rig::http_client::ReqwestClient,
    headers: HeaderMap,
    patch_reasoning: bool,
    oauth_config: Option<std::sync::Arc<tokio::sync::Mutex<Option<OpenCodeOAuthConfig>>>>,
}

#[derive(Debug)]
struct OpenCodeOAuthConfig {
    loaded_at: std::time::Instant,
    account_id: String,
    org_id: Option<String>,
    value: serde_json::Value,
}
impl OpenCodeGoHttpClient {
    fn new(inner: reqwest::Client) -> Self {
        Self {
            inner: inner.into(),
            headers: HeaderMap::new(),
            patch_reasoning: true,
            oauth_config: None,
        }
    }

    async fn authorize(
        &self,
        parts: &mut http::request::Parts,
        body: bytes::Bytes,
    ) -> http_client::Result<bytes::Bytes> {
        let Some(cache) = &self.oauth_config else {
            return Ok(body);
        };
        let auth = crate::auth::opencode::request_auth()
            .await
            .map_err(to_http_error)?;
        let mut cache = cache.lock().await;
        if cache.as_ref().is_none_or(|cached| {
            cached.loaded_at.elapsed().as_secs() >= 60
                || cached.account_id != auth.account_id
                || cached.org_id != auth.org_id
        }) {
            *cache = Some(OpenCodeOAuthConfig {
                loaded_at: std::time::Instant::now(),
                account_id: auth.account_id.clone(),
                org_id: auth.org_id.clone(),
                value: crate::auth::opencode::config(&auth)
                    .await
                    .map_err(to_http_error)?,
            });
        }
        let config = &cache.as_ref().expect("loaded Console config").value;
        Self::apply_oauth(&auth, config, parts, body)
    }

    fn apply_oauth(
        auth: &crate::auth::opencode::Credential,
        config: &serde_json::Value,
        parts: &mut http::request::Parts,
        body: bytes::Bytes,
    ) -> http_client::Result<bytes::Bytes> {
        let mut value: serde_json::Value =
            serde_json::from_slice(&body).map_err(|e| to_http_error(e.into()))?;
        let model = value["model"]
            .as_str()
            .ok_or_else(|| to_http_error(anyhow::anyhow!("OpenCode request has no model")))?;
        let endpoint = if parts.uri.path().ends_with("/chat/completions") {
            "chat/completions"
        } else if parts.uri.path().ends_with("/responses") {
            "responses"
        } else if parts.uri.path().ends_with("/messages") {
            "v1/messages"
        } else {
            return Err(to_http_error(anyhow::anyhow!(
                "unsupported OpenCode OAuth endpoint"
            )));
        };
        let (url, model_id) =
            crate::auth::opencode::route(config, model, endpoint).map_err(to_http_error)?;
        let provider = crate::auth::opencode::provider_config(config).map_err(to_http_error)?;
        for headers in [
            provider.get("headers"),
            provider["models"][model].get("headers"),
        ] {
            let Some(headers) = headers.and_then(serde_json::Value::as_object) else {
                continue;
            };
            for (name, value) in headers {
                let name =
                    HeaderName::from_bytes(name.as_bytes()).map_err(|e| to_http_error(e.into()))?;
                // Console routing headers may change, but credentials and client identity
                // always come from the local login and session.
                if matches!(
                    name.as_str(),
                    "authorization"
                        | "x-api-key"
                        | "x-org-id"
                        | "host"
                        | "content-length"
                        | "x-opencode-session"
                        | "user-agent"
                ) {
                    continue;
                }
                if value.is_null() {
                    parts.headers.remove(&name);
                } else {
                    let value = value.as_str().ok_or_else(|| {
                        to_http_error(anyhow::anyhow!(
                            "OpenCode Console returned a non-string header"
                        ))
                    })?;
                    let value =
                        HeaderValue::from_str(value).map_err(|e| to_http_error(e.into()))?;
                    parts.headers.insert(name, value);
                }
            }
        }
        parts.uri = url
            .parse()
            .map_err(|e: http::uri::InvalidUri| to_http_error(e.into()))?;
        parts.headers.remove("x-api-key");
        parts.headers.remove(reqwest::header::HOST);
        let bearer = HeaderValue::from_str(&format!("Bearer {}", auth.access))
            .map_err(|e| to_http_error(e.into()))?;
        parts.headers.insert(reqwest::header::AUTHORIZATION, bearer);
        parts.headers.remove("x-org-id");
        if let Some(org) = &auth.org_id {
            let org = HeaderValue::from_str(org).map_err(|e| to_http_error(e.into()))?;
            parts.headers.insert("x-org-id", org);
        }
        value["model"] = serde_json::Value::String(model_id);
        Ok(serde_json::to_vec(&value)
            .map_err(|e| to_http_error(e.into()))?
            .into())
    }
    fn patch_reasoning_content(body: bytes::Bytes) -> http_client::Result<bytes::Bytes> {
        let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return Ok(body);
        };
        let Some(object) = value.as_object_mut() else {
            return Ok(body);
        };
        if !object
            .get("model")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|model| model.starts_with("deepseek-"))
        {
            return Ok(body);
        }
        let Some(messages) = object
            .get_mut("messages")
            .and_then(serde_json::Value::as_array_mut)
        else {
            return Ok(body);
        };
        for message in messages {
            let Some(message) = message.as_object_mut() else {
                continue;
            };
            if message.get("role").and_then(serde_json::Value::as_str) == Some("assistant") {
                message
                    .entry("reasoning_content")
                    .or_insert_with(|| serde_json::Value::String(String::new()));
            }
        }
        serde_json::to_vec(&value)
            .map(bytes::Bytes::from)
            .map_err(|error| http_client::Error::Permanent(Box::new(error)))
    }
}

impl OpenCodeGoClient {
    fn completion_model(&self, name: String) -> AnyModel {
        match opencode_go_api(&name) {
            OpenCodeGoApi::Completions => AnyModel::OpenAI(OpenAiModel::OpenCodeGoCompletions(
                {
                    let mut model = self.completions.chat(name.clone());
                    if name.starts_with("deepseek-") {
                        model.wire.provider.dialect.quirks.reasoning_field =
                            Some("reasoning_content");
                    }
                    model.into()
                },
                name,
            )),
            OpenCodeGoApi::Responses => AnyModel::OpenAI(OpenAiModel::OpenCodeGoResponses(
                self.responses.responses(name.clone()).into(),
                name,
            )),
            OpenCodeGoApi::Messages => AnyModel::OpenCodeGoMessages(
                cached_anthropic_model(&self.messages, name.clone(), "opencode-go"),
                name,
            ),
        }
    }

    fn apply_model_overlay(
        mut models: Vec<ModelEntry>,
        config: &serde_json::Value,
    ) -> anyhow::Result<Vec<ModelEntry>> {
        let provider = crate::auth::opencode::provider_config(config)?;
        if provider["disabled"] == true {
            return Ok(Vec::new());
        }
        let Some(overrides) = provider["models"].as_object() else {
            return Ok(models);
        };
        models.retain(|model| {
            overrides
                .get(&model.id)
                .is_none_or(|entry| entry["disabled"] != true)
        });
        for (id, entry) in overrides {
            if entry["disabled"] == true {
                continue;
            }
            if !models.iter().any(|model| model.id == *id) {
                models.extend(parse_opencode_go_models(
                    &serde_json::json!({"data":[{"id":id}]}).to_string(),
                )?);
            }
            let model = models
                .iter_mut()
                .find(|model| model.id == *id)
                .expect("overlay model exists");
            if let Some(name) = entry["name"].as_str() {
                model.display = name.to_string();
            }
            if let Some(context) = entry
                .pointer("/limit/context")
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
            {
                model.context_length = Some(context);
            }
        }
        Ok(models)
    }
    async fn list_models(&self) -> anyhow::Result<Vec<ModelEntry>> {
        let oauth = if self.oauth {
            let auth = crate::auth::opencode::request_auth().await?;
            let config = crate::auth::opencode::config(&auth).await?;
            Some((auth, config))
        } else {
            None
        };
        let mut request = self
            .http_client
            .get(&self.models_url)
            .headers(self.headers.clone());
        request = if let Some((auth, _)) = &oauth {
            let request = request.bearer_auth(&auth.access);
            if let Some(org) = &auth.org_id {
                request.header("x-opencode-org-id", org)
            } else {
                request
            }
        } else {
            request.bearer_auth(&self.api_key)
        };
        let body = request.send().await?.error_for_status()?.text().await?;
        let models = parse_opencode_go_models(&body)?;
        if let Some((_, config)) = oauth {
            Self::apply_model_overlay(models, &config)
        } else {
            Ok(models)
        }
    }
}

impl HttpClientExt for OpenCodeGoHttpClient {
    fn send(
        &self,
        req: http_client::Request<http_client::Bytes>,
    ) -> impl Future<Output = http_client::Result<http_client::Response<http_client::LazyBody>>>
    + Send
    + 'static {
        let this = self.clone();
        let (mut parts, body) = req.into_parts();
        async move {
            parts.headers.extend(this.headers.clone());
            let body = this.authorize(&mut parts, body).await?;
            let body = if this.patch_reasoning {
                Self::patch_reasoning_content(body)?
            } else {
                body
            };
            parts.headers.remove(reqwest::header::CONTENT_LENGTH);
            this.inner
                .send(http_client::Request::from_parts(parts, body))
                .await
        }
    }

    fn send_multipart(
        &self,
        req: http_client::Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<http_client::Response<http_client::LazyBody>>>
    + Send
    + 'static {
        self.inner.send_multipart(req)
    }

    fn send_streaming(
        &self,
        req: http_client::Request<http_client::Bytes>,
    ) -> impl Future<Output = http_client::Result<http_client::StreamingResponse>> + Send {
        let this = self.clone();
        let (mut parts, body) = req.into_parts();
        async move {
            parts.headers.extend(this.headers.clone());
            let body = this.authorize(&mut parts, body).await?;
            let body = if this.patch_reasoning {
                Self::patch_reasoning_content(body)?
            } else {
                body
            };
            parts.headers.remove(reqwest::header::CONTENT_LENGTH);
            this.inner
                .send_streaming(http_client::Request::from_parts(parts, body))
                .await
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CodexHttpClient {
    trace: cache_trace::History,
    inner: rig::http_client::ReqwestClient,
    prompt_cache_key: Option<String>,
}

impl CodexHttpClient {
    fn new(inner: reqwest::Client, prompt_cache_key: Option<String>) -> Self {
        Self {
            inner: inner.into(),
            prompt_cache_key,
            trace: Default::default(),
        }
    }

    async fn authorize_headers(&self, headers: &mut HeaderMap) -> http_client::Result<()> {
        let auth = crate::auth::codex_request_auth()
            .await
            .map_err(to_http_error)?;
        insert_codex_headers(headers, &auth).map_err(to_http_error)?;
        if let Some(key) = self
            .prompt_cache_key
            .as_deref()
            .filter(|key| !key.is_empty())
        {
            let key = HeaderValue::from_str(key).map_err(|e| to_http_error(e.into()))?;
            headers.insert(HeaderName::from_static("session_id"), key);
        }
        headers.insert(
            HeaderName::from_static("openai-beta"),
            HeaderValue::from_static("responses=experimental"),
        );
        Ok(())
    }

    async fn prepare_request_body(
        &self,
        headers: &mut HeaderMap,
        body: bytes::Bytes,
    ) -> http_client::Result<bytes::Bytes> {
        self.authorize_headers(headers).await?;
        let patched = prepare_codex_body(body, self.prompt_cache_key.as_deref(), &self.trace)?;
        headers.remove(reqwest::header::CONTENT_LENGTH);
        Ok(patched)
    }
}

#[cfg(test)]
fn ensure_codex_instructions(
    body: bytes::Bytes,
    prompt_cache_key: Option<&str>,
) -> http_client::Result<bytes::Bytes> {
    prepare_codex_body(body, prompt_cache_key, &Default::default())
}

fn prepare_codex_body(
    body: bytes::Bytes,
    prompt_cache_key: Option<&str>,
    trace: &cache_trace::History,
) -> http_client::Result<bytes::Bytes> {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return Ok(body);
    };
    let Some(object) = value.as_object_mut() else {
        return Ok(body);
    };
    let needs_instructions = object
        .get("instructions")
        .is_none_or(serde_json::Value::is_null);
    object.insert("store".to_string(), serde_json::Value::Bool(false));
    if let Some(key) = prompt_cache_key.filter(|key| !key.is_empty()) {
        object.insert(
            "prompt_cache_key".to_string(),
            serde_json::Value::String(key.to_string()),
        );
    }
    ensure_codex_reasoning_include(object);
    object.remove("max_output_tokens");
    if needs_instructions {
        let instructions = take_system_instructions(object.get_mut("input"))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "You are a helpful assistant.".to_string());
        object.insert(
            "instructions".to_string(),
            serde_json::Value::String(instructions),
        );
    }
    if let Some(reasoning) = object.get_mut("reasoning").and_then(|v| v.as_object_mut()) {
        reasoning.remove("summary");
    }
    if let Some(tools) = object
        .get_mut("tools")
        .and_then(serde_json::Value::as_array_mut)
    {
        for tool in tools {
            if tool.get("type").and_then(serde_json::Value::as_str) == Some("function") {
                if let Some(parameters) = tool.get_mut("parameters") {
                    remove_uri_format(parameters);
                }
            }
            if tool.get("type").and_then(serde_json::Value::as_str) == Some("function")
                && tool
                    .get("parameters")
                    .is_some_and(schema_allows_extra_properties)
            {
                tool["strict"] = serde_json::Value::Bool(false);
            }
        }
    }
    // Codex can place top-level instructions after the conversation. Send
    // our own preamble once as a stable leading developer item instead. Keep
    // the required instructions field nonempty; leave custom callers alone.
    if object
        .get("instructions")
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.starts_with(prompt::core_instructions()))
        && object.get("input").is_some_and(|v| v.is_array())
    {
        let original = object
            .insert(
                "instructions".into(),
                serde_json::json!("Follow the developer instructions."),
            )
            .unwrap();
        if let Some(items) = object.get_mut("input").and_then(|v| v.as_array_mut()) {
            items.insert(0, developer(original));
        }
    }
    resolve_codex_effort(object);
    normalize_codex_input_content(object.get_mut("input"));
    cache_trace::capture(trace, object);
    if let Some(input) = object.get("input").and_then(serde_json::Value::as_array) {
        let count = input
            .iter()
            .filter_map(|item| item.get("output").or_else(|| item.get("content")))
            .filter_map(serde_json::Value::as_array)
            .flatten()
            .filter(|part| part["type"] == "input_audio")
            .count();
        tracing::debug!(included = count, "Codex request audio parts");
    }
    serde_json::to_vec(&value)
        .map(bytes::Bytes::from)
        .map_err(|e| http_client::Error::Permanent(Box::new(e)))
}

/// Resolve the local selection at the Codex transport boundary. At this point
/// the request has the actual model ID and the final list of available tools.
fn resolve_codex_effort(body: &mut serde_json::Map<String, serde_json::Value>) {
    let Some(choice @ ("persistent" | "ultra")) = body
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(|v| v.as_str())
    else {
        return;
    };
    let caps = body
        .get("model")
        .and_then(|m| m.as_str())
        .and_then(|model| crate::model_discovery::capabilities("openai-codex", model))
        .unwrap_or_default();
    let mut policy_text = None;
    let budget = if choice == "persistent" {
        persistent::Turn::current().and_then(|turn| {
            let policy = caps
                .model_messages
                .as_ref()?
                .persistent_turn_budget
                .as_ref()?;
            policy_text = Some(format!(
                "<developer_instructions>{}</developer_instructions>",
                policy.instructions
            ));
            Some(turn.messages(policy, std::time::SystemTime::now()))
        })
    } else {
        None
    };
    let (effort, instructions) = if choice == "persistent" {
        ("disabled".to_owned(), caps.persistent_section())
    } else {
        let can_delegate = body
            .get("tools")
            .and_then(|tools| tools.as_array())
            .is_some_and(|tools| {
                tools
                    .iter()
                    .any(|t| t["type"] == "function" && t["name"] == "task")
            });
        (
            caps.ultra_effort(),
            can_delegate.then(|| caps.proactive_hint().to_owned()),
        )
    };
    body["reasoning"]["effort"] = effort.into();
    if let Some(input) = body.get_mut("input").and_then(|v| v.as_array_mut()) {
        if let Some(text) = policy_text {
            input.insert(0, developer(text));
        }
        insert_effort_guidance(input, instructions, budget);
    }
}

fn developer(text: impl Into<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({"role":"developer", "content":[{"type":"input_text", "text":text.into()}]})
}

fn insert_effort_guidance(
    input: &mut Vec<serde_json::Value>,
    instructions: Option<String>,
    budget: Option<(String, Option<String>)>,
) {
    // The deadline changes every root turn. Keep it after all replayable
    // messages, including tool outputs, so even the last turn can be reused.
    if let Some((initial, update)) = budget {
        input.push(developer(initial));
        if let Some(update) = update {
            input.push(developer(update));
        }
    }
    if let Some(text) = instructions.filter(|text| !text.is_empty()) {
        input.insert(0, developer(text));
    }
}

fn remove_uri_format(schema: &mut serde_json::Value) {
    match schema {
        serde_json::Value::Object(node) => {
            if node.get("format").and_then(serde_json::Value::as_str) == Some("uri") {
                node.remove("format");
            }
            for value in node.values_mut() {
                remove_uri_format(value);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                remove_uri_format(item);
            }
        }
        _ => {}
    }
}

fn schema_allows_extra_properties(schema: &serde_json::Value) -> bool {
    match schema {
        serde_json::Value::Object(node) => {
            node.get("additionalProperties")
                .is_some_and(|value| value.is_object() || value == &serde_json::Value::Bool(true))
                || node.values().any(schema_allows_extra_properties)
        }
        serde_json::Value::Array(items) => items.iter().any(schema_allows_extra_properties),
        _ => false,
    }
}

fn ensure_codex_reasoning_include(object: &mut serde_json::Map<String, serde_json::Value>) {
    const REASONING_INCLUDE: &str = "reasoning.encrypted_content";

    match object.get_mut("include") {
        Some(serde_json::Value::Array(items)) => {
            let already_present = items
                .iter()
                .any(|item| item.as_str() == Some(REASONING_INCLUDE));
            if !already_present {
                items.push(serde_json::Value::String(REASONING_INCLUDE.to_string()));
            }
        }
        Some(_) | None => {
            object.insert(
                "include".to_string(),
                serde_json::Value::Array(vec![serde_json::Value::String(
                    REASONING_INCLUDE.to_string(),
                )]),
            );
        }
    }
}

fn normalize_codex_input_content(input: Option<&mut serde_json::Value>) {
    let Some(items) = input.and_then(serde_json::Value::as_array_mut) else {
        return;
    };
    for item in items {
        let role = item.get("role").and_then(|role| role.as_str());
        let expected_text_type = match role {
            Some("assistant") => "output_text",
            Some("user") | Some("developer") | Some("system") => "input_text",
            _ => continue,
        };
        let Some(content_items) = item
            .get_mut("content")
            .and_then(serde_json::Value::as_array_mut)
        else {
            continue;
        };
        for content in content_items {
            let Some(kind) = content.get_mut("type") else {
                continue;
            };
            if matches!(kind.as_str(), Some("input_text" | "output_text")) {
                *kind = serde_json::Value::String(expected_text_type.to_string());
            }
        }
    }
}

fn take_system_instructions(input: Option<&mut serde_json::Value>) -> Option<String> {
    let input = input?;
    let items = input.as_array_mut()?;
    let index = items
        .iter()
        .position(|item| item.get("role").and_then(|role| role.as_str()) == Some("system"))?;
    let text = input_item_text(&items[index])?;
    items.remove(index);
    Some(text)
}

fn input_item_text(item: &serde_json::Value) -> Option<String> {
    if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
        return Some(text.to_string());
    }
    let content = item.get("content")?;
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    if let Some(items) = content.as_array() {
        let parts: Vec<&str> = items
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(|v| v.as_str())
                    .or_else(|| part.get("content").and_then(|v| v.as_str()))
            })
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

#[derive(Debug)]
struct CodexHttpError(String);

impl std::fmt::Display for CodexHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CodexHttpError {}

/// Wrap an internal failure for the HTTP layer. `Permanent` says sending the
/// same request again fails the same way: these come from local credentials,
/// configuration, and body rewriting, not from a flaky transport.
fn to_http_error(error: anyhow::Error) -> http_client::Error {
    http_client::Error::Permanent(Box::new(CodexHttpError(format!("{error:#}"))))
}

/// Insert the headers every Codex backend call carries for the ChatGPT
/// subscription: bearer token, workspace account id, client identity, and user
/// agent. Completion transports and the image tool share them.
pub(crate) fn insert_codex_headers(
    headers: &mut HeaderMap,
    auth: &crate::auth::CodexRequestAuth,
) -> anyhow::Result<()> {
    let bearer = HeaderValue::from_str(&format!("Bearer {}", auth.access_token))?;
    headers.insert(reqwest::header::AUTHORIZATION, bearer);
    let user_agent = HeaderValue::from_str(&format!(
        "zerostack/{} ({}; {})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    ))?;
    headers.insert(reqwest::header::USER_AGENT, user_agent);
    let account = HeaderValue::from_str(&auth.account_id)?;
    headers.insert(HeaderName::from_static("chatgpt-account-id"), account);
    headers.insert(
        HeaderName::from_static("originator"),
        HeaderValue::from_static("zerostack"),
    );
    Ok(())
}

/// Fresh header map for a Codex backend request.
pub(crate) fn codex_headers(auth: &crate::auth::CodexRequestAuth) -> anyhow::Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    insert_codex_headers(&mut headers, auth)?;
    Ok(headers)
}

impl HttpClientExt for CodexHttpClient {
    fn send(
        &self,
        req: http_client::Request<http_client::Bytes>,
    ) -> impl Future<Output = http_client::Result<http_client::Response<http_client::LazyBody>>>
    + Send
    + 'static {
        let this = self.clone();
        let (mut parts, body) = req.into_parts();
        async move {
            let body = this.prepare_request_body(&mut parts.headers, body).await?;
            let req = http_client::Request::from_parts(parts, body);
            this.inner.send(req).await
        }
    }

    fn send_multipart(
        &self,
        req: http_client::Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<http_client::Response<http_client::LazyBody>>>
    + Send
    + 'static {
        let this = self.clone();
        let (mut parts, body) = req.into_parts();
        async move {
            this.authorize_headers(&mut parts.headers).await?;
            let req = http_client::Request::from_parts(parts, body);
            this.inner.send_multipart(req).await
        }
    }

    fn send_streaming(
        &self,
        req: http_client::Request<http_client::Bytes>,
    ) -> impl Future<Output = http_client::Result<http_client::StreamingResponse>> + Send {
        let this = self.clone();
        let (mut parts, body) = req.into_parts();
        async move {
            let body = this.prepare_request_body(&mut parts.headers, body).await?;
            let req = http_client::Request::from_parts(parts, body);
            let mut response = this.inner.send_streaming(req).await?;
            response.headers_mut().insert(
                reqwest::header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream"),
            );
            Ok(response)
        }
    }
}

#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct TestClient {
    pub(crate) prompts: Arc<StdMutex<Vec<String>>>,
}

#[derive(Clone)]
pub enum AnyClient {
    OpenRouter(openai::OpenAI),
    OpenAI(OpenAiClient),
    OpenCodeGo(OpenCodeGoClient),
    Anthropic(anthropic::Anthropic),
    Gemini(gemini::Gemini),
    Ollama(ollama::Ollama),
    #[cfg(test)]
    Test(TestClient),
}

/// Extra OpenRouter request body params that pin a Claude model to the
/// Anthropic direct route, or `None` for any non-Claude model.
///
/// `cache_control` breakpoints (used for prompt caching) are only honored on
/// OpenRouter's Anthropic direct route; the Bedrock and Vertex routes silently
/// drop them. So for Claude models we force `provider.order = ["Anthropic"]`
/// (keeping `allow_fallbacks: true` so the request still succeeds if Anthropic
/// is momentarily unavailable). Every other OpenRouter model caches
/// automatically and is left untouched.
///
/// OpenRouter namespaces Claude under `anthropic/`, optionally with a leading
/// `~` marking a floating "-latest" alias (e.g. `~anthropic/claude-sonnet-latest`).
/// The `~` is part of the real slug, so strip it before matching.
pub(crate) fn openrouter_anthropic_routing(model_id: &str) -> Option<serde_json::Value> {
    let slug = model_id.strip_prefix('~').unwrap_or(model_id);
    slug.starts_with("anthropic/").then(|| {
        serde_json::json!({
            "provider": { "order": ["Anthropic"], "allow_fallbacks": true }
        })
    })
}

pub(crate) fn merge_extra_body(
    base: Option<serde_json::Value>,
    extra: Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    match (base, extra) {
        (Some(serde_json::Value::Object(mut b)), Some(serde_json::Value::Object(e))) => {
            b.extend(e);
            Some(serde_json::Value::Object(b))
        }
        (base, None) => base,
        (None, extra) => extra,
        (Some(_), extra) => extra,
    }
}

pub(crate) fn supported_reasoning_efforts(provider: &str, model: &str) -> Vec<String> {
    if let Some(levels) =
        crate::model_discovery::capabilities(provider, model).and_then(|caps| caps.efforts())
    {
        return levels;
    }
    fallback_efforts(provider, model)
        .iter()
        .map(|level| level.to_string())
        .collect()
}

fn fallback_efforts(provider: &str, model: &str) -> &'static [&'static str] {
    const STANDARD: &[&str] = &["minimal", "low", "medium", "high"];
    const GPT_5: &[&str] = &["none", "low", "medium", "high", "xhigh"];
    const GPT_56: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

    let provider = provider.trim().to_ascii_lowercase();
    let model = model.trim().to_ascii_lowercase();
    if provider == "demo-openai" && model == "zerostack-demo-random" {
        return STANDARD;
    }
    if provider == "opencode-go" {
        return opencode_go_reasoning_efforts(&model);
    }
    if provider != "openai" {
        return &[];
    }
    if model.starts_with("gpt-5.6-") {
        GPT_56
    } else if model.starts_with("gpt-5") {
        GPT_5
    } else if model.starts_with('o') {
        STANDARD
    } else {
        &[]
    }
}

fn opencode_go_reasoning_efforts(model: &str) -> &'static [&'static str] {
    const LOW_HIGH: &[&str] = &["low", "high"];
    const LOW_MEDIUM_HIGH: &[&str] = &["low", "medium", "high"];
    const LOW_HIGH_MAX: &[&str] = &["low", "high", "max"];
    const LOW_MEDIUM_XHIGH: &[&str] = &["low", "medium", "xhigh"];
    const HIGH_MAX: &[&str] = &["high", "max"];
    const NONE_LOW_HIGH: &[&str] = &["none", "low", "high"];
    const NONE_HIGH: &[&str] = &["none", "high"];
    const FULL: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
    const MUSE: &[&str] = &["minimal", "low", "medium", "high", "xhigh"];

    match model {
        "gpt-5.6-luna" | "gpt-6-luna" => FULL,
        "grok-4.5" | "step-5-preview-free" => LOW_MEDIUM_HIGH,
        "grok-4.6" | "grok-4.7" => &["low", "medium", "high", "xhigh"],
        "glm-5.2" | "deepseek-v4-pro" => HIGH_MAX,
        "glm-5.3"
        | "glm-5.3-flash"
        | "deepseek-flash"
        | "deepseek-v4-flash"
        | "deepseek-v4.1-flash"
        | "deepseek-v4-flash-vision-exp" => LOW_HIGH_MAX,
        "kimi-k3" => &["max"],
        "claude-haiku-5-5" => &["low", "medium", "high", "xhigh", "max"],
        "space-bunny" => &["low", "medium", "high", "xhigh", "max"],
        "qwen3.8-max" | "qwen3.8-flash" => LOW_MEDIUM_XHIGH,
        "hy3" => NONE_LOW_HIGH,
        "hy4-preview" => NONE_HIGH,
        "omen-alpha" => LOW_HIGH,
        "muse-spark-1.2-contributor" | "muse-spark-1.3-contributor" => MUSE,
        _ => &[],
    }
}

pub(crate) fn opencode_go_reasoning_params_for_model(
    model: &str,
    reasoning_enabled: bool,
    effort: Option<&str>,
) -> Option<serde_json::Value> {
    opencode_go_reasoning_params(opencode_go_api(model), model, reasoning_enabled, effort)
}

fn opencode_go_reasoning_params(
    api: OpenCodeGoApi,
    model: &str,
    reasoning_enabled: bool,
    effort: Option<&str>,
) -> Option<serde_json::Value> {
    if !reasoning_enabled {
        return (api == OpenCodeGoApi::Messages && model == "minimax-m3")
            .then(|| serde_json::json!({ "thinking": { "type": "disabled" } }));
    }
    let effort = effort.filter(|effort| opencode_go_reasoning_efforts(model).contains(effort));
    match api {
        OpenCodeGoApi::Completions => {
            effort.map(|effort| serde_json::json!({ "reasoning_effort": effort }))
        }
        OpenCodeGoApi::Responses => effort.map(|effort| {
            serde_json::json!({
                "reasoning": { "effort": effort }
            })
        }),
        OpenCodeGoApi::Messages => effort
            .map(|effort| serde_json::json!({ "effort": effort }))
            .or_else(|| {
                (model == "minimax-m3")
                    .then(|| serde_json::json!({ "thinking": { "type": "adaptive" } }))
            }),
    }
}

/// Whether this provider route can carry an audio part at all.
///
pub fn provider_carries_audio(provider: &str) -> bool {
    // The codex route is included because this tree patches its encoder: the
    // vendored rig-core sends inline `input_audio` on the Responses API.
    matches!(
        provider,
        "openai" | "opencode-go" | "openai-codex" | "codex"
    )
}

/// Audio container MIME types the Responses wire accepts in an `audio_url`.
///
/// The provider reads the MIME from the data URL and rejects the whole request
/// when it is not one of these: "Invalid audio URL. Expected a raw base64 data
/// URL with a supported audio MIME type." A FLAC or AAC recording therefore
/// fails every turn that replays it. This is the list models.dev publishes for
/// `gpt-6.3-astra`, the model the codex audio route was verified against.
pub const RESPONSES_AUDIO_MIMES: &[&str] = &[
    "audio/wav",
    "audio/mpeg",
    "audio/mp4",
    "audio/ogg",
    "audio/webm",
    "audio/pcm",
];

/// Whether this route carries audio as a data URL whose MIME the provider checks.
pub fn validates_audio_mime(provider: &str) -> bool {
    matches!(provider, "openai" | "openai-codex" | "codex")
}

pub fn supports_reasoning_effort(provider: &str, model: &str) -> bool {
    !supported_reasoning_efforts(provider, model).is_empty()
}

/// Normalize an effort to the value to send, or `None` when it is not an
/// effort identifier at all.
///
/// The catalog is the authority on which efforts a model accepts, so this function
/// only maps aliases and rejects nonsense. A value the catalog lists but this
/// crate has never heard of (`ultra`, `persistent`) passes through unchanged;
/// a closed allowlist here would reject what the provider advertises.
pub(crate) fn effort_for_request(effort: &str) -> Option<String> {
    let effort = effort.trim().to_ascii_lowercase();
    if let Some(canonical) = canonical_reasoning_effort(&effort) {
        return Some(canonical.to_string());
    }
    let valid = !effort.is_empty()
        && effort.len() <= 32
        && effort
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    valid.then_some(effort)
}

pub(crate) fn supports_reasoning_effort_value(provider: &str, model: &str, effort: &str) -> bool {
    let Some(effort) = effort_for_request(effort) else {
        return false;
    };
    supported_reasoning_efforts(provider, model).contains(&effort)
}

pub(crate) fn normalize_reasoning_effort_value(
    provider: &str,
    model: &str,
    effort: &str,
) -> Option<String> {
    let effort = effort_for_request(effort)?;
    supports_reasoning_effort_value(provider, model, &effort).then_some(effort)
}

fn canonical_reasoning_effort(effort: &str) -> Option<&'static str> {
    match effort {
        "off" | "none" => Some("none"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        // A capability, not a mode: the catalog lists it for models that take it.
        "persistent" => Some("persistent"),
        _ => None,
    }
}

impl AnyClient {
    #[allow(dead_code)]
    pub fn provider_name(&self) -> &'static str {
        match self {
            AnyClient::OpenRouter(_) => "openrouter",
            AnyClient::OpenAI(OpenAiClient::Codex(_)) => "openai-codex",
            AnyClient::OpenAI(OpenAiClient::DeepSeek(_)) => "deepseek",
            AnyClient::OpenAI(_) => "openai",
            AnyClient::OpenCodeGo(_) => "opencode-go",
            AnyClient::Anthropic(_) => "anthropic",
            AnyClient::Gemini(_) => "gemini",
            AnyClient::Ollama(_) => "ollama",
            #[cfg(test)]
            AnyClient::Test(_) => "test",
        }
    }

    pub fn completion_model(&self, name: impl Into<String>) -> AnyModel {
        let name = name.into();
        match self {
            AnyClient::OpenRouter(c) => {
                let extra = openrouter_anthropic_routing(&name);
                AnyModel::OpenRouter(c.chat(name).into(), extra)
            }
            AnyClient::OpenAI(c) => AnyModel::OpenAI(c.completion_model(name)),
            AnyClient::OpenCodeGo(c) => c.completion_model(name),
            AnyClient::Anthropic(c) => {
                AnyModel::Anthropic(cached_anthropic_model(c, name, "anthropic"))
            }
            AnyClient::Gemini(c) => AnyModel::Gemini(c.completion(name).into()),
            AnyClient::Ollama(c) => AnyModel::Ollama(c.native_completion(name).into()),
            #[cfg(test)]
            AnyClient::Test(c) => AnyModel::Test(c.clone()),
        }
    }

    pub async fn compress_messages(
        &self,
        model_name: &str,
        messages: &[SessionMessage],
        previous_summary: Option<&str>,
        instructions: Option<&str>,
    ) -> anyhow::Result<CompressionResult> {
        let prompt = compaction_prompt(messages, previous_summary, instructions);

        let model = self.completion_model(model_name.to_string());
        summarize_with_model(model, prompt).await
    }
}

pub struct CompressionResult {
    pub summary: String,
    pub provider_call: Option<crate::event::ProviderCall>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ModelEntry {
    pub id: String,
    pub display: String,
    pub context_length: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<crate::agent::model_caps::ModelCapabilities>,
    pub kind: Option<String>, // rig Model.r#type (often None)
}

impl ModelEntry {
    fn from_rig(m: &rig::model::listing::ModelInfo) -> Self {
        Self {
            id: m.id.clone(),
            display: m.display_name().to_string(),
            context_length: m.context_length,
            capabilities: None,
            kind: m.r#type.clone(),
        }
    }
}

/// Chat/completion model suitable as an agent (not embedding/image/audio/etc.)?
pub fn is_agent_model(m: &ModelEntry) -> bool {
    if let Some(t) = m.kind.as_deref() {
        let t = t.to_lowercase();
        if [
            "embed",
            "image",
            "audio",
            "video",
            "moderation",
            "rerank",
            "tts",
            "speech",
        ]
        .iter()
        .any(|k| t.contains(k))
        {
            return false;
        }
    }
    let id = m.id.to_lowercase();
    const DENY: &[&str] = &[
        "embedding",
        "embed-",
        "text-embedding",
        "gemini-embedding",
        "whisper",
        "transcribe",
        "tts",
        "-audio",
        "realtime",
        "speech",
        "dall-e",
        "gpt-image",
        "image-generation",
        "imagen",
        "sora",
        "veo",
        "moderation",
        "rerank",
        "aqa",
        "davinci-002",
        "babbage-002",
    ];
    !DENY.iter().any(|d| id.contains(d))
}

impl AnyClient {
    /// Built-in providers: rig's ModelListingClient.
    pub async fn list_models(&self) -> anyhow::Result<Vec<ModelEntry>> {
        let list = match self {
            AnyClient::OpenAI(OpenAiClient::Responses(c)) => c.list_models().await?,
            AnyClient::Anthropic(c) => c.list_models().await?,
            AnyClient::OpenRouter(c) => c.list_models().await?,
            AnyClient::Gemini(c) => c.list_models().await?,
            AnyClient::Ollama(c) => c.list_models().await?,
            // If any arm above does NOT impl ModelListingClient it won't compile —
            // move it down here to the manual fallback.
            AnyClient::OpenAI(OpenAiClient::Completions(c) | OpenAiClient::DeepSeek(c)) => {
                c.list_models().await?
            }
            AnyClient::OpenAI(OpenAiClient::Codex(_)) => {
                let auth = crate::auth::codex_request_auth().await?;
                return fetch_codex_models(&reqwest::Client::new(), OPENAI_CODEX_BASE_URL, &auth)
                    .await;
            }
            AnyClient::OpenCodeGo(c) => return c.list_models().await,
            #[cfg(test)]
            AnyClient::Test(_) => return Ok(Vec::new()),
        };
        Ok(list.iter().map(ModelEntry::from_rig).collect())
    }
}

async fn fetch_codex_models(
    http: &reqwest::Client,
    base: &str,
    auth: &crate::auth::CodexRequestAuth,
) -> anyhow::Result<Vec<ModelEntry>> {
    let body = http
        .get(format!(
            "{}/models?client_version={}",
            base.trim_end_matches('/'),
            env!("CARGO_PKG_VERSION")
        ))
        .bearer_auth(&auth.access_token)
        .header("chatgpt-account-id", &auth.account_id)
        .header(
            reqwest::header::USER_AGENT,
            concat!("zerostack/", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    parse_codex_models(&body)
}

pub(crate) fn parse_codex_models(body: &str) -> anyhow::Result<Vec<ModelEntry>> {
    #[derive(serde::Deserialize)]
    struct Response {
        models: Vec<Model>,
    }
    #[derive(serde::Deserialize)]
    struct Model {
        slug: String,
        display_name: Option<String>,
        #[serde(flatten)]
        capabilities: crate::agent::model_caps::ModelCapabilities,
        visibility: Option<String>,
        supported_in_api: Option<bool>,
    }
    Ok(serde_json::from_str::<Response>(body)?
        .models
        .into_iter()
        .filter(|model| {
            model.visibility.as_deref() != Some("hide") && model.supported_in_api != Some(false)
        })
        .map(|model| ModelEntry {
            display: model.display_name.unwrap_or_else(|| model.slug.clone()),
            id: model.slug,
            context_length: model
                .capabilities
                .context_window
                .and_then(|n| n.try_into().ok()),
            capabilities: Some(model.capabilities),
            kind: None,
        })
        .collect())
}

/// Custom / OpenAI-compatible gateway: best-effort GET {base}/models.
pub async fn list_models_manual(
    provider_name: &str,
    cli_key: Option<&str>,
    custom_providers: &std::collections::HashMap<String, CustomProviderConfig>,
    config_api_keys: Option<&std::collections::HashMap<String, String>>,
) -> anyhow::Result<Vec<ModelEntry>> {
    let config = resolve_provider_config(provider_name, custom_providers)?;
    let base = config
        .base_url
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no base_url"))?;
    let auth_api_keys = crate::auth::stored_api_keys().ok();
    let key = AuthResolver::new(config.kind)
        .with_cli_key(cli_key)
        .with_env_override(config.api_key_env.as_deref())
        .with_auth_keys(auth_api_keys.as_ref())
        .with_config_keys(config_api_keys)
        .with_custom_provider_name(Some(provider_name))
        .resolve()
        .ok();
    let custom = custom_providers.get(provider_name);
    let http = build_http_client(provider_name, config.danger_accept_invalid_certs, custom)?;
    let url = format!("{}/models", base.trim_end_matches('/'));
    let mut req = http.get(url);
    if let Some(k) = key.as_deref().filter(|k| !k.is_empty()) {
        req = req.bearer_auth(k);
    }
    #[derive(serde::Deserialize)]
    struct Resp {
        data: Vec<Item>,
    }
    #[derive(serde::Deserialize)]
    struct Item {
        id: String,
        #[serde(alias = "display_name")]
        name: Option<String>,
        #[serde(alias = "context_window")]
        context_length: Option<u32>,
        #[serde(rename = "type")]
        kind: Option<String>,
    }
    let resp: Resp = req.send().await?.error_for_status()?.json().await?;
    Ok(resp
        .data
        .into_iter()
        .map(|i| ModelEntry {
            display: i.name.unwrap_or_else(|| i.id.clone()),
            id: i.id,
            context_length: i.context_length,
            capabilities: None,
            kind: i.kind,
        })
        .collect())
}

async fn summarize_with_model(
    model: AnyModel,
    prompt: String,
) -> anyhow::Result<CompressionResult> {
    match model {
        AnyModel::OpenRouter(m, _) => run_summarizer(m, prompt).await,
        AnyModel::OpenAI(m) => match m {
            OpenAiModel::Responses(m) => run_summarizer(m, prompt).await,
            OpenAiModel::Completions(m) => run_summarizer(m, prompt).await,
            OpenAiModel::Codex(m) => run_summarizer(m, prompt).await,
            OpenAiModel::OpenCodeGoResponses(m, _) => run_summarizer(m, prompt).await,
            OpenAiModel::OpenCodeGoCompletions(m, _) => run_summarizer(m, prompt).await,
        },
        AnyModel::OpenCodeGoMessages(m, _) => run_summarizer(m, prompt).await,
        AnyModel::Anthropic(m) => run_summarizer(m, prompt).await,
        AnyModel::Gemini(m) => run_summarizer(m, prompt).await,
        AnyModel::Ollama(m) => run_summarizer(m, prompt).await,
        #[cfg(test)]
        AnyModel::Test(_) => Ok(CompressionResult {
            summary: prompt,
            provider_call: None,
        }),
    }
}

async fn run_summarizer<M>(model: M, prompt: String) -> anyhow::Result<CompressionResult>
where
    M: Into<rig::DynModel<rig::operation::Completion>>,
{
    let mut preamble = "You are a conversation summarizer.".to_string();
    if let Some(s) = crate::session::storage::load_suffix() {
        preamble.push_str("\n\n---\n\n");
        preamble.push_str(&s);
    }

    let agent = rig::agent::AgentBuilder::new(model)
        .preamble(&preamble)
        .build();

    let mut started = std::time::Instant::now();
    let mut stream = crate::provider::cache_trace::traced(
        agent
            .prompt(prompt.clone())
            .history(Vec::<Message>::new())
            .max_turns(1)
            .stream(),
    );

    let mut response = String::new();
    let mut provider_call = None;
    let mut retry_attempts = 0;
    use futures::StreamExt;
    while let Some(item) = stream.next().await {
        match item {
            Ok(rig::agent::MultiTurnStreamItem::StreamAssistantItem(
                rig::streaming::Item::Event(rig::streaming::StreamEvent::Text { text, .. }),
            )) => response.push_str(&text),
            Ok(rig::agent::MultiTurnStreamItem::CompletionCall(call)) => {
                provider_call = Some(crate::event::ProviderCall {
                    call_index: call.call_index,
                    usage: call.usage.into(),
                    duration_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
                });
            }
            Ok(rig::agent::MultiTurnStreamItem::FinalResponse(res)) => {
                response = res.output().to_string();
                break;
            }
            Err(e) => {
                if let Some(delay_ms) = runner::retry_delay_ms(retry_attempts, &e) {
                    retry_attempts = retry_attempts.saturating_add(1);
                    response.clear();
                    provider_call = None;
                    runner::sleep_for_retry(delay_ms).await;
                    started = std::time::Instant::now();
                    stream = crate::provider::cache_trace::traced(
                        agent
                            .prompt(prompt.clone())
                            .history(Vec::<Message>::new())
                            .max_turns(1)
                            .stream(),
                    );
                    continue;
                }
                return Err(anyhow::anyhow!("Compression failed: {}", e));
            }
            _ => {}
        }
    }

    if response.is_empty() {
        anyhow::bail!("Compression returned empty response");
    }

    Ok(CompressionResult {
        summary: response,
        provider_call,
    })
}

fn compaction_prompt(
    messages: &[SessionMessage],
    previous: Option<&str>,
    instructions: Option<&str>,
) -> String {
    // Session::compress also installs the summary as the first system message.
    let messages = match messages {
        [first, rest @ ..]
            if first.role == crate::session::MessageRole::System
                && Some(first.content.as_str()) == previous =>
        {
            rest
        }
        _ => messages,
    };
    format!(
        "{}\n\nPrevious summary:\n{}\n\nAdditional instructions: {}\n\nConversation to summarize:\n{}",
        prompt::COMPACTION_PROMPT,
        previous.unwrap_or("(none)"),
        instructions.unwrap_or("(none)"),
        serialize_conversation(messages)
    )
}

pub(crate) fn serialize_conversation(messages: &[SessionMessage]) -> String {
    let mut result = String::new();
    // Share a fixed excerpt budget among tool results. Short results leave
    // room for later ones; never shorten user instructions or assistant text.
    let mut remaining = 64 * 1024usize;
    let mut results = messages.iter().filter(|m| m.tool_result.is_some()).count();
    let mut seen = std::collections::HashSet::new();
    for msg in messages {
        let role_tag = match msg.role {
            crate::session::MessageRole::User => "User",
            crate::session::MessageRole::Assistant => "Assistant",
            crate::session::MessageRole::System => "System",
            crate::session::MessageRole::ToolCall => {
                if msg.tool_call.is_none() {
                    continue;
                }
                "ToolCall"
            }
            crate::session::MessageRole::ToolResult => {
                let Some(tool) = &msg.tool_result else {
                    continue;
                };
                let budget = (remaining / results).min(2048);
                results -= 1;
                let text = msg.content.as_str();
                if text.len() > 64 && !seen.insert(text) {
                    result.push_str(&format!(
                        "[ToolResult]: {} (repeated output)\n\n",
                        tool.name
                    ));
                } else if budget < 64 {
                    result.push_str(&format!("[ToolResult]: {} (output omitted)\n\n", tool.name));
                } else {
                    let excerpt =
                        crate::extras::truncate::truncate_middle(text, budget, "[...excerpt...]");
                    remaining -= excerpt.len();
                    result.push_str(&format!("[ToolResult]: {excerpt}\n\n"));
                }
                continue;
            }
            crate::session::MessageRole::SubagentToolCall => "SubagentToolCall",
        };
        result.push_str(&format!("[{}]: {}\n\n", role_tag, msg.content));
    }
    result
}

pub enum AnyModel {
    /// The second field carries provider-specific extra body params. For
    /// `anthropic/*` models routed via OpenRouter it pins `provider.order` to
    /// the Anthropic direct route, the only route that honors `cache_control`
    /// breakpoints (Bedrock/Vertex silently drop them). `None` for every other
    /// OpenRouter model, which caches automatically and needs no routing.
    OpenRouter(
        rig::DynModel<rig::operation::Completion>,
        Option<serde_json::Value>,
    ),
    OpenAI(OpenAiModel),
    OpenCodeGoMessages(rig::DynModel<rig::operation::Completion>, String),
    Anthropic(rig::DynModel<rig::operation::Completion>),
    Gemini(rig::DynModel<rig::operation::Completion>),
    Ollama(rig::DynModel<rig::operation::Completion>),
    #[cfg(test)]
    Test(TestClient),
}

#[derive(Clone)]
pub enum AnyAgent {
    OpenRouter(Agent),
    OpenAI(OpenAiAgent),
    Anthropic(Agent),
    Gemini(Agent),
    Ollama(Agent),
    #[cfg(test)]
    Test(TestAgent),
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestAgent {
    pub(crate) prompts: Arc<StdMutex<Vec<String>>>,
    pub(crate) sandbox: Sandbox,
}

impl AnyAgent {
    pub async fn run_print(
        &self,
        prompt: &str,
        max_turns: usize,
        pure_stdout: bool,
    ) -> anyhow::Result<runner::PrintRunResult> {
        match self {
            AnyAgent::OpenRouter(a) => runner::run_print(a, prompt, max_turns, pure_stdout).await,
            AnyAgent::OpenAI(a) => match a {
                OpenAiAgent::Responses(a) => {
                    runner::run_print(a, prompt, max_turns, pure_stdout).await
                }
                OpenAiAgent::Completions(a) => {
                    runner::run_print(a, prompt, max_turns, pure_stdout).await
                }
                OpenAiAgent::OpenCodeGoCompletions(a) => {
                    runner::run_print(a, prompt, max_turns, pure_stdout).await
                }
                OpenAiAgent::Codex(a, settings) => {
                    persistent::TURN
                        .scope(
                            settings.as_ref().map(persistent::Turn::new),
                            runner::run_print(a, prompt, max_turns, pure_stdout),
                        )
                        .await
                }
            },
            AnyAgent::Anthropic(a) => runner::run_print(a, prompt, max_turns, pure_stdout).await,
            AnyAgent::Gemini(a) => runner::run_print(a, prompt, max_turns, pure_stdout).await,
            AnyAgent::Ollama(a) => runner::run_print(a, prompt, max_turns, pure_stdout).await,
            #[cfg(test)]
            AnyAgent::Test(_) => Ok(runner::PrintRunResult {
                response: prompt.to_string(),
                reasoning: Vec::new(),
                usage: crate::event::TokenUsage::default(),
                context_usage: crate::event::TokenUsage::default(),
                provider_calls: Vec::new(),
            }),
        }
    }

    #[cfg(feature = "subagents")]
    pub async fn run_subagent(
        &self,
        prompt: &str,
        max_turns: usize,
        event_tx: Option<&mpsc::Sender<AgentEvent>>,
        limits: Option<runner::SubagentLimits>,
    ) -> anyhow::Result<String> {
        match self {
            AnyAgent::OpenRouter(a) => {
                runner::run_subagent(a, prompt, max_turns, event_tx, limits).await
            }
            AnyAgent::OpenAI(a) => match a {
                OpenAiAgent::Responses(a) => {
                    runner::run_subagent(a, prompt, max_turns, event_tx, limits).await
                }
                OpenAiAgent::Completions(a) => {
                    runner::run_subagent(a, prompt, max_turns, event_tx, limits).await
                }
                OpenAiAgent::OpenCodeGoCompletions(a) => {
                    runner::run_subagent(a, prompt, max_turns, event_tx, limits).await
                }
                OpenAiAgent::Codex(a, _) => {
                    runner::run_subagent(a, prompt, max_turns, event_tx, limits).await
                }
            },
            AnyAgent::Anthropic(a) => {
                runner::run_subagent(a, prompt, max_turns, event_tx, limits).await
            }
            AnyAgent::Gemini(a) => {
                runner::run_subagent(a, prompt, max_turns, event_tx, limits).await
            }
            AnyAgent::Ollama(a) => {
                runner::run_subagent(a, prompt, max_turns, event_tx, limits).await
            }
            #[cfg(test)]
            AnyAgent::Test(_) => Ok(prompt.to_string()),
        }
    }

    pub fn new_turn(&self) -> Option<persistent::Turn> {
        match self {
            AnyAgent::OpenAI(OpenAiAgent::Codex(_, Some(settings))) => {
                Some(persistent::Turn::new(settings))
            }
            _ => None,
        }
    }

    pub fn spawn_runner(self, prompt: String, history: Vec<Message>) -> AgentRunner {
        let turn = self.new_turn();
        self.spawn_in_turn(prompt, history, turn)
    }

    pub fn spawn_in_turn(
        self,
        prompt: String,
        history: Vec<Message>,
        turn: Option<persistent::Turn>,
    ) -> AgentRunner {
        match self {
            AnyAgent::OpenRouter(a) => runner::spawn_agent(a, prompt, history),
            AnyAgent::OpenAI(a) => match a {
                OpenAiAgent::Responses(a) => runner::spawn_agent(a, prompt, history),
                OpenAiAgent::Completions(a) => runner::spawn_agent(a, prompt, history),
                OpenAiAgent::OpenCodeGoCompletions(a) => runner::spawn_agent(a, prompt, history),
                OpenAiAgent::Codex(a, _) => runner::spawn_agent_in_turn(a, prompt, history, turn),
            },
            AnyAgent::Anthropic(a) => runner::spawn_agent(a, prompt, history),
            AnyAgent::Gemini(a) => runner::spawn_agent(a, prompt, history),
            AnyAgent::Ollama(a) => runner::spawn_agent(a, prompt, history),
            #[cfg(test)]
            AnyAgent::Test(a) => a.spawn_runner(prompt),
        }
    }
}

/// Expands a value that is exactly "${VAR}" to the environment variable's value;
/// any other format is returned as-is. Only whole-string `${VAR}` is supported
/// (the common, safe case) rather than arbitrary interpolation.
pub(crate) fn expand_env(value: &str) -> anyhow::Result<String> {
    if let Some(var) = value.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        std::env::var(var).map_err(|_| {
            anyhow::anyhow!(
                "Environment variable '{var}' (referenced in a custom provider header) is not set"
            )
        })
    } else {
        Ok(value.to_string())
    }
}

/// Builds a shared reqwest client, combining:
/// - `danger_accept_invalid_certs` (from #62; the TLS toggle shared by all providers)
/// - a custom provider's `headers` (values support `${ENV_VAR}` expansion) and `timeout_secs`
///
/// When the provider is not custom (`custom == None`) and TLS is not disabled,
/// the resulting client is equivalent to `reqwest::Client::default()`, so the
/// behavior of existing providers is unchanged.
pub(crate) fn build_http_client(
    provider_name: &str,
    danger_accept_invalid_certs: bool,
    custom: Option<&CustomProviderConfig>,
) -> anyhow::Result<reqwest::Client> {
    // Disable connection pooling. Local LLM servers (notably llama.cpp's
    // cpp-httplib) close idle keep-alive connections far faster than
    // reqwest's default 90s pool_idle_timeout, leaving stale half-closed
    // sockets in the pool. Reusing one of those manifests as
    // "error sending request" with no corresponding entry server-side
    // because no request actually reaches the server. TCP setup time is
    // negligible compared to inference time, so fresh connections per
    // request are a strict win for this workload.
    let mut builder = reqwest::Client::builder().pool_max_idle_per_host(0);

    if let Some(cfg) = custom {
        if !cfg.headers.is_empty() {
            let mut headers = HeaderMap::new();
            for (name, raw_value) in &cfg.headers {
                let value = expand_env(raw_value)?;
                let header_name = HeaderName::from_bytes(name.as_bytes())
                    .map_err(|e| anyhow::anyhow!("Invalid header name '{name}': {e}"))?;
                let header_value = HeaderValue::from_str(&value)
                    .map_err(|e| anyhow::anyhow!("Invalid value for header '{name}': {e}"))?;
                headers.insert(header_name, header_value);
            }
            builder = builder.default_headers(headers);
        }
        if let Some(secs) = cfg.timeout_secs {
            builder = builder.timeout(Duration::from_secs(secs));
        }
    }

    if danger_accept_invalid_certs {
        tracing::warn!(
            "TLS certificate verification DISABLED for provider '{}' \
             (danger_accept_invalid_certs = true). Connections are vulnerable to MITM.",
            provider_name
        );
        builder = builder.danger_accept_invalid_certs(true);
    }

    builder.build().map_err(Into::into)
}

/// Determines which API style the OpenAI family should use:
/// if `api_style` is set explicitly, honor it; otherwise default to Completions
/// when a base_url is present (i.e. a compatible gateway) and Responses when it
/// is absent (i.e. real api.openai.com).
pub(crate) fn resolve_api_style(
    base_url: Option<&str>,
    custom: Option<&CustomProviderConfig>,
) -> ApiStyle {
    custom.and_then(|c| c.api_style).unwrap_or({
        if base_url.is_some() {
            ApiStyle::Completions
        } else {
            ApiStyle::Responses
        }
    })
}

/// Builds an OpenAI-family client (Responses or Completions) using the
/// already-constructed shared http_client.
fn build_openai_client(
    key: &str,
    base_url: Option<&str>,
    custom: Option<&CustomProviderConfig>,
    http_client: reqwest::Client,
) -> anyhow::Result<OpenAiClient> {
    let style = resolve_api_style(base_url, custom);

    let mut config = openai::OpenAIConfig::new(key);
    if let Some(url) = base_url {
        config = config.with_base_url(url);
    }
    let client = config.connect(rig::http_client::ReqwestClient::from(http_client));
    Ok(match style {
        ApiStyle::Responses => OpenAiClient::Responses(client),
        ApiStyle::Completions => OpenAiClient::Completions(client),
    })
}

pub fn create_client(
    provider_name: &str,
    api_key: Option<&str>,
    custom_providers: &HashMap<String, CustomProviderConfig>,
    config_api_keys: Option<&HashMap<String, String>>,
    session_id: Option<&str>,
) -> anyhow::Result<AnyClient> {
    create_client_inner(
        provider_name,
        api_key,
        custom_providers,
        config_api_keys,
        session_id,
        false,
    )
}

pub fn create_client_allow_missing_api_key(
    provider_name: &str,
    api_key: Option<&str>,
    custom_providers: &HashMap<String, CustomProviderConfig>,
    config_api_keys: Option<&HashMap<String, String>>,
    session_id: Option<&str>,
) -> anyhow::Result<AnyClient> {
    create_client_inner(
        provider_name,
        api_key,
        custom_providers,
        config_api_keys,
        session_id,
        true,
    )
}

fn create_client_inner(
    provider_name: &str,
    api_key: Option<&str>,
    custom_providers: &HashMap<String, CustomProviderConfig>,
    config_api_keys: Option<&HashMap<String, String>>,
    session_id: Option<&str>,
    allow_missing_api_key: bool,
) -> anyhow::Result<AnyClient> {
    let config = resolve_provider_config(provider_name, custom_providers)?;
    let base_url = resolve_base_url(&config);

    if config.kind == ProviderKind::OpenAICodex {
        let custom = custom_providers.get(provider_name);
        let http_client =
            build_http_client(provider_name, config.danger_accept_invalid_certs, custom)?;
        return Ok(AnyClient::OpenAI(build_codex_client(
            http_client,
            session_id,
        )?));
    }

    let auth_api_keys = crate::auth::stored_api_keys().ok();
    if config.kind == ProviderKind::OpenCodeGo
        && api_key.is_none()
        && crate::auth::opencode::configured()?
    {
        let custom = custom_providers.get(provider_name);
        let http_client =
            build_http_client(provider_name, config.danger_accept_invalid_certs, custom)?;
        return Ok(AnyClient::OpenCodeGo(build_opencode_go_client_inner(
            "dynamic-opencode-auth",
            None,
            http_client,
            session_id,
            true,
        )?));
    }
    let resolver = AuthResolver::new(config.kind)
        .with_cli_key(api_key)
        .with_env_override(config.api_key_env.as_deref())
        .with_auth_keys(auth_api_keys.as_ref())
        .with_config_keys(config_api_keys)
        .with_custom_provider_name(Some(provider_name));
    let key = match resolver.resolve() {
        Ok(key) => key,
        Err(err) if allow_missing_api_key && err.to_string().starts_with("No API key found.") => {
            tracing::warn!(
                "starting without API key for provider '{}': {}",
                provider_name,
                err
            );
            "missing-api-key".to_string()
        }
        Err(err) => return Err(err),
    };

    match config.kind {
        ProviderKind::OpenAI => {
            let custom = custom_providers.get(provider_name);
            let http_client =
                build_http_client(provider_name, config.danger_accept_invalid_certs, custom)?;
            Ok(AnyClient::OpenAI(build_openai_client(
                &key,
                base_url.as_deref(),
                custom,
                http_client,
            )?))
        }
        ProviderKind::DeepSeek => {
            let custom = custom_providers.get(provider_name);
            let http_client =
                build_http_client(provider_name, config.danger_accept_invalid_certs, custom)?;
            let client = openai::OpenAIConfig::new(key.as_str())
                .with_base_url(base_url.as_deref().unwrap_or(DEEPSEEK_BASE_URL))
                .connect(rig::http_client::ReqwestClient::from(http_client));
            Ok(AnyClient::OpenAI(OpenAiClient::DeepSeek(client)))
        }
        ProviderKind::OpenCodeGo => {
            let custom = custom_providers.get(provider_name);
            let http_client =
                build_http_client(provider_name, config.danger_accept_invalid_certs, custom)?;
            Ok(AnyClient::OpenCodeGo(build_opencode_go_client(
                &key,
                base_url.as_deref(),
                http_client,
                session_id,
            )?))
        }
        ProviderKind::Anthropic => build_anthropic_client(&key, base_url.as_deref()),
        ProviderKind::Gemini => build_gemini_client(&key, base_url.as_deref()),
        ProviderKind::Ollama => build_ollama_client(&key, base_url.as_deref()),
        ProviderKind::OpenRouter => build_openrouter_client(&key, base_url.as_deref()),
        ProviderKind::OpenAICodex => unreachable!("handled before static API-key resolution"),
    }
}

fn build_codex_client(
    http_client: reqwest::Client,
    prompt_cache_key: Option<&str>,
) -> anyhow::Result<OpenAiClient> {
    let client = openai::OpenAIConfig::new("dynamic-codex-auth")
        .with_base_url(OPENAI_CODEX_BASE_URL)
        .connect(CodexHttpClient::new(
            http_client,
            prompt_cache_key.map(ToOwned::to_owned),
        ));
    Ok(OpenAiClient::Codex(client))
}

fn build_opencode_go_client(
    key: &str,
    base_url: Option<&str>,
    http_client: reqwest::Client,
    session_id: Option<&str>,
) -> anyhow::Result<OpenCodeGoClient> {
    build_opencode_go_client_inner(key, base_url, http_client, session_id, false)
}

fn build_opencode_go_client_inner(
    key: &str,
    base_url: Option<&str>,
    http_client: reqwest::Client,
    session_id: Option<&str>,
    oauth: bool,
) -> anyhow::Result<OpenCodeGoClient> {
    let session_id = session_id
        .filter(|id| !id.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut headers = HeaderMap::new();
    headers.insert("x-opencode-session", HeaderValue::from_str(&session_id)?);
    headers.insert(
        reqwest::header::USER_AGENT,
        HeaderValue::from_static(concat!("zerostack/", env!("CARGO_PKG_VERSION"))),
    );
    let openai_base_url = base_url
        .unwrap_or(OPENCODE_GO_BASE_URL)
        .trim_end_matches('/');
    let messages_base_url = openai_base_url
        .strip_suffix("/v1")
        .unwrap_or(openai_base_url);
    let transport = OpenCodeGoHttpClient {
        inner: http_client.clone().into(),
        headers: headers.clone(),
        patch_reasoning: false,
        oauth_config: oauth.then(|| std::sync::Arc::new(tokio::sync::Mutex::new(None))),
    };
    Ok(OpenCodeGoClient {
        models_url: format!("{openai_base_url}/models"),
        http_client,
        api_key: key.to_string(),
        headers,
        oauth,
        completions: openai::OpenAIConfig::new(key)
            .with_base_url(openai_base_url)
            .connect(OpenCodeGoHttpClient {
                patch_reasoning: true,
                ..transport.clone()
            }),
        responses: openai::OpenAIConfig::new(key)
            .with_base_url(openai_base_url)
            .connect(transport.clone()),
        messages: anthropic::AnthropicConfig::new(key)
            .with_base_url(messages_base_url)
            .connect(transport),
    })
}

/// The Messages API requires `max_tokens`; rig refuses a request without one.
/// A model whose catalog entry has no published output limit falls back to the
/// 32k opencode uses for the same case, never to a smaller cap.
const ANTHROPIC_MAX_TOKENS_FALLBACK: u64 = 32_000;

fn cached_anthropic_model(
    client: &anthropic::Anthropic,
    name: String,
    provider: &str,
) -> rig::DynModel<rig::operation::Completion> {
    let mut model = client.completion(name.clone());
    model.wire = model.wire.with_prompt_caching();
    let published = crate::models_catalog::output_limit(provider, &name);
    model.wire.default_max_tokens = Some(
        published
            .into_iter()
            .chain(model.wire.default_max_tokens)
            .max()
            .unwrap_or(ANTHROPIC_MAX_TOKENS_FALLBACK),
    );
    model.into()
}

fn build_anthropic_client(key: &str, base_url: Option<&str>) -> anyhow::Result<AnyClient> {
    let mut config = anthropic::AnthropicConfig::new(key);
    if let Some(url) = base_url {
        config = config.with_base_url(url);
    }
    Ok(AnyClient::Anthropic(config.client()))
}

fn build_gemini_client(key: &str, base_url: Option<&str>) -> anyhow::Result<AnyClient> {
    let mut config = gemini::GeminiConfig::new(key);
    if let Some(url) = base_url {
        config = config.with_base_url(url);
    }
    Ok(AnyClient::Gemini(config.client()))
}

fn build_ollama_client(key: &str, base_url: Option<&str>) -> anyhow::Result<AnyClient> {
    let mut config = ollama::OllamaConfig::new().with_api_key(key);
    if let Some(url) = base_url {
        config = config.with_base_url(url);
    }
    Ok(AnyClient::Ollama(config.client()))
}

fn build_openrouter_client(key: &str, base_url: Option<&str>) -> anyhow::Result<AnyClient> {
    let mut config = openai::OpenAIConfig::with_key(&openai::wire::OPENROUTER, key);
    if let Some(url) = base_url {
        config = config.with_base_url(url);
    }
    let mut headers = HeaderMap::new();
    headers.insert("x-openrouter-title", HeaderValue::from_static("zerostack"));
    headers.insert(
        "http-referer",
        HeaderValue::from_static("https://github.com/gi-dellav/zerostack"),
    );
    headers.insert(
        "x-openrouter-categories",
        HeaderValue::from_static("cli-agent,coding"),
    );
    let http = reqwest::Client::builder()
        .default_headers(headers)
        .build()?;
    Ok(AnyClient::OpenRouter(
        config.connect(rig::http_client::ReqwestClient::from(http)),
    ))
}

fn openai_reasoning_params(effort: Option<&str>) -> Option<serde_json::Value> {
    effort
        .and_then(effort_for_request)
        .map(|effort| serde_json::json!({ "reasoning": { "effort": effort } }))
}

/// Session changes override startup CLI/config settings and extra_body.
/// Standard mode omits the field, as the Codex client does for the default tier.
fn codex_request_params(
    cli: &Cli,
    cfg: &Config,
    service_tier: Option<crate::config::ServiceTier>,
    reasoning_effort: Option<&str>,
    extra_body: Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    let params = merge_extra_body(openai_reasoning_params(reasoning_effort), extra_body);
    let Some(tier) = service_tier.or(cli.service_tier).or(cfg.service_tier) else {
        return params;
    };
    let mut params = params
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    match tier {
        crate::config::ServiceTier::Fast => {
            params.insert("service_tier".to_string(), serde_json::json!("priority"));
        }
        crate::config::ServiceTier::Standard => {
            params.remove("service_tier");
        }
    }
    Some(serde_json::Value::Object(params))
}

/// Builds an OpenAiModel (Responses / Completions) into the matching OpenAiAgent.
#[allow(clippy::too_many_arguments)]
async fn build_openai_agent(
    model: OpenAiModel,
    cli: &Cli,
    cfg: &Config,
    context: &ContextFiles,
    permission: Option<PermCheck>,
    ask_tx: Option<AskSender>,
    sandbox: Sandbox,
    reasoning_enabled: bool,
    reasoning_effort: Option<&str>,
    temperature: Option<f64>,
    extra_body: Option<serde_json::Value>,
    service_tier: Option<crate::config::ServiceTier>,
    #[cfg(feature = "mcp")] mcp_manager: Option<&McpClientManager>,
) -> OpenAiAgent {
    match model {
        OpenAiModel::Responses(m) => OpenAiAgent::Responses(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Responses,
                crate::agent::tools::ImageRoute::Unsupported,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox,
                reasoning_enabled,
                temperature,
                merge_extra_body(
                    openai_reasoning_params(reasoning_effort),
                    extra_body.clone(),
                ),
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
        OpenAiModel::Completions(m) => OpenAiAgent::Completions(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Unsupported,
                crate::agent::tools::ImageRoute::Unsupported,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox,
                reasoning_enabled,
                temperature,
                merge_extra_body(
                    openai_reasoning_params(reasoning_effort),
                    extra_body.clone(),
                ),
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
        OpenAiModel::Codex(m) => OpenAiAgent::Codex(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Codex,
                crate::agent::tools::ImageRoute::Codex,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox,
                reasoning_enabled,
                temperature,
                codex_request_params(cli, cfg, service_tier, reasoning_effort, extra_body),
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
            (reasoning_effort == Some("persistent") && cli.subagent_parent_session.is_none())
                .then(|| cfg.persistent.clone().unwrap_or_default()),
        ),
        OpenAiModel::OpenCodeGoResponses(m, model) => OpenAiAgent::Responses(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Unsupported,
                crate::agent::tools::ImageRoute::Unsupported,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox,
                reasoning_enabled,
                temperature,
                merge_extra_body(
                    opencode_go_reasoning_params(
                        OpenCodeGoApi::Responses,
                        &model,
                        reasoning_enabled,
                        reasoning_effort,
                    ),
                    extra_body,
                ),
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
        OpenAiModel::OpenCodeGoCompletions(m, model) => OpenAiAgent::OpenCodeGoCompletions(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Unsupported,
                crate::agent::tools::ImageRoute::Unsupported,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox,
                reasoning_enabled,
                temperature,
                merge_extra_body(
                    opencode_go_reasoning_params(
                        OpenCodeGoApi::Completions,
                        &model,
                        reasoning_enabled,
                        reasoning_effort,
                    ),
                    extra_body,
                ),
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn build_agent(
    model: AnyModel,
    cli: &Cli,
    cfg: &Config,
    context: &ContextFiles,
    permission: Option<PermCheck>,
    ask_tx: Option<AskSender>,
    sandbox: Sandbox,
    reasoning_enabled: bool,
    reasoning_effort: Option<&str>,
    temperature: Option<f64>,
    extra_body: Option<serde_json::Value>,
    service_tier: Option<crate::config::ServiceTier>,
    #[cfg(feature = "mcp")] mcp_manager: Option<&McpClientManager>,
) -> AnyAgent {
    match model {
        AnyModel::OpenRouter(m, routing) => AnyAgent::OpenRouter(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Unsupported,
                crate::agent::tools::ImageRoute::Unsupported,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox.clone(),
                reasoning_enabled,
                temperature,
                merge_extra_body(routing, extra_body),
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
        AnyModel::OpenAI(m) => AnyAgent::OpenAI(
            build_openai_agent(
                m,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox.clone(),
                reasoning_enabled,
                reasoning_effort,
                temperature,
                extra_body,
                service_tier,
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
        AnyModel::OpenCodeGoMessages(m, model) => AnyAgent::Anthropic(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Unsupported,
                crate::agent::tools::ImageRoute::Unsupported,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox.clone(),
                reasoning_enabled,
                temperature,
                merge_extra_body(
                    opencode_go_reasoning_params(
                        OpenCodeGoApi::Messages,
                        &model,
                        reasoning_enabled,
                        reasoning_effort,
                    ),
                    extra_body,
                ),
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
        AnyModel::Anthropic(m) => AnyAgent::Anthropic(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Unsupported,
                crate::agent::tools::ImageRoute::Unsupported,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox.clone(),
                reasoning_enabled,
                temperature,
                extra_body,
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
        AnyModel::Gemini(m) => AnyAgent::Gemini(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Unsupported,
                crate::agent::tools::ImageRoute::Unsupported,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox.clone(),
                reasoning_enabled,
                temperature,
                extra_body,
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
        AnyModel::Ollama(m) => AnyAgent::Ollama(
            builder::build_agent_inner(
                m,
                crate::agent::tools::read::AudioRoute::Unsupported,
                crate::agent::tools::ImageRoute::Unsupported,
                cli,
                cfg,
                context,
                permission,
                ask_tx,
                sandbox.clone(),
                reasoning_enabled,
                temperature,
                extra_body,
                #[cfg(feature = "mcp")]
                mcp_manager,
            )
            .await,
        ),
        #[cfg(test)]
        AnyModel::Test(c) => AnyAgent::Test(TestAgent {
            prompts: c.prompts,
            sandbox,
        }),
    }
}

#[cfg(test)]
impl TestAgent {
    fn spawn_runner(self, prompt: String) -> AgentRunner {
        let (event_tx, event_rx) = mpsc::channel::<AgentEvent>(32);
        let join = tokio::spawn(async move {
            self.prompts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(prompt.clone());
            if prompt == "sleep" {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let _ = event_tx
                    .send(AgentEvent::ToolCall {
                        id: CompactString::new("test-tool-call"),
                        call_id: None,
                        name: CompactString::new("bash"),
                        args: serde_json::json!({ "command": "bash -c 'sleep 500'" }),
                        reasoning: Vec::new(),
                    })
                    .await;
                let _ = self.sandbox.output_command("bash -c 'sleep 500'").await;
            }
            if prompt == "activity" {
                for (id, name, args, output, is_error) in [
                    (
                        "read-a",
                        "read",
                        serde_json::json!({"path":"file.rs"}),
                        "contents",
                        false,
                    ),
                    (
                        "bash-b",
                        "bash",
                        serde_json::json!({"command":"cargo test"}),
                        "test failed",
                        true,
                    ),
                ] {
                    let _ = event_tx
                        .send(AgentEvent::ToolCall {
                            id: id.into(),
                            call_id: None,
                            name: name.into(),
                            args,
                            reasoning: Vec::new(),
                        })
                        .await;
                    let _ = event_tx
                        .send(AgentEvent::ToolResult {
                            id: id.into(),
                            call_id: None,
                            name: name.into(),
                            output: output.into(),
                            media: Vec::new(),
                            loaded_context: Vec::new(),
                            duration_ms: 1,
                            display_artifact: None,
                            is_error,
                        })
                        .await;
                }
            }
            if prompt == "error" {
                let _ = event_tx
                    .send(AgentEvent::Error {
                        message: CompactString::new("test provider error"),
                        reasoning: Vec::new(),
                    })
                    .await;
                return;
            }
            let _ = event_tx
                .send(AgentEvent::Done {
                    response: CompactString::new(format!("received {prompt}")),
                    usage: crate::event::TokenUsage {
                        input_tokens: 1,
                        output_tokens: 1,
                        ..Default::default()
                    },
                    context_usage: crate::event::TokenUsage {
                        input_tokens: 1,
                        output_tokens: 1,
                        ..Default::default()
                    },
                    reasoning: Vec::new(),
                })
                .await;
        });
        AgentRunner {
            event_rx,
            abort_handle: join.abort_handle(),
        }
    }
}

#[cfg(test)]
mod opencode_go_tests;

#[cfg(test)]
mod tests {
    use super::{
        OpenCodeGoApi, OpenCodeGoHttpClient, effort_for_request, ensure_codex_instructions,
        normalize_reasoning_effort_value, openai_reasoning_params, opencode_go_api,
        opencode_go_reasoning_params, openrouter_anthropic_routing, parse_opencode_go_models,
        supported_reasoning_efforts,
    };
    use bytes::Bytes;
    use serde_json::json;

    #[test]
    fn codex_preamble_precedes_replay_and_is_not_duplicated() {
        let preamble = crate::agent::builder::build_static_preamble();
        let req = json!({"instructions":preamble,"input":[{"role":"user","content":"task"}]});
        let bytes = ensure_codex_instructions(Bytes::from(req.to_string()), None).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["input"][0]["role"], "developer");
        assert_eq!(v["input"][0]["content"][0]["text"], preamble);
        assert_eq!(v["input"][1], req["input"][0]);
        assert!(v["instructions"].as_str().unwrap().len() < 50);
    }

    #[test]
    fn changing_deadline_preserves_history_including_tool_outputs() {
        let history = vec![
            json!({"role":"user","content":"task"}),
            json!({"type":"function_call_output","output":"done"}),
        ];
        let mut a = history.clone();
        let mut b = history.clone();
        super::insert_effort_guidance(&mut a, Some("stable".into()), Some(("first".into(), None)));
        super::insert_effort_guidance(
            &mut b,
            Some("stable".into()),
            Some(("second".into(), Some("renewal".into()))),
        );
        assert_eq!(a[..3], b[..3]);
        assert_eq!(a[1..3], history);
        assert_eq!(a[3]["content"][0]["text"], "first");
        assert_eq!(b[3]["content"][0]["text"], "second");
        assert_eq!(b[4]["content"][0]["text"], "renewal");
    }

    #[test]
    fn compaction_excerpts_only_tool_outputs_and_includes_summary_once() {
        use crate::session::{MessageRole, Session};
        let mut s = Session::new("openai", "model", 128000);
        s.add_message(MessageRole::System, "prior handoff");
        let user = "{instructions}".repeat(500);
        s.add_message(MessageRole::User, &user);
        for n in 0..100 {
            s.add_tool_result("bash", &format!("start {n} {} end {n}", "界".repeat(900)));
        }
        s.add_tool_result("bash", &format!("start 99 {} end 99", "界".repeat(900)));
        let prompt = super::compaction_prompt(&s.messages, Some("prior handoff"), Some("focus"));
        assert_eq!(prompt.matches("prior handoff").count(), 1);
        assert!(prompt.contains(&user));
        assert!(prompt.contains("start 0") && prompt.contains("end 99"));
        assert!(prompt.contains("repeated output"));
        assert!(prompt.len() < 76000);
        assert!(s.messages[2].content.len() > 2600);
    }

    #[test]
    fn a_catalog_effort_the_crate_does_not_know_still_travels() {
        // `ultra` is advertised by several models and named nowhere in this
        // crate. A closed allowlist here would reject what the provider
        // advertises, which is the same mistake as gating a catalog fact with a
        // hardcoded switch.
        assert_eq!(effort_for_request("ultra"), Some("ultra".to_string()));
        assert_eq!(
            effort_for_request("persistent"),
            Some("persistent".to_string())
        );
        assert_eq!(
            openai_reasoning_params(Some("ultra")),
            Some(json!({ "reasoning": { "effort": "ultra" } }))
        );
    }

    #[test]
    fn aliases_are_canonicalized_and_junk_is_rejected() {
        assert_eq!(effort_for_request("OFF"), Some("none".to_string()));
        assert_eq!(effort_for_request(" High "), Some("high".to_string()));
        assert_eq!(effort_for_request("xhigh"), Some("xhigh".to_string()));
        assert_eq!(effort_for_request(""), None);
        assert_eq!(effort_for_request("not an effort!"), None);
        assert_eq!(openai_reasoning_params(Some("two words")), None);
    }

    #[test]
    fn codex_service_tier_config_is_typed_and_optional() {
        use crate::config::{Config, ServiceTier};

        assert_eq!(
            serde_json::from_value::<Config>(json!({}))
                .unwrap()
                .service_tier,
            None
        );
        for (name, tier) in [
            ("standard", ServiceTier::Standard),
            ("fast", ServiceTier::Fast),
        ] {
            let cfg: Config = serde_json::from_value(json!({"service_tier": name})).unwrap();
            assert_eq!(cfg.service_tier, Some(tier));
            assert_eq!(serde_json::to_value(&cfg).unwrap()["service_tier"], name);
            let cfg: Config = toml::from_str(&format!("service_tier = \"{name}\"\n")).unwrap();
            assert_eq!(cfg.service_tier, Some(tier));
        }
        assert!(serde_json::from_value::<Config>(json!({"service_tier": "invalid"})).is_err());
        assert!(toml::from_str::<Config>("service_tier = \"invalid\"").is_err());
    }

    #[tokio::test]
    async fn codex_turn_budget_is_separate_from_standing_instructions() {
        use crate::agent::persistent::{Settings, TURN, Turn};
        crate::model_discovery::seed_test_discovery();
        let request = |effort: &str| {
            let mut body = json!({"model":"test-discovered", "reasoning":{"effort":effort}, "input":[{"role":"user","content":"Ask"}]});
            super::resolve_codex_effort(body.as_object_mut().unwrap());
            body
        };
        let mut budget = Settings::default().budget();
        budget.started_at = std::time::UNIX_EPOCH;
        TURN.scope(Some(Turn::from_budget(budget)), async {
            let body = request("persistent");
            assert_eq!(body["reasoning"]["effort"], "disabled");
            assert_eq!(body["input"][0]["role"], "developer");
            assert_eq!(
                super::input_item_text(&body["input"][1]).unwrap(),
                "<developer_instructions>Track time.</developer_instructions>"
            );
            assert_eq!(body["input"][2]["role"], "user");
            assert_eq!(
                super::input_item_text(&body["input"][3]).unwrap(),
                "Finish by 1970-01-01 01:00:00 UTC."
            );
            assert_eq!(request("high")["input"].as_array().unwrap().len(), 1);
        })
        .await;
        assert_eq!(request("persistent")["input"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn codex_request_uses_discovered_instructions_and_multi_agent_effort() {
        crate::model_discovery::seed_test_discovery();
        for (choice, task, expected, message) in [
            (
                "persistent",
                false,
                "disabled",
                Some("<persistent_mode>\nContinue work.\n</persistent_mode>"),
            ),
            ("ultra", true, "high", Some("Delegate independent work.")),
            ("ultra", false, "high", None),
            ("high", true, "high", None),
        ] {
            let tools = if task {
                json!([{"type":"function","name":"task"}])
            } else {
                json!([])
            };
            let params = json!({"model":"test-discovered", "reasoning":{"effort":choice}, "tools":tools, "input":[{"role":"user","content":"Ask"}]});
            let patched = ensure_codex_instructions(Bytes::from(params.to_string()), None).unwrap();
            let body: serde_json::Value = serde_json::from_slice(&patched).unwrap();
            assert_eq!(body["reasoning"]["effort"], expected);
            let items = body["input"].as_array().unwrap();
            assert_eq!(items.len(), 1 + usize::from(message.is_some()));
            if let Some(text) = message {
                assert_eq!(items[0]["role"], "developer");
                assert_eq!(super::input_item_text(&items[0]).as_deref(), Some(text));
            }
            assert_eq!(items.last().unwrap()["role"], "user");
        }
    }

    #[test]
    fn codex_request_keeps_client_behaviors_out_of_wire_effort() {
        for (choice, expected) in [
            ("persistent", Some("disabled")),
            ("ultra", Some("medium")),
            ("high", Some("high")),
        ] {
            let params = super::codex_request_params(
                &Default::default(),
                &Default::default(),
                None,
                Some(choice),
                Some(json!({"text":{"verbosity":"low"}})),
            )
            .unwrap();
            let patched = ensure_codex_instructions(Bytes::from(params.to_string()), None).unwrap();
            let body: serde_json::Value = serde_json::from_slice(&patched).unwrap();
            assert_eq!(
                body.pointer("/reasoning/effort").and_then(|v| v.as_str()),
                expected
            );
            assert_eq!(body["text"]["verbosity"], "low");
        }
    }

    #[test]
    fn codex_service_tier_reaches_prepared_request_and_preserves_reasoning() {
        use crate::{
            cli::Cli,
            config::{Config, ServiceTier},
        };
        use clap::Parser;

        let cli = Cli::try_parse_from(["zerostack"]).unwrap();
        let cfg = Config {
            service_tier: Some(ServiceTier::Fast),
            ..Default::default()
        };
        let params = super::codex_request_params(
            &cli,
            &cfg,
            None,
            Some("high"),
            Some(json!({"text": {"verbosity": "low"}})),
        )
        .unwrap();
        let patched = ensure_codex_instructions(Bytes::from(params.to_string()), None).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&patched).unwrap();
        assert_eq!(body["service_tier"], "priority");
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["text"]["verbosity"], "low");
        assert_eq!(body["store"], false);
    }

    #[test]
    fn codex_service_tier_cli_overrides_config_and_extra_body() {
        use crate::{
            cli::Cli,
            config::{Config, ServiceTier},
        };
        use clap::Parser;

        for (arg, configured, expected) in [
            ("fast", ServiceTier::Standard, Some("priority")),
            ("standard", ServiceTier::Fast, None),
        ] {
            let cli = Cli::try_parse_from(["zerostack", "--service-tier", arg]).unwrap();
            let cfg = Config {
                service_tier: Some(configured),
                ..Default::default()
            };
            let body = super::codex_request_params(
                &cli,
                &cfg,
                None,
                Some("medium"),
                Some(json!({"service_tier": "flex"})),
            )
            .unwrap();
            assert_eq!(
                body.get("service_tier").and_then(|value| value.as_str()),
                expected
            );
            assert_eq!(body["reasoning"]["effort"], "medium");
        }
    }

    #[test]
    fn codex_service_tier_session_change_overrides_original_cli() {
        use crate::config::{Config, ServiceTier};
        let cli = crate::cli::Cli {
            service_tier: Some(ServiceTier::Fast),
            ..Default::default()
        };
        let cfg = Config {
            service_tier: Some(ServiceTier::Fast),
            ..Default::default()
        };
        let body = super::codex_request_params(
            &cli,
            &cfg,
            Some(ServiceTier::Standard),
            Some("high"),
            Some(json!({"service_tier": "priority"})),
        )
        .unwrap();
        assert!(body.get("service_tier").is_none());
        assert_eq!(body["reasoning"]["effort"], "high");
    }

    #[test]
    fn codex_service_tier_unset_preserves_existing_request_params() {
        use clap::Parser;
        let cli = crate::cli::Cli::try_parse_from(["zerostack"]).unwrap();
        let cfg = crate::config::Config::default();
        assert_eq!(
            super::codex_request_params(&cli, &cfg, None, None, None),
            None
        );
        let extra = json!({"service_tier": "priority"});
        assert_eq!(
            super::codex_request_params(&cli, &cfg, None, None, Some(extra.clone())),
            Some(extra)
        );
    }

    #[test]
    fn codex_removes_uri_format_from_linear_tools() {
        let body = json!({"tools":[{"type":"function", "name":"create_attachment_from_upload",
            "parameters":{"type":"object","properties":{
                "assetUrl":{"type":"string","format":"uri","description":"Uploaded asset"},
                "created":{"type":"string","format":"date-time"}
            }}
        }]});
        let patched = ensure_codex_instructions(Bytes::from(body.to_string()), None).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&patched).unwrap();
        let properties = &value["tools"][0]["parameters"]["properties"];
        assert_eq!(
            properties["assetUrl"],
            json!({"type":"string","description":"Uploaded asset"})
        );
        assert_eq!(
            properties["created"],
            body["tools"][0]["parameters"]["properties"]["created"]
        );
    }

    #[test]
    fn codex_open_ended_tool_schemas_disable_strict_without_losing_values() {
        let parameters = json!({"type":"object", "additionalProperties":{
            "type":["object","array","string","number","boolean","null"]
        }});
        let body = json!({"tools":[
            {"type":"function","name":"notion-search","parameters":parameters,"strict":true},
            {"type":"function","name":"closed","parameters":{"type":"object","additionalProperties":false},"strict":true},
            {"type":"function","name":"nested","parameters":{"type":"object","properties":{"filters":{"type":"object","additionalProperties":true}}}},
            {"type":"web_search"}
        ]});
        let patched = ensure_codex_instructions(Bytes::from(body.to_string()), None).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&patched).unwrap();
        assert_eq!(value["tools"][0]["strict"], false);
        assert_eq!(value["tools"][0]["parameters"], parameters);
        assert_eq!(value["tools"][1], body["tools"][1]);
        assert_eq!(value["tools"][2]["strict"], false);
        assert_eq!(value["tools"][3], body["tools"][3]);
    }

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
    fn opencode_go_routes_models_to_their_documented_api() {
        for model in [
            "grok-4.5",
            "glm-5.3-flash",
            "glm-5.2",
            "kimi-k3",
            "longcat-2.0",
            "longcat-2.5-preview-free",
            "step-5-preview-free",
            "space-bunny",
            "omen-alpha",
            "kimi-k2.7-code",
            "deepseek-flash",
            "deepseek-v4-pro",
            "deepseek-v4.1-flash",
            "mimo-v2.5-pro",
            "mimo-v2.6-pro",
            "hy3",
        ] {
            assert_eq!(opencode_go_api(model), OpenCodeGoApi::Completions);
        }
        for model in [
            "gpt-5.6-luna",
            "gpt-6-luna",
            "grok-4.6",
            "grok-4.7",
            "muse-spark-1.3-contributor",
            "muse-spark-1.2-contributor",
        ] {
            assert_eq!(opencode_go_api(model), OpenCodeGoApi::Responses);
        }
        for model in [
            "claude-haiku-5-5",
            "minimax-m3",
            "minimax-m2.7",
            "minimax-m2.5",
            "qwen3.8-max",
            "qwen3.8-flash",
            "qwen3.7-max",
            "qwen3.7-plus",
            "qwen3.6-plus",
            "qwen3.5-plus",
        ] {
            assert_eq!(opencode_go_api(model), OpenCodeGoApi::Messages);
        }
    }

    #[test]
    fn opencode_go_reasoning_matches_the_source_metadata() {
        assert_eq!(
            supported_reasoning_efforts("opencode-go", "glm-5.3-flash"),
            &["low", "high", "max"]
        );
        assert_eq!(
            supported_reasoning_efforts("opencode-go", "gpt-5.6-luna"),
            &["none", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            supported_reasoning_efforts("opencode-go", "qwen3.8-max"),
            &["low", "medium", "xhigh"]
        );
        assert_eq!(
            supported_reasoning_efforts("opencode-go", "gpt-6-luna"),
            &["none", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            supported_reasoning_efforts("opencode-go", "claude-haiku-5-5"),
            &["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            supported_reasoning_efforts("opencode-go", "deepseek-v4.1-flash"),
            &["low", "high", "max"]
        );
        assert!(supported_reasoning_efforts("opencode-go", "mimo-v2.6-pro").is_empty());
        assert!(supported_reasoning_efforts("opencode-go", "minimax-m2.7").is_empty());
    }

    #[test]
    fn opencode_go_reasoning_uses_the_endpoint_specific_body() {
        assert_eq!(
            opencode_go_reasoning_params(
                OpenCodeGoApi::Completions,
                "glm-5.3-flash",
                true,
                Some("high"),
            ),
            Some(json!({ "reasoning_effort": "high" }))
        );
        assert_eq!(
            opencode_go_reasoning_params(
                OpenCodeGoApi::Responses,
                "gpt-5.6-luna",
                true,
                Some("xhigh"),
            ),
            Some(json!({ "reasoning": { "effort": "xhigh" } }))
        );
        assert_eq!(
            opencode_go_reasoning_params(
                OpenCodeGoApi::Messages,
                "qwen3.8-max",
                true,
                Some("medium"),
            ),
            Some(json!({ "effort": "medium" }))
        );
        assert_eq!(
            opencode_go_reasoning_params(OpenCodeGoApi::Messages, "minimax-m3", true, None),
            Some(json!({ "thinking": { "type": "adaptive" } }))
        );
        assert_eq!(
            opencode_go_reasoning_params(OpenCodeGoApi::Messages, "minimax-m3", false, None),
            Some(json!({ "thinking": { "type": "disabled" } }))
        );
        assert_eq!(
            opencode_go_reasoning_params(
                OpenCodeGoApi::Completions,
                "glm-5.3-flash",
                true,
                Some("medium"),
            ),
            None
        );
    }

    #[test]
    fn opencode_go_replays_empty_deepseek_reasoning_on_assistant_turns() {
        let body = Bytes::from(
            json!({
                "model": "deepseek-v4-flash",
                "messages": [
                    { "role": "user", "content": "inspect" },
                    { "role": "assistant", "content": null },
                    { "role": "assistant", "content": "done", "reasoning_content": "kept" }
                ]
            })
            .to_string(),
        );

        let patched = OpenCodeGoHttpClient::patch_reasoning_content(body).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&patched).unwrap();
        assert!(value["messages"][0].get("reasoning_content").is_none());
        assert_eq!(value["messages"][1]["reasoning_content"], "");
        assert_eq!(value["messages"][2]["reasoning_content"], "kept");
    }

    #[test]
    fn opencode_go_leaves_other_chat_completion_bodies_unchanged() {
        let body = Bytes::from(
            json!({
                "model": "glm-5.3-flash",
                "messages": [{ "role": "assistant", "content": "done" }]
            })
            .to_string(),
        );

        let patched = OpenCodeGoHttpClient::patch_reasoning_content(body).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&patched).unwrap();
        assert!(value["messages"][0].get("reasoning_content").is_none());
    }

    #[test]
    fn parses_live_opencode_go_model_listing() {
        let models = parse_opencode_go_models(
            r#"{"object":"list","data":[
                {"id":"glm-5.3-flash","object":"model"},
                {"id":"minimax-m2.5","object":"model"}
            ]}"#,
        )
        .unwrap();

        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "glm-5.3-flash");
        assert_eq!(models[1].display, "minimax-m2.5");
    }

    #[test]
    fn opencode_go_live_listing_retains_catalog_context_limits() {
        let body = json!({"data": [
            {"id": "glm-5.3-flash"}, {"id": "kimi-k2.7-code"},
            {"id": "gpt-6-luna"}, {"id": "space-bunny"}, {"id": "hy3"},
            {"id": "unknown-model"}
        ]})
        .to_string();
        let models = parse_opencode_go_models(&body).unwrap();
        assert_eq!(
            models.iter().map(|m| m.context_length).collect::<Vec<_>>(),
            vec![
                Some(1_000_000),
                Some(262_144),
                Some(922_000),
                Some(524_288),
                Some(192_000),
                None
            ]
        );
    }

    #[test]
    fn rejects_malformed_opencode_go_model_listing() {
        assert!(parse_opencode_go_models(r#"{"data":[{}]}"#).is_err());
    }

    #[test]
    fn unknown_codex_models_do_not_inherit_openai_efforts() {
        assert!(supported_reasoning_efforts("codex", "gpt-5.6-unknown").is_empty());
        assert_eq!(
            normalize_reasoning_effort_value("openai", "gpt-5.6-unknown", "max").as_deref(),
            Some("max")
        );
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

    #[test]
    fn codex_request_body_promotes_system_message_to_instructions() {
        let body = json!({
            "model": "gpt-5.5",
            "instructions": null,
            "max_output_tokens": 128,
            "input": [
                {
                    "type": "message",
                    "role": "system",
                    "content": [{ "type": "input_text", "text": "Follow project rules." }]
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "Hello" }]
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "input_text", "text": "Hi there" }]
                }
            ]
        });

        let patched = ensure_codex_instructions(Bytes::from(body.to_string()), None).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&patched).unwrap();
        assert_eq!(value["instructions"], json!("Follow project rules."));
        assert_eq!(value["store"], json!(false));
        assert_eq!(value["include"], json!(["reasoning.encrypted_content"]));
        assert!(value.get("max_output_tokens").is_none());
        let input = value["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["role"], json!("user"));
        assert_eq!(input[0]["content"][0]["type"], json!("input_text"));
        assert_eq!(input[1]["role"], json!("assistant"));
        assert_eq!(input[1]["content"][0]["type"], json!("output_text"));
    }

    #[test]
    fn codex_request_body_preserves_existing_include_items() {
        let body = json!({
            "model": "gpt-5.5",
            "instructions": "Use tools carefully.",
            "include": ["web_search_call.action.sources"],
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Hello" }]
            }]
        });

        let patched = ensure_codex_instructions(Bytes::from(body.to_string()), None).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&patched).unwrap();
        assert_eq!(
            value["include"],
            json!([
                "web_search_call.action.sources",
                "reasoning.encrypted_content"
            ])
        );
    }

    #[test]
    fn codex_request_body_sets_prompt_cache_key() {
        let body = json!({
            "model": "gpt-5.5",
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Hello" }]
            }]
        });

        let patched =
            ensure_codex_instructions(Bytes::from(body.to_string()), Some("session-123")).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&patched).unwrap();
        assert_eq!(value["prompt_cache_key"], json!("session-123"));
    }
}
