#[cfg(feature = "multimodal")]
use base64::Engine;
#[cfg(feature = "multimodal")]
use base64::prelude::BASE64_STANDARD;
use rig::tool::Tool;

use crate::agent::tools::{
    AskSender, ContextTracker, PermCheck, ReadArgs, ToolError, check_perm_path,
};

// Like read context metadata, snapshots follow the returned output into the runner.
static READ_DISPLAY_ARTIFACTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, crate::event::DisplayArtifact>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

pub(crate) fn take_read_display_artifact(output: &str) -> Option<crate::event::DisplayArtifact> {
    READ_DISPLAY_ARTIFACTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(output)
}

fn source_artifact(path: &str, contents: String, truncated: bool) -> crate::event::DisplayArtifact {
    let name = std::path::Path::new(path)
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("source.txt"))
        .to_string_lossy();
    crate::event::DisplayArtifact {
        kind: "read-source".into(),
        label: if truncated {
            format!("{name} (truncated preview)").into()
        } else {
            name.as_ref().into()
        },
        contents,
        extension: "".into(),
    }
}

/// Largest recording sent inline in one request.
///
/// A data URI is base64, so the request body is a third larger than the file,
/// and a long uncompressed recording reaches that quickly: 10 minutes of 16 kHz
/// mono WAV is 19 MB, or 25 MB inline. Refusing above this point with
/// instructions is better than a request the provider rejects, which the model
/// cannot diagnose from the error alone. Compressed formats are far smaller, so
/// the usual fix is one ffmpeg line.
const MAX_INLINE_AUDIO_BYTES: u64 = 8 * 1024 * 1024;

#[cfg(feature = "multimodal")]
pub(crate) fn audio_part(path: &str, mime: &str, bytes: &[u8]) -> rig::message::ToolResultContent {
    let filename = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("audio");
    let url = format!("data:{mime};base64,{}", BASE64_STANDARD.encode(bytes));
    rig::message::ToolResultContent::Json {
        value: serde_json::json!({"zerostack_audio": {"filename": filename, "url":url}}),
    }
}

#[derive(Clone, Copy)]
pub enum AudioRoute {
    Codex,
    Responses,
    Unsupported,
}

pub struct ReadTool {
    #[cfg(feature = "multimodal")]
    audio: (AudioRoute, String),
    pub permission: Option<PermCheck>,
    pub ask_tx: Option<AskSender>,
    pub max_lines: u64,
    pub context_tracker: Option<ContextTracker>,
}

impl ReadTool {
    pub fn new(
        permission: Option<PermCheck>,
        ask_tx: Option<AskSender>,
        _max_text_file_size: Option<u64>,
        max_lines: u64,
    ) -> Self {
        ReadTool {
            #[cfg(feature = "multimodal")]
            audio: (AudioRoute::Unsupported, String::new()),
            permission,
            ask_tx,
            max_lines,
            context_tracker: None,
        }
    }

    pub fn with_audio(self, route: AudioRoute, model: &str) -> Self {
        #[cfg(feature = "multimodal")]
        return Self {
            audio: (route, model.to_owned()),
            ..self
        };
        #[cfg(not(feature = "multimodal"))]
        {
            let _ = (route, model);
            self
        }
    }

    #[cfg(feature = "multimodal")]
    fn audio_refusal(&self, mime: Option<&str>) -> Option<String> {
        let provider = match self.audio.0 {
            AudioRoute::Codex => "openai-codex",
            AudioRoute::Responses => "openai",
            AudioRoute::Unsupported => {
                return Some("This route cannot send audio tool results".into());
            }
        };
        crate::extras::multimodal::media_refusal(
            provider,
            &self.audio.1,
            crate::session::AttachmentKind::Audio,
            mime,
        )
    }

    pub fn with_context_tracker(mut self, tracker: ContextTracker) -> Self {
        self.context_tracker = Some(tracker);
        self
    }
}

