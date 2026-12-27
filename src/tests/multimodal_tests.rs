#![cfg(feature = "multimodal")]

use crate::extras::multimodal::{
    MediaAttachment, detect_media, load_attachment, load_persisted_attachment, persist_attachment,
};
use std::path::Path;

// --- detect_media tests ---

#[test]
fn detect_media_image_extensions() {
    assert_eq!(detect_media(Path::new("photo.png")), Some("image/png"));
    assert_eq!(detect_media(Path::new("photo.jpg")), Some("image/jpeg"));
    assert_eq!(detect_media(Path::new("photo.jpeg")), Some("image/jpeg"));
    assert_eq!(detect_media(Path::new("photo.GIF")), Some("image/gif"));
    assert_eq!(detect_media(Path::new("photo.webp")), Some("image/webp"));
}

#[test]
fn detect_media_audio_extensions() {
    assert_eq!(detect_media(Path::new("song.mp3")), Some("audio/mpeg"));
    assert_eq!(detect_media(Path::new("song.wav")), Some("audio/wav"));
    assert_eq!(detect_media(Path::new("song.ogg")), Some("audio/ogg"));
    assert_eq!(detect_media(Path::new("song.flac")), Some("audio/flac"));
    assert_eq!(detect_media(Path::new("song.m4a")), Some("audio/mp4"));
    assert_eq!(detect_media(Path::new("song.aac")), Some("audio/aac"));
}

#[test]
fn detect_media_document_extension() {
    assert_eq!(detect_media(Path::new("doc.pdf")), Some("application/pdf"));
}

#[test]
fn detect_media_unknown_returns_none() {
    assert_eq!(detect_media(Path::new("code.rs")), None);
    assert_eq!(detect_media(Path::new("README.md")), None);
    assert_eq!(detect_media(Path::new("script.sh")), None);
    assert_eq!(detect_media(Path::new("Dockerfile")), None);
    assert_eq!(detect_media(Path::new("data.txt")), None);
}

#[test]
fn detect_media_no_extension_returns_none() {
    assert_eq!(detect_media(Path::new("Makefile")), None);
    assert_eq!(detect_media(Path::new("/usr/bin/binary")), None);
}

// --- load_attachment tests ---

