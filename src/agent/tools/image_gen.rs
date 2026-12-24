//! Generate images on a ChatGPT subscription through the Codex Images endpoint.
//!
//! Codex serves subscription image generation from the same backend and OAuth
//! credential as its Responses calls: `POST {base}/images/generations` carrying
//! the bearer access token and `chatgpt-account-id`. The tool is registered only
//! for that route (`ImageRoute::Codex`), so API-key and third-party providers do
//! not expose it.
//!
//! The image is saved in the workspace and returned to the model as image tool
//! content, the same way `read` returns a picture. The runner stores it as tool
//! media, so the model sees it now and on replay, and the reply can show it to
//! the user as a local Markdown image.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use rig::message::{Text, ToolResultContent, UserContent};
use rig::tool::{Tool, ToolOutput};
use serde::Deserialize;

use crate::agent::tools::{AskSender, PermCheck, ToolError, check_perm_path};
use crate::auth::CodexRequestAuth;
use crate::extras::image_validate::{ImageInfo, validate};
use crate::provider::OPENAI_CODEX_BASE_URL;

/// Model slug Codex asks the subscription Images endpoint for.
const IMAGE_MODEL: &str = "gpt-image-2";
/// Default output directory, relative to the workspace.
const OUTPUT_DIR: &str = "generated_images";
const MAX_PROMPT_CHARS: usize = 32_000;
/// Codex's cap for one generated image.
const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerateImageArgs {
    /// Self-contained description of the image. The generator sees only this.
    pub prompt: String,
    /// Destination path. Defaults to a new file under `generated_images/`.
    #[serde(default)]
    pub path: Option<String>,
    /// `auto` or `<width>x<height>`.
    #[serde(default)]
    pub size: Option<String>,
    /// `low`, `medium`, `high`, or `auto`.
    #[serde(default)]
    pub quality: Option<String>,
    /// `opaque`, `transparent`, or `auto`.
    #[serde(default)]
    pub background: Option<String>,
}

/// A validated generation request, ready to send.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImageRequest {
    prompt: String,
    size: Option<String>,
    quality: Option<String>,
    background: Option<String>,
}

/// The decoded, validated image and its measured properties.
#[derive(Debug)]
struct GeneratedImage {
    bytes: Vec<u8>,
    info: ImageInfo,
}

#[derive(Deserialize)]
struct ImageResponse {
    #[serde(default)]
    data: Vec<ImageData>,
}

#[derive(Deserialize)]
struct ImageData {
    #[serde(default)]
    b64_json: String,
}

pub struct GenerateImageTool {
    permission: Option<PermCheck>,
    ask_tx: Option<AskSender>,
    /// Whether the active model accepts image input, so the picture can ride
    /// along in the tool result.
    accepts_image: bool,
    base_url: String,
    http: reqwest::Client,
}

impl GenerateImageTool {
    pub fn new(
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
        accepts_image: bool,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            permission,
            ask_tx,
            accepts_image,
            base_url: OPENAI_CODEX_BASE_URL.to_string(),
            http,
        }
    }

    fn output_path(requested: Option<&str>) -> PathBuf {
        if let Some(raw) = requested.map(str::trim).filter(|path| !path.is_empty()) {
            let mut path = PathBuf::from(crate::fs::expand_tilde(raw));
            if path.extension().is_none() {
                path.set_extension("png");
            }
            return path;
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        PathBuf::from(OUTPUT_DIR).join(format!("image-{}.png", &id[..12]))
    }

    async fn generate(
        &self,
        request: ImageRequest,
        requested_path: Option<String>,
        auth: CodexRequestAuth,
    ) -> Result<ToolOutput, ToolError> {
        let path = Self::output_path(requested_path.as_deref());
        let coaching = check_perm_path(
            &self.permission,
            &self.ask_tx,
            "generate_image",
            &path.to_string_lossy(),
        )
        .await?;
        let image = post_image_request(&self.http, &self.base_url, &auth, &request).await?;
        write_image(&path, &image.bytes).await?;

        let mut text = format!(
            "Generated image saved to {} ({}, {}x{}, {} bytes).",
            path.display(),
            image.info.mime,
            image.info.width,
            image.info.height,
            image.bytes.len()
        );
        text.push_str(&format!(
            "\nShow it to the user with Markdown image syntax: ![description]({})",
            path.display()
        ));
        if self.accepts_image {
            text.push_str("\nThe picture is attached to this result.");
        } else {
            text.push_str("\nThis model does not accept image input, so the picture is not attached to this result.");
        }
        if let Some(coaching) = coaching {
            text = format!("{coaching}\n\n{text}");
        }

        let mut content = vec![ToolResultContent::Text(Text::new(text))];
        if self.accepts_image {
            let encoded = BASE64_STANDARD.encode(&image.bytes);
            let UserContent::Image(part) = UserContent::image_base64(
                encoded,
                Some(crate::agent::runner::image_media_type(&image.info.mime)),
                None,
            ) else {
                unreachable!()
            };
            content.push(ToolResultContent::Image(part));
        }
        ToolOutput::content(content).map_err(|error| ToolError::Msg(error.to_string()))
    }
}