impl ReadTool {
    fn metadata(&self) -> (String, serde_json::Value) {
        let (desc, params) = (
            format!(
                "Read text with CRC-32 tagged lines for tag-based editing, or view a PNG, JPEG, GIF, or WebP image. Each text line is prefixed with 'N|TAG' where TAG is an 8-char hex CRC-32. Defaults to at most {} lines, with a continuous byte-bounded excerpt. Large text files are scanned with bounded memory. A long line can return a labeled preview; its tag covers the full line.",
                self.max_lines
            ),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file (relative or absolute)" },
                    "offset": { "type": "integer", "minimum": 1, "description": "Line number to start from (1-indexed)" },
                    "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of lines to read" }
                },
                "required": ["path"]
            }),
        );

        #[cfg(feature = "multimodal")]
        let desc = if self.audio_refusal(None).is_none() {
            format!(
                "Listen to audio files (WAV, MP3, M4A, OGG, WebM, PCM) by reading the file directly. The result includes native audio, not a transcript; any other format has to be converted first. {desc}"
            )
        } else {
            desc
        };
        (desc, params)
    }
}

impl Tool for ReadTool {
    const NAME: &'static str = "read";

    type Error = ToolError;
    crate::agent::tools::expose_tool_errors!();
    type Args = ReadArgs;
    type Output = rig::tool::ToolOutput;

    fn description(&self) -> String {
        self.metadata().0
    }

    fn parameters(&self) -> serde_json::Value {
        self.metadata().1
    }