#[test]
fn load_attachment_file_not_found() {
    let err = load_attachment(Path::new("/nonexistent/file.png")).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn load_attachment_unknown_media_type() {
    let err = load_attachment(Path::new("Cargo.toml")).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn load_attachment_rejects_malformed_image() {
    let path = std::env::temp_dir().join(format!("zerostack-bad-{}.png", uuid::Uuid::new_v4()));
    std::fs::write(&path, b"\x89PNG\r\n\x1a\ninvalid").unwrap();

    let error = load_attachment(&path).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn load_attachment_success_for_small_media() {
    let dir = std::env::temp_dir();
    let path = dir.join("zerostack_test_media.png");
    let png = crate::extras::image_validate::test_png();
    std::fs::write(&path, &png).unwrap();
    let result = load_attachment(&path);
    let _ = std::fs::remove_file(&path);
    assert!(result.is_ok(), "expected Ok, got {result:?}");
    let att = result.unwrap();
    assert_eq!(att.size(), png.len());
    assert_eq!(att.path().to_string_lossy(), path.to_string_lossy());
}

// --- MediaAttachment size and path ---

#[test]
fn media_attachment_size_matches_data_len() {
    let att = MediaAttachment::Image {
        path: Path::new("test.png").to_path_buf(),
        data: vec![0u8; 42],
        mime: "image/png".into(),
    };
    assert_eq!(att.size(), 42);
}

#[test]
fn media_attachment_path_returns_stored_path() {
    let att = MediaAttachment::Audio {
        path: Path::new("/tmp/sound.wav").to_path_buf(),
        data: vec![0u8; 10],
        mime: "audio/wav".into(),
    };
    assert_eq!(att.path(), Path::new("/tmp/sound.wav"));
}

// --- media_to_messages tests ---

#[cfg(feature = "multimodal")]
#[test]
fn media_to_messages_produces_user_messages() {
    use crate::agent::runner::media_to_messages;
    use rig::completion::Message;
    use rig::completion::message::{DocumentSourceKind, UserContent};

    let media = vec![
        MediaAttachment::Image {
            path: Path::new("photo.png").to_path_buf(),
            data: vec![1, 2, 3],
            mime: "image/png".into(),
        },
        MediaAttachment::Document {
            path: Path::new("doc.pdf").to_path_buf(),
            data: vec![4, 5, 6],
            mime: "application/pdf".into(),
        },
    ];

    let messages = media_to_messages(&media);
    assert_eq!(messages.len(), 2);

    for msg in &messages {
        assert!(
            matches!(msg, Message::User { .. }),
            "expected User message, got {msg:?}"
        );
    }

    let Message::User { content } = &messages[0] else {
        unreachable!()
    };
    let UserContent::Image(image) = content.first().unwrap() else {
        panic!("expected image content")
    };
    assert!(matches!(image.data, DocumentSourceKind::Base64(_)));

    let Message::User { content } = &messages[1] else {
        unreachable!()
    };
    let UserContent::Document(document) = content.first().unwrap() else {
        panic!("expected document content")
    };
    assert!(matches!(
        document.data,
        rig::message::DocumentData::File(DocumentSourceKind::Base64(_))
    ));
}

#[cfg(feature = "multimodal")]
#[test]
fn media_to_messages_empty_vec_returns_empty() {
    use crate::agent::runner::media_to_messages;

    let messages = media_to_messages(&[]);
    assert!(messages.is_empty());
}

#[test]
fn persisted_attachment_survives_serialization_and_reloads_bytes() {
    let dir = std::env::temp_dir().join(format!("zerostack-media-test-{}", uuid::Uuid::new_v4()));
    let previous = crate::session::storage::set_test_data_dir(Some(dir.clone()));
    let png = crate::extras::image_validate::test_png();
    let media = MediaAttachment::Image {
        path: Path::new("clipboard.png").to_path_buf(),
        data: png.clone(),
        mime: "image/png".into(),
    };
    let attachment = persist_attachment("session-1", &media).unwrap();
    let encoded = serde_json::to_string(&attachment).unwrap();
    let decoded = serde_json::from_str(&encoded).unwrap();
    let loaded = load_persisted_attachment("session-1", &decoded).unwrap();

    assert_eq!(loaded.size(), png.len());
    assert_eq!(decoded.filename, "clipboard.png");
    crate::session::storage::set_test_data_dir(previous);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn convert_history_replays_persisted_attachment_with_its_turn() {
    use rig::completion::Message;
    use rig::completion::message::UserContent;

    let dir = std::env::temp_dir().join(format!("zerostack-media-test-{}", uuid::Uuid::new_v4()));
    let previous = crate::session::storage::set_test_data_dir(Some(dir.clone()));
    let media = MediaAttachment::Image {
        path: Path::new("clipboard.png").to_path_buf(),
        data: crate::extras::image_validate::test_png(),
        mime: "image/png".into(),
    };
    let attachment = persist_attachment("session-1", &media).unwrap();
    let mut session = crate::session::Session::new("openai", "model", 100_000);
    session.id = "session-1".into();
    session.add_message(crate::session::MessageRole::User, "What is this?");
    session.messages[0].attachments.push(attachment);

    let history = crate::agent::runner::convert_history(&session);
    assert_eq!(history.len(), 2);
    let Message::User { content } = &history[0] else {
        panic!("expected media user message")
    };
    assert!(matches!(content.first().unwrap(), UserContent::Image(_)));
    assert!(matches!(&history[1], Message::User { .. }));

    crate::session::storage::set_test_data_dir(previous);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn convert_history_replays_image_tool_result() {
    use rig::completion::Message;
    use rig::completion::message::UserContent;

    let dir = std::env::temp_dir().join(format!("zerostack-media-test-{}", uuid::Uuid::new_v4()));
    let previous = crate::session::storage::set_test_data_dir(Some(dir.clone()));
    let mut session = crate::session::Session::new("openai", "model", 100_000);
    session.id = "session-tool-image".into();
    session.add_tool_call_structured(
        "read",
        &serde_json::json!({"path": "image.png"}),
        "call-1",
        None,
    );
    session.add_tool_result_structured("read", "Read image: image.png", "call-1", None);
    let attachment = crate::extras::multimodal::persist_bytes(
        &session.id,
        "image.png",
        "image/png",
        &crate::extras::image_validate::test_png(),
    )
    .unwrap();
    session.messages[1]
        .tool_result
        .as_mut()
        .unwrap()
        .attachments
        .push(attachment);

    let history = crate::agent::runner::convert_history(&session);
    assert_eq!(history.len(), 2);
    let Message::User { content } = &history[1] else {
        panic!("expected tool result user message")
    };
    let UserContent::ToolResult(result) = content.first().unwrap() else {
        panic!("expected tool result")
    };
    assert!(matches!(
        result.content.first().unwrap(),
        rig::completion::message::ToolResultContent::Text(_)
    ));
    assert!(matches!(
        result.content.get(1).unwrap(),
        rig::completion::message::ToolResultContent::Image(_)
    ));

    crate::session::storage::set_test_data_dir(previous);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn convert_history_skips_request_evicted_user_attachment() {
    use rig::completion::Message;

    let dir = std::env::temp_dir().join(format!("zerostack-media-test-{}", uuid::Uuid::new_v4()));
    let previous = crate::session::storage::set_test_data_dir(Some(dir.clone()));
    let media = MediaAttachment::Image {
        path: Path::new("clipboard.png").to_path_buf(),
        data: crate::extras::image_validate::test_png(),
        mime: "image/png".into(),
    };
    let mut attachment = persist_attachment("session-evicted", &media).unwrap();
    attachment.request_evicted = true;
    let mut session = crate::session::Session::new("openai", "model", 100_000);
    session.id = "session-evicted".into();
    session.add_message(crate::session::MessageRole::User, "What is this?");
    session.messages[0].attachments.push(attachment);

    let history = crate::agent::runner::convert_history(&session);
    assert_eq!(history.len(), 2);
    let Message::User { content } = &history[0] else {
        panic!("expected placeholder user message")
    };
    let rig::completion::message::UserContent::Text(text) = content.first().unwrap() else {
        panic!("an evicted attachment is sent as text")
    };
    assert!(text.text.contains("clipboard.png"), "{}", text.text);
    assert!(text.text.contains("request size"), "{}", text.text);

    crate::session::storage::set_test_data_dir(previous);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn convert_history_skips_request_evicted_tool_image() {
    use rig::completion::Message;
    use rig::completion::message::{ToolResultContent, UserContent};

    let dir = std::env::temp_dir().join(format!("zerostack-media-test-{}", uuid::Uuid::new_v4()));
    let previous = crate::session::storage::set_test_data_dir(Some(dir.clone()));
    let mut session = crate::session::Session::new("openai", "model", 100_000);
    session.id = "session-evicted-tool".into();
    session.add_tool_call_structured(
        "read",
        &serde_json::json!({"path": "image.png"}),
        "call-1",
        None,
    );
    session.add_tool_result_structured("read", "Read image: image.png", "call-1", None);
    let mut attachment = crate::extras::multimodal::persist_bytes(
        &session.id,
        "image.png",
        "image/png",
        &crate::extras::image_validate::test_png(),
    )
    .unwrap();
    attachment.request_evicted = true;
    session.messages[1]
        .tool_result
        .as_mut()
        .unwrap()
        .attachments
        .push(attachment);

    let history = crate::agent::runner::convert_history(&session);
    let Message::User { content } = history.last().unwrap() else {
        panic!("expected tool result")
    };
    let UserContent::ToolResult(result) = content.first().unwrap() else {
        panic!("expected tool result")
    };
    assert!(result.content.iter().any(|item| matches!(
        item,
        ToolResultContent::Text(text) if text.text.contains("image dropped from context to fit the request size")
    )));
    assert!(
        !result
            .content
            .iter()
            .any(|item| matches!(item, ToolResultContent::Image(_)))
    );

    crate::session::storage::set_test_data_dir(previous);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn corrupt_persisted_tool_image_replays_as_warning() {
    use rig::completion::Message;
    use rig::completion::message::{ToolResultContent, UserContent};

    let dir = std::env::temp_dir().join(format!("zerostack-media-test-{}", uuid::Uuid::new_v4()));
    let previous = crate::session::storage::set_test_data_dir(Some(dir.clone()));
    let mut session = crate::session::Session::new("openai", "model", 100_000);
    session.id = "session-corrupt-image".into();
    session.add_tool_call_structured(
        "read",
        &serde_json::json!({"path": "image.png"}),
        "call-1",
        None,
    );
    session.add_tool_result_structured("read", "Read image: image.png", "call-1", None);
    let attachment = crate::extras::multimodal::persist_bytes(
        &session.id,
        "image.png",
        "image/png",
        &crate::extras::image_validate::test_png(),
    )
    .unwrap();
    std::fs::write(
        crate::session::storage::media_dir(&session.id).join(&attachment.stored_name),
        b"corrupt",
    )
    .unwrap();
    session.messages[1]
        .tool_result
        .as_mut()
        .unwrap()
        .attachments
        .push(attachment);

    let history = crate::agent::runner::convert_history(&session);
    let Message::User { content } = history.last().unwrap() else {
        panic!("expected tool result")
    };
    let UserContent::ToolResult(result) = content.first().unwrap() else {
        panic!("expected tool result")
    };
    assert!(result.content.iter().any(|item| matches!(
        item,
        ToolResultContent::Text(text) if text.text.contains("failed to load image attachment")
    )));
    assert!(
        !result
            .content
            .iter()
            .any(|item| matches!(item, ToolResultContent::Image(_)))
    );

    crate::session::storage::set_test_data_dir(previous);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persisted_attachment_rejects_path_traversal() {
    let attachment =
        crate::session::SessionAttachment::from_stored("image.png", "../image.png", "image/png", 1);

    let error = load_persisted_attachment("session-1", &attachment).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

#[cfg(feature = "multimodal")]
mod modality_gate {
    use crate::extras::multimodal::{MediaAttachment, filter_for_model, model_accepts};
    use crate::session::{AttachmentKind, SessionAttachment};

    fn audio_attachment() -> SessionAttachment {
        SessionAttachment::new("note.wav", "note.wav", "audio/wav", &[0u8; 128], None)
    }

    fn image_attachment() -> SessionAttachment {
        SessionAttachment::new(
            "shot.png",
            "shot.png",
            "image/png",
            &[1u8; 64],
            Some((8, 8)),
        )
    }

    fn media(name: &str) -> MediaAttachment {
        MediaAttachment::Audio {
            path: std::path::PathBuf::from(name),
            data: vec![0, 1, 2],
            mime: "audio/wav".to_string(),
        }
    }

    #[test]
    fn audio_kind_and_estimates_are_recorded() {
        let attachment = audio_attachment();
        assert_eq!(attachment.kind, AttachmentKind::Audio);
        assert!(attachment.token_estimate > 0);
        assert_eq!(image_attachment().kind, AttachmentKind::Image);
    }

    #[test]
    fn a_model_without_audio_refuses_audio_but_keeps_images() {
        crate::model_discovery::seed_test_discovery();
        // The catalog is authoritative when it knows the model.
        let audio = audio_attachment();
        let image = image_attachment();
        let accepts_audio = model_accepts("openai-codex", "test-discovered", &audio);
        let accepts_image = model_accepts("openai-codex", "test-discovered", &image);
        assert!(accepts_image, "the test model accepts images");
        assert!(!accepts_audio, "the test model is text and image only");
    }

    #[test]
    fn an_unknown_model_is_not_treated_as_text_only() {
        // An absent catalog entry is ignorance, not a refusal: dropping user
        // media on a guess would lose work.
        assert!(model_accepts(
            "openai",
            "some-model-not-in-any-catalog",
            &audio_attachment()
        ));
        assert!(model_accepts(
            "openai",
            "some-model-not-in-any-catalog",
            &image_attachment()
        ));
    }

    #[test]
    fn filtering_reports_every_refused_item_and_keeps_the_rest() {
        crate::model_discovery::seed_test_discovery();
        let refused = vec![media("a.wav"), media("b.wav")];
        let (kept, warnings) = filter_for_model("openai-codex", "test-discovered", refused);
        assert!(kept.is_empty());
        assert_eq!(warnings.len(), 2);
        assert!(
            warnings[0].contains("does not accept audio input"),
            "{warnings:?}"
        );
        assert!(warnings[0].contains("a.wav"), "{warnings:?}");

        let (kept, warnings) = filter_for_model(
            "openai",
            "some-model-not-in-any-catalog",
            vec![media("c.wav")],
        );
        assert_eq!(kept.len(), 1);
        assert!(warnings.is_empty());
    }
}

#[cfg(feature = "multimodal")]
mod audio_delivery {
    use crate::extras::multimodal::audio_mime_from_magic;
    use crate::session::{AttachmentKind, MessageRole, Session};

    fn attach(session: &mut Session, path: &std::path::Path) {
        let part = crate::agent::tools::read::audio_part(
            path.to_str().unwrap(),
            "audio/wav",
            &std::fs::read(path).unwrap(),
        );
        let media = crate::agent::runner::tool_result_media(true, &[part]);
        session.attach_tool_media(&media).unwrap();
    }
    fn wav_bytes(seconds: u32) -> Vec<u8> {
        // 44-byte canonical WAV header, mono 8 kHz 16-bit.
        let data_len = 8_000 * 2 * seconds;
        let mut header = Vec::new();
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&(36 + data_len).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&8_000u32.to_le_bytes());
        header.extend_from_slice(&16_000u32.to_le_bytes());
        header.extend_from_slice(&2u16.to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&data_len.to_le_bytes());
        header.extend(std::iter::repeat_n(0u8, data_len as usize));
        header
    }

    /// A unique WAV path per test, so parallel tests never share a file.
    fn scratch(name: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("zerostack-audio-{name}-{}.wav", std::process::id()));
        std::fs::write(&path, wav_bytes(1)).expect("write wav");
        path
    }

    #[test]
    fn audio_is_detected_by_signature_not_only_by_name() {
        assert_eq!(
            audio_mime_from_magic(b"RIFF\x00\x00\x00\x00WAVEfmt "),
            Some("audio/wav")
        );
        assert_eq!(audio_mime_from_magic(b"ID3\x04\x00"), Some("audio/mpeg"));
        assert_eq!(audio_mime_from_magic(b"OggS\x00\x02"), Some("audio/ogg"));
        assert_eq!(
            audio_mime_from_magic(b"fLaC\x00\x00\x00\x22"),
            Some("audio/flac")
        );
        assert_eq!(
            audio_mime_from_magic(b"\x00\x00\x00\x20ftypM4A "),
            Some("audio/mp4")
        );
        // Arbitrary binary must stay binary, so the reader still reports a
        // UTF-8 error instead of inventing an audio attachment.
        assert_eq!(audio_mime_from_magic(&[0xff, 0xfe, 0xfd]), None);
        assert_eq!(audio_mime_from_magic(b"hello world\n"), None);
    }

    #[tokio::test]
    async fn audio_tool_output_survives_followup_and_reload_on_the_responses_wire() {
        use crate::agent::{
            runner,
            tools::{ReadArgs, ReadTool, read::AudioRoute},
        };
        use base64::Engine;
        use rig::message::{Message, UserContent};
        use rig::tool::Tool;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
        let path = scratch("wire");
        let tool =
            ReadTool::new(None, None, None, 2000).with_audio(AudioRoute::Codex, "audio-test");
        let args = || ReadArgs {
            path: path.display().to_string(),
            offset: None,
            limit: None,
        };
        let read = || async {
            tool.call(&mut rig::tool::ToolContext::new(), args())
                .await
                .unwrap()
                .into_content()
        };
        let (one, two) = tokio::join!(read(), read());
        std::fs::remove_file(&path).unwrap();
        let mut session = Session::new("openai-codex", "audio-test", 128000);
        session.add_message(MessageRole::User, "Listen");
        let mut live = vec![];
        for (id, parts) in [("call_a", one), ("call_b", two)] {
            session.add_tool_call_structured("read", &serde_json::json!({"path":path}), id, None);
            session.add_tool_result_structured("read", "Read audio", id, None);
            session
                .attach_tool_media(&runner::tool_result_media(true, &parts))
                .unwrap();
            live.push(parts);
        }
        let mut history = runner::convert_history(&session);
        let mut iter = live.into_iter();
        for item in &mut history {
            if let Message::User { content } = item
                && let UserContent::ToolResult(result) = &mut content[0]
            {
                result.content = iter.next().unwrap();
            }
        }
        assert!(iter.next().is_none());
        session.add_message(MessageRole::Assistant, "Done");
        let restored: Session =
            serde_json::from_slice(&serde_json::to_vec(&session).unwrap()).unwrap();
        let expected = format!(
            "data:audio/wav;base64,{}",
            base64::prelude::BASE64_STANDARD.encode(wav_bytes(1))
        );
        for history in [
            history,
            runner::convert_history(&session),
            runner::convert_history(&restored),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = rig::providers::openai::OpenAIConfig::new("test")
                .with_base_url(format!("http://{}", listener.local_addr().unwrap()))
                .connect(rig::http_client::ReqwestClient::from(
                    reqwest::Client::builder().no_proxy().build().unwrap(),
                ));
            let agent = rig::agent::AgentBuilder::new(client.responses("audio-test"))
                .tool(
                    ReadTool::new(None, None, None, 2000)
                        .with_audio(AudioRoute::Codex, "audio-test"),
                )
                .build();
            let run = runner::spawn_agent(agent, "continue".into(), history);
            let body = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let mut reader = tokio::io::BufReader::new(listener.accept().await.unwrap().0);
                let mut size = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, n)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        size = n.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; size];
                reader.read_exact(&mut body).await.unwrap();
                reader
                    .get_mut()
                    .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                    .await
                    .unwrap();
                body
            })
            .await
            .unwrap();
            drop(run);
            let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let results = request["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["type"] == "function_call_output")
                .collect::<Vec<_>>();
            assert_eq!(results.len(), 2);
            for result in results {
                assert_eq!(result["output"].as_array().unwrap().len(), 2);
                assert_eq!(result["output"][1]["type"], "input_audio");
                assert_eq!(result["output"][1]["audio_url"], expected);
            }
            assert!(!String::from_utf8(body).unwrap().contains("zerostack_audio"));
        }
        crate::model_discovery::seed_test_discovery();
        session.model = "test-discovered".into();
        let refused = format!("{:?}", runner::convert_history(&session));
        assert!(refused.contains("unavailable in this request"));
        assert!(!refused.contains("data:audio"));
        assert!(
            !ReadTool::new(None, None, None, 2000)
                .with_audio(AudioRoute::Codex, "test-discovered")
                .description()
                .contains("Listen to audio")
        );
        std::fs::remove_dir_all(crate::session::storage::media_dir(&session.id)).unwrap();
    }
    #[test]
    fn a_read_recording_becomes_an_audio_attachment_on_the_tool_result() {
        let path = scratch("attach");
        let mut session = Session::new("openai", "gpt-6.3-astra", 128_000);
        let described = format!("Read audio: {} (audio/wav, 16044 bytes)", path.display());
        session.add_tool_result_structured("read", &described, "call-1", None);
        attach(&mut session, &path);

        let record = session
            .messages
            .last()
            .and_then(|message| message.tool_result.as_ref())
            .expect("tool result was recorded");
        assert_eq!(record.attachments.len(), 1, "the recording is attached");
        let attachment = &record.attachments[0];
        assert_eq!(attachment.kind, AttachmentKind::Audio);
        assert!(
            attachment.token_estimate > 0,
            "audio is billed by duration, so the cost must be recorded"
        );
        assert_eq!(attachment.duration_ms, Some(1_000));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_text_read_attaches_nothing() {
        let mut session = Session::new("openai", "gpt-6.3-astra", 128_000);
        session.add_tool_result_structured("read", "File: a.rs\n\nfn main() {}", "call-2", None);
        let record = session
            .messages
            .last()
            .and_then(|message| message.tool_result.as_ref())
            .expect("tool result was recorded");
        assert!(record.attachments.is_empty());
    }

    #[test]
    fn compaction_says_the_recording_is_gone() {
        let path = scratch("compact");
        let mut session = Session::new("openai", "gpt-6.3-astra", 128_000);
        let described = format!("Read audio: {} (audio/wav, 16044 bytes)", path.display());
        session.add_tool_result_structured("read", &described, "call-3", None);
        attach(&mut session, &path);
        // Media is dropped with the messages that carried it, so the note must
        // appear in the summary the next turn reads.
        session.compress("summary".to_string(), 1, 100);
        let (summary, _) = session.compacted_context();
        let summary = summary.expect("summary");
        assert!(
            summary.contains("audio attachment"),
            "the model must be told the recording is gone: {summary}"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_recording_the_wire_refuses_is_replayed_as_a_note_not_a_data_url() {
        // A FLAC left in the transcript fails every later request: the
        // Responses API rejects the MIME in the data URL, so replay keeps the
        // text and leaves the part out instead.
        let mut session = Session::new("openai-codex", "gpt-6.3-astra", 128_000);
        session.add_message(MessageRole::User, "Listen");
        session.add_tool_call_structured(
            "read",
            &serde_json::json!({"path": "game.flac"}),
            "call-flac",
            None,
        );
        session.add_tool_result_structured("read", "Read audio", "call-flac", None);
        let mut attachment = crate::session::SessionAttachment::from_stored(
            "game.flac",
            "game.flac",
            "audio/flac",
            939_950,
        );
        attachment.kind = AttachmentKind::Audio;
        session
            .messages
            .last_mut()
            .and_then(|message| message.tool_result.as_mut())
            .expect("tool result was recorded")
            .attachments
            .push(attachment);

        let history = format!("{:?}", crate::agent::runner::convert_history(&session));
        assert!(history.contains("unavailable in this request"), "{history}");
        assert!(history.contains("audio/flac"), "{history}");
        assert!(!history.contains("zerostack_audio"), "{history}");
    }
}

#[cfg(feature = "multimodal")]
mod transport_gate {
    use crate::extras::multimodal::{filter_for_model, media_refusal};
    use crate::session::AttachmentKind;

    #[test]
    fn the_patched_codex_route_carries_audio_the_model_accepts() {
        // Before the vendored rig-core patch this returned a refusal: the
        // Responses encoder had no audio part, so rig swapped in a placeholder
        // and the model heard silence without any error.
        assert_eq!(
            media_refusal(
                "openai-codex",
                "gpt-6.3-astra",
                AttachmentKind::Audio,
                Some("audio/wav"),
            ),
            None
        );
    }

    #[test]
    fn a_route_without_an_audio_part_still_refuses_it() {
        let reason = media_refusal(
            "anthropic",
            "gpt-6.3-astra",
            AttachmentKind::Audio,
            Some("audio/wav"),
        )
        .expect("the anthropic wire cannot carry audio");
        assert!(reason.contains("route"), "{reason}");
        assert!(reason.contains("cannot carry audio"), "{reason}");
    }

    #[test]
    fn a_chat_completions_route_carries_audio_the_model_accepts() {
        assert_eq!(
            media_refusal(
                "openai",
                "gpt-6.3-astra",
                AttachmentKind::Audio,
                Some("audio/wav"),
            ),
            None,
            "chat completions encodes input_audio"
        );
    }

    #[test]
    fn the_model_side_still_refuses_audio_where_the_catalog_says_no() {
        crate::model_discovery::seed_test_discovery();
        let reason = media_refusal(
            "openai-codex",
            "test-discovered",
            AttachmentKind::Audio,
            Some("audio/wav"),
        )
        .expect("test-discovered is text and image only");
        assert!(reason.contains("does not accept audio"), "{reason}");
    }

    #[test]
    fn images_are_not_affected_by_the_audio_route_limit() {
        assert_eq!(
            media_refusal("openai-codex", "gpt-6.3-astra", AttachmentKind::Image, None,),
            None
        );
    }

    #[test]
    fn filtering_names_the_reason_it_dropped_media() {
        let (kept, warnings) = filter_for_model(
            "anthropic",
            "gpt-6.3-astra",
            vec![crate::extras::multimodal::MediaAttachment::Audio {
                path: std::path::PathBuf::from("mic-left.wav"),
                data: vec![0, 1, 2],
                mime: "audio/wav".to_string(),
            }],
        );
        assert!(kept.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("mic-left.wav"), "{warnings:?}");
        assert!(
            warnings[0].contains("cannot carry audio"),
            "the warning must name the transport, not just the model: {warnings:?}"
        );
    }

    #[test]
    fn an_audio_container_the_wire_does_not_list_is_refused_with_a_conversion_hint() {
        // The Responses API reads the MIME out of the data URL and rejects the
        // whole request for one it does not list, so a FLAC recording would
        // fail every turn that replays it.
        let reason = media_refusal(
            "openai-codex",
            "gpt-6.3-astra",
            AttachmentKind::Audio,
            Some("audio/flac"),
        )
        .expect("the Responses wire does not take audio/flac");
        assert!(reason.contains("audio/flac"), "{reason}");
        assert!(reason.contains("ffmpeg"), "{reason}");
        assert_eq!(
            media_refusal(
                "openai-codex",
                "gpt-6.3-astra",
                AttachmentKind::Audio,
                Some("audio/mpeg")
            ),
            None
        );
        // A route that sends the container without a MIME check is left alone.
        assert_eq!(
            media_refusal(
                "opencode-go",
                "some-model-not-in-any-catalog",
                AttachmentKind::Audio,
                Some("audio/flac")
            ),
            None
        );
    }
}