impl Tool for GenerateImageTool {
    const NAME: &'static str = "generate_image";

    type Error = ToolError;
    crate::agent::tools::expose_tool_errors!();
    type Args = GenerateImageArgs;
    type Output = ToolOutput;

    fn description(&self) -> String {
        concat!(
            "Generate a new image from a text prompt on the user's ChatGPT subscription and save it in the workspace. ",
            "The generator cannot see this conversation, so write a self-contained prompt in the user's own words plus any needed context. ",
            "Returns the saved file path and attaches the picture when the model accepts images."
        )
        .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "prompt": {
                    "type": "string",
                    "description": "Self-contained description of the image to generate"
                },
                "path": {
                    "type": "string",
                    "description": "Where to save the image (relative or absolute). Defaults to a new file under generated_images/"
                },
                "size": {
                    "type": "string",
                    "description": "'auto' or '<width>x<height>', for example 1024x1536. Defaults to auto"
                },
                "quality": {
                    "type": "string",
                    "enum": ["low", "medium", "high", "auto"],
                    "description": "Optional output quality; defaults to auto"
                },
                "background": {
                    "type": "string",
                    "enum": ["opaque", "transparent", "auto"],
                    "description": "Optional background; defaults to auto"
                }
            },
            "required": ["prompt"],
            "additionalProperties": false
        })
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: GenerateImageArgs,
    ) -> Result<ToolOutput, ToolError> {
        let (request, requested_path) = normalize(args)?;
        let auth = crate::auth::codex_request_auth().await.map_err(|error| {
            ToolError::Msg(format!(
                "ChatGPT subscription auth is unavailable for image generation: {error}"
            ))
        })?;
        self.generate(request, requested_path, auth).await
    }
}

fn normalize(args: GenerateImageArgs) -> Result<(ImageRequest, Option<String>), ToolError> {
    let prompt = args.prompt.trim().to_string();
    if prompt.is_empty() {
        return Err(ToolError::Msg("prompt must not be empty".into()));
    }
    let chars = prompt.chars().count();
    if chars > MAX_PROMPT_CHARS {
        return Err(ToolError::Msg(format!(
            "prompt is {chars} characters; the maximum is {MAX_PROMPT_CHARS}"
        )));
    }
    let request = ImageRequest {
        prompt,
        size: normalize_size(args.size)?,
        quality: normalize_choice(args.quality, "quality", &["low", "medium", "high", "auto"])?,
        background: normalize_choice(
            args.background,
            "background",
            &["opaque", "transparent", "auto"],
        )?,
    };
    Ok((request, args.path))
}

fn normalize_choice(
    value: Option<String>,
    name: &str,
    allowed: &[&str],
) -> Result<Option<String>, ToolError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let value = raw.trim().to_ascii_lowercase();
    if value.is_empty() {
        return Ok(None);
    }
    if allowed.contains(&value.as_str()) {
        return Ok(Some(value));
    }
    Err(ToolError::Msg(format!(
        "{name} must be one of {}; got '{raw}'",
        allowed.join(", ")
    )))
}