    async fn call(
        &self,
        _context: &mut rig::tool::ToolContext,
        args: ReadArgs,
    ) -> Result<rig::tool::ToolOutput, ToolError> {
        let path = crate::fs::expand_tilde(&args.path);
        let coaching = check_perm_path(&self.permission, &self.ask_tx, "read", &path).await?;

        let offset = args.offset.unwrap_or(1).saturating_sub(1);
        let limit = args.limit.unwrap_or(self.max_lines as usize);

        if args.offset == Some(0) || limit == 0 {
            return Err(ToolError::Msg("offset and limit must be positive.".into()));
        }
        #[allow(unused_mut)]
        let mut file = tokio::fs::File::open(&path).await?;
        #[cfg(feature = "multimodal")]
        {
            use tokio::io::{AsyncReadExt, AsyncSeekExt};
            // Probe by magic, not filename. Keep extensionless image support,
            // while avoiding a second full read of ordinary text files.
            let file_size = file.metadata().await?.len();
            let mut signature = Vec::new();
            (&mut file).take(12).read_to_end(&mut signature).await?;
            file.seek(std::io::SeekFrom::Start(0)).await?;
            let image_magic = signature.starts_with(b"\x89PNG\r\n\x1a\n")
                || signature.starts_with(&[0xff, 0xd8, 0xff])
                || signature.starts_with(b"GIF87a")
                || signature.starts_with(b"GIF89a")
                || (signature.len() >= 12
                    && &signature[..4] == b"RIFF"
                    && &signature[8..12] == b"WEBP");
            let detected_mime =
                crate::extras::multimodal::detect_media(std::path::Path::new(&path));
            let image_path = detected_mime.is_some_and(|mime| mime.starts_with("image/"));
            // Detect audio by extension or signature.
            let audio_mime = crate::extras::multimodal::audio_mime_from_magic(&signature)
                .or_else(|| detected_mime.filter(|mime| mime.starts_with("audio/")));
            if let Some(mime) = audio_mime {
                if file_size > crate::extras::multimodal::MAX_MEDIA_BYTES {
                    return Err(ToolError::Msg(format!(
                        "Audio file too large ({file_size} bytes). Maximum is {} bytes.",
                        crate::extras::multimodal::MAX_MEDIA_BYTES
                    )));
                }
                // The recording travels inline as base64, which inflates it by a
                // third, and the provider is the one that decides how large a
                // request it will take. Refusing here with instructions beats a
                // rejected request the model cannot diagnose.
                if file_size > MAX_INLINE_AUDIO_BYTES {
                    let megabytes = file_size as f64 / (1024.0 * 1024.0);
                    let advice = if mime == "audio/wav" || mime == "audio/aiff" {
                        "This format is uncompressed: convert it to mono 16 kHz mp3 or ogg and read that."
                    } else {
                        "Trim it, or split it, and read the shorter file."
                    };
                    return Err(ToolError::Msg(format!(
                        "Audio file is {megabytes:.1} MB, above the {limit} MB inline limit for a single recording. {advice} If ffmpeg is available you can convert it with the shell tool, for example: ffmpeg -i <file> -ac 1 -ar 16000 -b:a 32k out.mp3",
                        limit = MAX_INLINE_AUDIO_BYTES / (1024 * 1024)
                    )));
                }
                if let Some(reason) = self.audio_refusal(Some(mime)) {
                    return Err(ToolError::Msg(reason));
                }
                let mut bytes = Vec::with_capacity(file_size as usize);
                (&mut file)
                    .take(MAX_INLINE_AUDIO_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .await?;
                if bytes.len() as u64 != file_size {
                    return Err(ToolError::Msg(
                        "Audio size changed during read. Retry the read.".into(),
                    ));
                }
                let description = format!("Read audio: {path} ({mime}, {file_size} bytes).");
                // The window is a budget the model can plan against; say what
                // this recording leaves of it instead of letting the next read
                // meet the limit at rejection time.
                let description = match crate::session::audio::snapshot() {
                    Some(used) => format!(
                        "{description} {}",
                        crate::session::audio::window_after(
                            used,
                            crate::extras::truncate::wav_duration_ms(&bytes),
                            bytes.len() as u64,
                        )
                    ),
                    None => description,
                };
                let description = match coaching {
                    Some(msg) => format!("{msg}\n\n{description}"),
                    None => description,
                };
                let content = vec![
                    rig::completion::message::ToolResultContent::Text(
                        rig::completion::message::Text::new(description),
                    ),
                    audio_part(&path, mime, &bytes),
                ];
                return Ok(rig::tool::ToolOutput::content(content)
                    .map_err(|error| ToolError::Msg(error.to_string()))?);
            }
            if (image_magic || image_path) && file_size > crate::extras::multimodal::MAX_MEDIA_BYTES
            {
                return Err(ToolError::Msg(format!(
                    "Image too large ({file_size} bytes). Maximum is {} bytes.",
                    crate::extras::multimodal::MAX_MEDIA_BYTES
                )));
            }
            if image_magic {
                let mut data = Vec::new();
                (&mut file)
                    .take(crate::extras::multimodal::MAX_MEDIA_BYTES + 1)
                    .read_to_end(&mut data)
                    .await?;
                if data.len() as u64 > crate::extras::multimodal::MAX_MEDIA_BYTES {
                    return Err(ToolError::Msg("Image exceeds the size limit.".into()));
                }
                match crate::extras::image_validate::validate(&data) {
                    Ok(Some(image)) => {
                        let mut text = format!(
                            "Read image: {} ({}, {}x{}, {} bytes)",
                            path,
                            image.mime,
                            image.width,
                            image.height,
                            data.len()
                        );
                        if let Some(coaching) = coaching {
                            text = format!("{coaching}\n\n{text}");
                        }
                        let rig::message::UserContent::Image(image) =
                            rig::message::UserContent::image_base64(
                                BASE64_STANDARD.encode(data),
                                Some(crate::agent::runner::image_media_type(&image.mime)),
                                None,
                            )
                        else {
                            unreachable!()
                        };
                        return Ok(rig::tool::ToolOutput::content(vec![
                            rig::message::ToolResultContent::Text(rig::message::Text::new(text)),
                            rig::message::ToolResultContent::Image(image),
                        ])
                        .map_err(|error| ToolError::Msg(error.to_string()))?);
                    }
                    Ok(None) => {
                        file.seek(std::io::SeekFrom::Start(0)).await?;
                    }
                    Err(error) => return Err(ToolError::Msg(error)),
                }
            }
        }
        let file = file.into_std().await;
        let window = tokio::task::spawn_blocking(move || {
            super::read_text::read_window_file(file, offset, limit)
        })
        .await
        .map_err(|error| ToolError::Msg(error.to_string()))??;
        let start = window.start;
        let end = window.end;
        let mut info = format!(
            "File: {} ({} lines total, lines {}-{}) [CRC: {}]\n\n{}",
            path,
            window.total_lines,
            display_start(start, window.total_lines),
            end,
            window.revision,
            window.excerpt
        );
        if end < window.total_lines {
            info.push_str(&format!(
                "\n\n[excerpt ends at line {end}; continue with offset={} and limit]",
                end + 1
            ));
        }
        if window.long_line {
            info.push_str(
                "\n[long line preview is incomplete; do not treat it as the full source line]",
            );
        }
        let loaded = crate::context::nested_agents_for_read(
            std::path::Path::new(&path),
            &crate::agent::tools::loaded_context_from(&self.context_tracker),
        );
        let loaded_paths: Vec<std::path::PathBuf> =
            loaded.iter().map(|(path, _)| path.clone()).collect();
        crate::agent::tools::mark_context_loaded_in(&self.context_tracker, &loaded_paths);

        let info = if loaded.is_empty() {
            info
        } else {
            format!(
                "{}\n\n{}",
                info,
                crate::agent::tools::format_context_reminder(&loaded).unwrap_or_default()
            )
        };

        let loaded_paths = loaded_paths
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect::<Vec<_>>();

        let info = match coaching {
            Some(msg) => format!("{}\n\n{}", msg, info),
            None => info,
        };
        crate::agent::tools::register_read_context_metadata(&info, loaded_paths);
        READ_DISPLAY_ARTIFACTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                info.clone(),
                source_artifact(&path, window.source, window.long_line),
            );

        Ok(rig::tool::ToolOutput::text(info))
    }
}

fn display_start(start: usize, total_lines: usize) -> usize {
    if total_lines == 0 { 0 } else { start + 1 }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "multimodal")]
    use rig::completion::message::ToolResultContent;
    #[cfg(feature = "multimodal")]
    use rig::tool::Tool;

    #[cfg(feature = "multimodal")]
    use super::ReadTool;
    use super::display_start;
    #[cfg(feature = "multimodal")]
    use crate::agent::tools::ReadArgs;

    #[test]
    fn source_artifact_preserves_basename_and_exact_excerpt() {
        for name in ["main.rs", "Makefile", ".gitignore"] {
            let artifact =
                super::source_artifact(&format!("/tmp/project/{name}"), "second\r\n".into(), false);
            assert_eq!(artifact.label, name);
            assert_eq!(artifact.contents, "second\r\n");
        }
        assert!(
            super::source_artifact("file", "preview".into(), true)
                .label
                .contains("truncated")
        );
    }

    #[tokio::test]
    async fn text_read_registers_source_snapshot_not_formatted_output() {
        use rig::tool::Tool;
        let path = std::env::temp_dir().join(format!("zerostack-read-{}.rs", uuid::Uuid::new_v4()));
        std::fs::write(&path, "// first\nfn main() {}\n// last\n").unwrap();
        let tool = super::ReadTool::new(None, None, None, 2000);
        let output = tool
            .call(
                &mut rig::tool::ToolContext::new(),
                crate::agent::tools::ReadArgs {
                    path: path.to_string_lossy().into_owned(),
                    offset: Some(2),
                    limit: Some(1),
                },
            )
            .await
            .unwrap()
            .into_content();
        let rig::completion::message::ToolResultContent::Text(text) = output.first().unwrap()
        else {
            panic!("expected text output");
        };
        assert!(text.text.contains("File:"));
        let snapshot = super::take_read_display_artifact(&text.text).unwrap();
        assert_eq!(snapshot.contents, "fn main() {}\n");
        assert_eq!(snapshot.label, path.file_name().unwrap().to_str().unwrap());
        assert!(super::take_read_display_artifact(&text.text).is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn display_start_handles_empty_file() {
        assert_eq!(display_start(0, 0), 0);
    }

    #[cfg(feature = "multimodal")]
    #[tokio::test]
    async fn image_read_becomes_rig_image_tool_content() {
        let path =
            std::env::temp_dir().join(format!("zerostack-read-{}.png", uuid::Uuid::new_v4()));
        let bytes = crate::extras::image_validate::test_png();
        std::fs::write(&path, bytes).unwrap();
        let tool = ReadTool::new(None, None, None, 2000);

        let output = tool
            .call(
                &mut rig::tool::ToolContext::new(),
                ReadArgs {
                    path: path.to_string_lossy().to_string(),
                    offset: None,
                    limit: None,
                },
            )
            .await
            .unwrap();
        let content = output.into_content();

        assert!(matches!(
            content.first().unwrap(),
            ToolResultContent::Text(_)
        ));
        assert!(matches!(
            content.iter().nth(1),
            Some(ToolResultContent::Image(_))
        ));
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(feature = "multimodal")]
    #[tokio::test]
    async fn an_audio_read_carries_the_recording_in_the_same_turn() {
        let path =
            std::env::temp_dir().join(format!("zerostack-read-audio-{}.wav", uuid::Uuid::new_v4()));
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&36u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&0u32.to_le_bytes());
        std::fs::write(&path, &wav).unwrap();
        let tool = ReadTool::new(None, None, None, 2000)
            .with_audio(super::AudioRoute::Codex, "audio-test");
        assert!(tool.description().contains("Listen to audio"));
        let output = tool
            .call(
                &mut rig::tool::ToolContext::new(),
                ReadArgs {
                    path: path.to_string_lossy().to_string(),
                    offset: None,
                    limit: None,
                },
            )
            .await
            .expect("an audio read succeeds");
        let debug = format!("{output:?}");
        assert!(debug.contains("text"), "{debug}");
        assert!(
            debug.contains("json"),
            "the recording must ride the same turn as a marker part: {debug}"
        );
        std::fs::remove_file(path).unwrap();
    }

    /// The model plans its reads against the window: the result says what is
    /// left of it once this recording is on the wire.
    #[cfg(feature = "multimodal")]
    #[test]
    fn an_audio_read_reports_what_is_left_of_the_window() {
        // The snapshot is process-wide, so the lock spans the read. Building a
        // runtime here keeps the guard out of an `async fn`, where holding it
        // across the await would be a lint.
        let _guard = crate::session::audio::test_lock();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            let path = std::env::temp_dir().join(format!(
                "zerostack-read-window-{}.wav",
                uuid::Uuid::new_v4()
            ));
            // One second of 8 kHz mono 16-bit audio.
            let mut wav = Vec::new();
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36u32 + 16_000).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&8000u32.to_le_bytes());
            wav.extend_from_slice(&16000u32.to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&16_000u32.to_le_bytes());
            wav.extend_from_slice(&[0u8; 16_000]);
            std::fs::write(&path, &wav).unwrap();
            // Five minutes of audio already in the transcript.
            let mut session = crate::session::Session::new("openai-codex", "gpt", 10_000);
            session.add_tool_result("read", "earlier");
            let mut earlier =
                crate::session::SessionAttachment::from_stored("a.wav", "a.wav", "audio/wav", 42);
            earlier.duration_ms = Some(5 * 60 * 1000);
            session
                .messages
                .last_mut()
                .unwrap()
                .tool_result
                .as_mut()
                .unwrap()
                .attachments
                .push(earlier);
            session.refresh_audio_usage();
            let tool = ReadTool::new(None, None, None, 2000)
                .with_audio(super::AudioRoute::Codex, "audio-test");
            let output = tool
                .call(
                    &mut rig::tool::ToolContext::new(),
                    ReadArgs {
                        path: path.to_string_lossy().to_string(),
                        offset: None,
                        limit: None,
                    },
                )
                .await
                .expect("an audio read succeeds");
            let text = serde_json::to_string(&output).unwrap();
            std::fs::remove_file(path).unwrap();
            assert!(
                text.contains("Audio window after this recording: 14m 59s left of 20m"),
                "{text}"
            );
        });
    }

    #[cfg(feature = "multimodal")]
    #[tokio::test]
    async fn non_image_binary_still_returns_utf8_error() {
        let path =
            std::env::temp_dir().join(format!("zerostack-read-{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&path, [0xff, 0xfe, 0xfd]).unwrap();
        let tool = ReadTool::new(None, None, None, 2000);

        let error = tool
            .call(
                &mut rig::tool::ToolContext::new(),
                ReadArgs {
                    path: path.to_string_lossy().to_string(),
                    offset: None,
                    limit: None,
                },
            )
            .await
            .unwrap_err();

        assert!(error.to_string().contains("UTF-8") || error.to_string().contains("utf-8"));
        std::fs::remove_file(path).unwrap();
    }

    /// The provider validates the container: a FLAC sent as a data URL is
    /// rejected with a 400 the model cannot act on, so the read says so while
    /// the file can still be converted.
    #[cfg(feature = "multimodal")]
    #[tokio::test]
    async fn an_audio_format_the_route_rejects_is_refused_with_a_conversion_hint() {
        let path =
            std::env::temp_dir().join(format!("zerostack-read-flac-{}.flac", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"fLaC\x00\x00\x00\x22rest").unwrap();
        let tool = ReadTool::new(None, None, None, 2000)
            .with_audio(super::AudioRoute::Codex, "gpt-6.3-astra");
        let error = tool
            .call(
                &mut rig::tool::ToolContext::new(),
                ReadArgs {
                    path: path.to_string_lossy().to_string(),
                    offset: None,
                    limit: None,
                },
            )
            .await
            .expect_err("audio/flac is not on the Responses audio list");
        let message = error.to_string();
        assert!(message.contains("audio/flac"), "{message}");
        assert!(message.contains("ffmpeg"), "{message}");
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(all(test, feature = "multimodal"))]
mod audio_size_tests {
    use super::*;

    /// A sparse WAV of `bytes` length: the header is real, the rest is a hole.
    fn sparse_wav(bytes: u64) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("zerostack-read-big-{}.wav", uuid::Uuid::new_v4()));
        let mut header = Vec::new();
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&16000u32.to_le_bytes());
        header.extend_from_slice(&32000u32.to_le_bytes());
        header.extend_from_slice(&2u16.to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&0u32.to_le_bytes());
        // Write the header first, then extend to `bytes`: std::fs::write truncates,
        // so the other order leaves a 24-byte file.
        std::fs::write(&path, &header).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(bytes).unwrap();
        path
    }

    #[tokio::test]
    async fn an_oversized_recording_is_refused_with_advice() {
        let path = sparse_wav(MAX_INLINE_AUDIO_BYTES + 1);
        let tool = ReadTool::new(None, None, None, 2000);
        let error = tool
            .call(
                &mut rig::tool::ToolContext::new(),
                ReadArgs {
                    path: path.to_string_lossy().to_string(),
                    offset: None,
                    limit: None,
                },
            )
            .await
            .expect_err("a recording above the inline limit is refused");
        let message = format!("{error:?}");
        assert!(message.contains("inline limit"), "{message}");
        assert!(
            message.contains("ffmpeg"),
            "the model needs an actionable instruction: {message}"
        );
        let _ = std::fs::remove_file(path);
    }
}