fn normalize_size(value: Option<String>) -> Result<Option<String>, ToolError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let value = raw.trim().to_ascii_lowercase();
    if value.is_empty() {
        return Ok(None);
    }
    if value == "auto" {
        return Ok(Some(value));
    }
    let parsed = value.split_once('x').and_then(|(width, height)| {
        Some((width.parse::<u32>().ok()?, height.parse::<u32>().ok()?))
    });
    match parsed {
        Some((width, height)) if (64..=8192).contains(&width) && (64..=8192).contains(&height) => {
            Ok(Some(format!("{width}x{height}")))
        }
        _ => Err(ToolError::Msg(format!(
            "size must be 'auto' or '<width>x<height>' with each side from 64 to 8192; got '{raw}'"
        ))),
    }
}

fn request_body(request: &ImageRequest) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    body.insert("prompt".to_string(), serde_json::json!(request.prompt));
    body.insert("model".to_string(), serde_json::json!(IMAGE_MODEL));
    for (key, value) in [
        ("size", &request.size),
        ("quality", &request.quality),
        ("background", &request.background),
    ] {
        if let Some(value) = value {
            body.insert(key.to_string(), serde_json::json!(value));
        }
    }
    serde_json::Value::Object(body)
}

fn decode_response(body: &str) -> Result<GeneratedImage, ToolError> {
    let response: ImageResponse = serde_json::from_str(body)
        .map_err(|error| ToolError::Msg(format!("unexpected image response: {error}")))?;
    let encoded = response
        .data
        .into_iter()
        .map(|data| data.b64_json)
        .find(|encoded| !encoded.trim().is_empty())
        .ok_or_else(|| ToolError::Msg("image generation returned no image data".into()))?;
    let encoded = encoded.trim();
    let max_encoded = MAX_IMAGE_BYTES.div_ceil(3) * 4;
    if encoded.len() > max_encoded {
        return Err(ToolError::Msg(format!(
            "generated image is larger than {MAX_IMAGE_BYTES} bytes"
        )));
    }
    let bytes = BASE64_STANDARD
        .decode(encoded)
        .map_err(|error| ToolError::Msg(format!("generated image is not valid base64: {error}")))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ToolError::Msg(format!(
            "generated image is larger than {MAX_IMAGE_BYTES} bytes"
        )));
    }
    let Some(info) = validate(&bytes).map_err(|error| {
        ToolError::Msg(format!(
            "provider returned an unusable image for this request: {error}"
        ))
    })?
    else {
        return Err(ToolError::Msg(
            "provider returned data that is not a PNG, JPEG, GIF, or WebP image".into(),
        ));
    };
    Ok(GeneratedImage { bytes, info })
}

fn response_detail(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let message = serde_json::from_str::<serde_json::Value>(trimmed)
        .ok()
        .and_then(|value| {
            value
                .get("detail")
                .and_then(|detail| detail.as_str())
                .map(str::to_owned)
                .or_else(|| {
                    value
                        .pointer("/error/message")
                        .and_then(|message| message.as_str())
                        .map(str::to_owned)
                })
                .or_else(|| {
                    value
                        .get("error")
                        .and_then(|error| error.as_str())
                        .map(str::to_owned)
                })
        })
        .unwrap_or_else(|| trimmed.to_string());
    let chars = message.chars().count();
    let mut message: String = message.chars().take(400).collect();
    if chars > 400 {
        message.push('…');
    }
    format!(": {message}")
}

fn format_http_error(status: reqwest::StatusCode, body: &str) -> String {
    let detail = response_detail(body);
    match status.as_u16() {
        401 | 403 => format!(
            "OpenAI rejected the image generation request (HTTP {status}){detail}. Image generation needs a ChatGPT subscription with image access; run 'zerostack auth login codex' if the sign-in expired."
        ),
        429 => format!(
            "ChatGPT image generation is rate-limited or the plan's image quota is used up (HTTP {status}){detail}. Try again later."
        ),
        _ => format!("Image generation failed (HTTP {status}){detail}"),
    }
}

async fn post_image_request(
    http: &reqwest::Client,
    base_url: &str,
    auth: &CodexRequestAuth,
    request: &ImageRequest,
) -> Result<GeneratedImage, ToolError> {
    let headers = crate::provider::codex_headers(auth).map_err(|error| {
        ToolError::Msg(format!("could not build Codex request headers: {error}"))
    })?;
    let response = http
        .post(format!(
            "{}/images/generations",
            base_url.trim_end_matches('/')
        ))
        .headers(headers)
        .header("x-codex-image-turn-id", uuid::Uuid::new_v4().to_string())
        .json(&request_body(request))
        .send()
        .await
        .map_err(|error| ToolError::Msg(format!("image generation request failed: {error}")))?;
    let status = response.status();
    let body = response.text().await.map_err(|error| {
        ToolError::Msg(format!(
            "could not read the image generation response: {error}"
        ))
    })?;
    if !status.is_success() {
        return Err(ToolError::Msg(format_http_error(status, &body)));
    }
    decode_response(&body)
}

async fn write_image(path: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        tokio::fs::create_dir_all(parent).await?;
    }
    let (target, _lock) = crate::fs::lock_file_path(path).await?;
    crate::fs::atomic_create(&target, bytes)
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                ToolError::Msg(format!(
                    "Image file '{}' already exists. Choose another path.",
                    path.display()
                ))
            } else {
                error.into()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    fn args(value: serde_json::Value) -> GenerateImageArgs {
        serde_json::from_value(value).unwrap()
    }

    fn test_image() -> Vec<u8> {
        crate::extras::image_validate::test_png()
    }

    fn temp_path(extension: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "zerostack-image-gen-test-{}.{extension}",
            uuid::Uuid::new_v4()
        ))
    }

    /// Accept one request, record it, and answer with `status` and `body`.
    async fn capture_server(
        status: u16,
        body: serde_json::Value,
    ) -> (
        String,
        tokio::task::JoinHandle<(String, String, serde_json::Value)>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(10), async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                let mut request_line = String::new();
                assert!(reader.read_line(&mut request_line).await.unwrap() > 0);
                let mut headers = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).await.unwrap() > 0);
                    headers.push_str(&line);
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body_bytes = vec![0; length];
                reader.read_exact(&mut body_bytes).await.unwrap();
                let request_body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
                let reply = body.to_string();
                reader
                    .get_mut()
                    .write_all(
                        format!(
                            "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                            reply.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                (
                    request_line.trim().to_string(),
                    headers.to_ascii_lowercase(),
                    request_body,
                )
            })
            .await
            .unwrap()
        });
        (base, task)
    }

    #[test]
    fn request_body_sends_the_model_and_only_supplied_options() {
        let body = request_body(&ImageRequest {
            prompt: "a red fox".into(),
            size: Some("1024x1536".into()),
            quality: Some("high".into()),
            background: None,
        });
        assert_eq!(
            body,
            serde_json::json!({
                "prompt": "a red fox",
                "model": "gpt-image-2",
                "size": "1024x1536",
                "quality": "high"
            })
        );

        let minimal = request_body(&ImageRequest {
            prompt: "a red fox".into(),
            size: None,
            quality: None,
            background: None,
        });
        assert_eq!(
            minimal,
            serde_json::json!({"prompt": "a red fox", "model": "gpt-image-2"})
        );
    }

    #[test]
    fn invalid_arguments_are_refused_before_a_request() {
        let empty = normalize(args(serde_json::json!({"prompt": "   "}))).unwrap_err();
        assert!(empty.to_string().contains("prompt"), "{empty}");

        let quality =
            normalize(args(serde_json::json!({"prompt": "x", "quality": "ultra"}))).unwrap_err();
        assert!(quality.to_string().contains("quality"), "{quality}");

        let background = normalize(args(
            serde_json::json!({"prompt": "x", "background": "green"}),
        ))
        .unwrap_err();
        assert!(
            background.to_string().contains("background"),
            "{background}"
        );

        for size in ["wide", "1024", "16x16", "9000x1024", "1024x1024x3"] {
            let error =
                normalize(args(serde_json::json!({"prompt": "x", "size": size}))).unwrap_err();
            assert!(error.to_string().contains("size"), "{size}: {error}");
        }

        let unknown = serde_json::from_value::<GenerateImageArgs>(serde_json::json!({
            "prompt": "x",
            "transparent": true
        }));
        assert!(unknown.is_err());
    }

    #[test]
    fn sizes_and_choices_are_normalized() {
        let (request, _) =
            normalize(args(serde_json::json!({"prompt": " x ", "size": "1024X1536", "quality": "HIGH", "background": "Transparent"})))
                .unwrap();
        assert_eq!(request.prompt, "x");
        assert_eq!(request.size.as_deref(), Some("1024x1536"));
        assert_eq!(request.quality.as_deref(), Some("high"));
        assert_eq!(request.background.as_deref(), Some("transparent"));
    }

    #[test]
    fn response_is_decoded_and_bad_payloads_are_refused() {
        let image = test_image();
        let encoded = BASE64_STANDARD.encode(&image);
        let decoded =
            decode_response(&serde_json::json!({"data": [{"b64_json": encoded}]}).to_string())
                .unwrap();
        assert_eq!(decoded.bytes, image);
        assert_eq!(
            (decoded.info.mime, decoded.info.width, decoded.info.height),
            ("image/png", 1, 1)
        );

        let empty = decode_response(r#"{"data":[]}"#).unwrap_err();
        assert!(empty.to_string().contains("no image data"), "{empty}");

        let not_base64 = decode_response(r#"{"data":[{"b64_json":"%%%"}]}"#).unwrap_err();
        assert!(not_base64.to_string().contains("base64"), "{not_base64}");

        let not_image = decode_response(
            &serde_json::json!({
                "data": [{"b64_json": BASE64_STANDARD.encode(b"plain text")}]
            })
            .to_string(),
        )
        .unwrap_err();
        assert!(not_image.to_string().contains("not a PNG"), "{not_image}");

        let truncated = decode_response(
            &serde_json::json!({
                "data": [{"b64_json": BASE64_STANDARD.encode(&image[..image.len() - 4])}]
            })
            .to_string(),
        )
        .unwrap_err();
        assert!(
            truncated.to_string().contains("unusable image"),
            "{truncated}"
        );
    }

    #[test]
    fn http_errors_explain_plan_and_quota_problems() {
        let plan = format_http_error(
            reqwest::StatusCode::FORBIDDEN,
            r#"{"detail":"image_generation is not available for this plan"}"#,
        );
        assert!(plan.contains("403"), "{plan}");
        assert!(plan.contains("ChatGPT subscription"), "{plan}");
        assert!(plan.contains("image_generation is not available"), "{plan}");
        assert!(plan.contains("auth login codex"), "{plan}");

        let quota = format_http_error(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"message":"usage limit reached"}}"#,
        );
        assert!(quota.contains("429"), "{quota}");
        assert!(quota.contains("quota"), "{quota}");
        assert!(quota.contains("usage limit reached"), "{quota}");

        let other = format_http_error(reqwest::StatusCode::BAD_GATEWAY, "gateway down");
        assert_eq!(
            other,
            "Image generation failed (HTTP 502 Bad Gateway): gateway down"
        );
    }

    #[tokio::test]
    async fn codex_headers_and_body_reach_the_images_endpoint() {
        let image = test_image();
        let encoded = BASE64_STANDARD.encode(&image);
        let (base, server) = capture_server(
            200,
            serde_json::json!({
                "created": 1,
                "data": [{"b64_json": encoded}],
                "size": "1024x1024",
                "quality": "high",
                "background": "opaque"
            }),
        )
        .await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let auth = CodexRequestAuth {
            access_token: "test-access".into(),
            account_id: "test-account".into(),
        };
        let request = ImageRequest {
            prompt: "a red fox".into(),
            size: Some("1024x1024".into()),
            quality: Some("high".into()),
            background: None,
        };
        let generated = post_image_request(&http, &base, &auth, &request)
            .await
            .expect("the local endpoint answers");
        assert_eq!(generated.bytes, image);
        let (request_line, headers, body) = server.await.unwrap();
        assert_eq!(request_line, "POST /images/generations HTTP/1.1");
        assert!(
            headers.contains("authorization: bearer test-access"),
            "{headers}"
        );
        assert!(
            headers.contains("chatgpt-account-id: test-account"),
            "{headers}"
        );
        assert!(headers.contains("originator: zerostack"), "{headers}");
        assert!(headers.contains("user-agent: zerostack/"), "{headers}");
        assert!(
            headers.contains("content-type: application/json"),
            "{headers}"
        );
        let turn_id = headers
            .lines()
            .find_map(|line| line.strip_prefix("x-codex-image-turn-id: "))
            .expect("turn id header");
        assert!(uuid::Uuid::parse_str(turn_id.trim()).is_ok(), "{turn_id}");
        assert_eq!(
            body,
            serde_json::json!({
                "prompt": "a red fox",
                "model": "gpt-image-2",
                "size": "1024x1024",
                "quality": "high"
            })
        );
    }

    #[tokio::test]
    async fn tool_saves_the_image_and_returns_it_as_tool_content() {
        let image = test_image();
        let (base, server) = capture_server(
            200,
            serde_json::json!({"data": [{"b64_json": BASE64_STANDARD.encode(&image)}]}),
        )
        .await;
        let path = temp_path("png");
        let mut tool = GenerateImageTool::new(None, None, true);
        tool.base_url = base;
        tool.http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (request, requested) = normalize(args(serde_json::json!({
            "prompt": "a red fox",
            "path": path.to_string_lossy()
        })))
        .unwrap();
        let output = tool
            .generate(
                request,
                requested,
                CodexRequestAuth {
                    access_token: "test-access".into(),
                    account_id: "test-account".into(),
                },
            )
            .await
            .expect("generation succeeds");
        server.await.unwrap();

        let content = output.into_content();
        let ToolResultContent::Text(text) = content.first().expect("text part") else {
            panic!("first part must be text");
        };
        assert!(
            text.text.contains(&path.to_string_lossy().to_string()),
            "{}",
            text.text
        );
        assert!(text.text.contains("image/png"), "{}", text.text);
        assert!(text.text.contains("1x1"), "{}", text.text);
        assert!(
            text.text
                .contains("Show it to the user with Markdown image syntax"),
            "{}",
            text.text
        );
        assert!(
            text.text.contains("attached to this result"),
            "{}",
            text.text
        );
        assert!(matches!(content.get(1), Some(ToolResultContent::Image(_))));
        assert_eq!(std::fs::read(&path).unwrap(), image);

        // A second generation must not overwrite the first file.
        let (base, server) = capture_server(
            200,
            serde_json::json!({"data": [{"b64_json": BASE64_STANDARD.encode(&image)}]}),
        )
        .await;
        tool.base_url = base;
        let (request, requested) = normalize(args(serde_json::json!({
            "prompt": "another",
            "path": path.to_string_lossy()
        })))
        .unwrap();
        let error = tool
            .generate(
                request,
                requested,
                CodexRequestAuth {
                    access_token: "test-access".into(),
                    account_id: "test-account".into(),
                },
            )
            .await
            .unwrap_err();
        server.await.unwrap();
        assert!(error.to_string().contains("already exists"), "{error}");
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn text_only_models_get_the_path_without_an_image_part() {
        let image = test_image();
        let (base, server) = capture_server(
            200,
            serde_json::json!({"data": [{"b64_json": BASE64_STANDARD.encode(&image)}]}),
        )
        .await;
        let path = temp_path("png");
        let mut tool = GenerateImageTool::new(None, None, false);
        tool.base_url = base;
        tool.http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (request, requested) = normalize(args(serde_json::json!({
            "prompt": "a red fox",
            "path": path.to_string_lossy()
        })))
        .unwrap();
        let output = tool
            .generate(
                request,
                requested,
                CodexRequestAuth {
                    access_token: "test-access".into(),
                    account_id: "test-account".into(),
                },
            )
            .await
            .unwrap();
        server.await.unwrap();
        let content = output.into_content();
        assert_eq!(content.len(), 1);
        let ToolResultContent::Text(text) = &content[0] else {
            panic!("only text expected");
        };
        assert!(
            text.text.contains("does not accept image input"),
            "{}",
            text.text
        );
        assert_eq!(std::fs::read(&path).unwrap(), image);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn default_output_paths_are_unique_pngs_under_generated_images() {
        let first = GenerateImageTool::output_path(None);
        let second = GenerateImageTool::output_path(None);
        assert_ne!(first, second);
        assert!(first.starts_with(OUTPUT_DIR));
        assert_eq!(
            first.extension().and_then(|value| value.to_str()),
            Some("png")
        );

        let unnamed = GenerateImageTool::output_path(Some("art/cat"));
        assert_eq!(unnamed, PathBuf::from("art/cat.png"));
    }
}
