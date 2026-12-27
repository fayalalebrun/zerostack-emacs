use std::path::{Path, PathBuf};

use crate::session::SessionAttachment;

/// Maximum file size for media attachments: 20 MB.
pub const MAX_MEDIA_BYTES: u64 = 20 * 1024 * 1024;

/// Represents a media file attached to a user message.
/// The raw bytes are held in memory and converted to rig message content
/// when the message is submitted.
#[derive(Debug, Clone)]
pub enum MediaAttachment {
    Image {
        path: PathBuf,
        data: Vec<u8>,
        mime: String,
    },
    Audio {
        path: PathBuf,
        data: Vec<u8>,
        mime: String,
    },
    Document {
        path: PathBuf,
        data: Vec<u8>,
        mime: String,
    },
}

impl MediaAttachment {
    pub fn size(&self) -> usize {
        match self {
            MediaAttachment::Image { data, .. }
            | MediaAttachment::Audio { data, .. }
            | MediaAttachment::Document { data, .. } => data.len(),
        }
    }

    pub fn path(&self) -> &Path {
        match self {
            MediaAttachment::Image { path, .. }
            | MediaAttachment::Audio { path, .. }
            | MediaAttachment::Document { path, .. } => path,
        }
    }

    fn data(&self) -> &[u8] {
        match self {
            MediaAttachment::Image { data, .. }
            | MediaAttachment::Audio { data, .. }
            | MediaAttachment::Document { data, .. } => data,
        }
    }

    fn mime(&self) -> &str {
        match self {
            MediaAttachment::Image { mime, .. }
            | MediaAttachment::Audio { mime, .. }
            | MediaAttachment::Document { mime, .. } => mime,
        }
    }
}

pub fn persist_attachment(
    session_id: &str,
    attachment: &MediaAttachment,
) -> std::io::Result<SessionAttachment> {
    let filename = attachment
        .path()
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("attachment");
    persist_bytes(session_id, filename, attachment.mime(), attachment.data())
}

pub fn persist_bytes(
    session_id: &str,
    filename: &str,
    mime: &str,
    data: &[u8],
) -> std::io::Result<SessionAttachment> {
    if data.len() as u64 > MAX_MEDIA_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "attachment exceeds size limit",
        ));
    }
    let mut image_size = None;
    if mime.starts_with("image/") {
        let info = crate::extras::image_validate::validate(data)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "attachment does not contain supported image data",
                )
            })?;
        image_size = Some((info.width, info.height));
        if info.mime != mime {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "attachment MIME type does not match its contents",
            ));
        }
    }
    let dir = crate::session::storage::media_dir(session_id);
    std::fs::create_dir_all(&dir)?;
    let extension = Path::new(filename)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("media");
    // Name the file after its contents: the same bytes attached twice cost one
    // stored copy, and a duplicate stays visible as a duplicate.
    let stored_name = format!(
        "{}-{:x}.{}",
        crate::agent::tools::crc::crc32_hex(data),
        data.len(),
        extension
    );
    let stored_path = dir.join(&stored_name);
    if !stored_path.exists() {
        std::fs::write(&stored_path, data)?;
    }
    Ok(SessionAttachment::new(
        filename,
        stored_name,
        mime,
        data,
        image_size,
    ))
}

pub fn load_persisted_attachment(
    session_id: &str,
    attachment: &SessionAttachment,
) -> std::io::Result<MediaAttachment> {
    let stored_name = Path::new(attachment.stored_name.as_str());
    if stored_name.file_name() != Some(stored_name.as_os_str()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid stored attachment name",
        ));
    }
    let path = crate::session::storage::media_dir(session_id).join(stored_name);
    let data = std::fs::read(&path)?;
    if data.len() as u64 > MAX_MEDIA_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "stored attachment exceeds size limit",
        ));
    }
    let mime = attachment.mime.to_string();
    Ok(if mime.starts_with("image/") {
        let info = crate::extras::image_validate::validate(&data)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "stored image does not contain supported image data",
                )
            })?;
        if info.mime != mime {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "stored image MIME type does not match its contents",
            ));
        }
        MediaAttachment::Image { path, data, mime }
    } else if mime.starts_with("audio/") {
        MediaAttachment::Audio { path, data, mime }
    } else {
        MediaAttachment::Document { path, data, mime }
    })
}

/// Check whether a file extension indicates multi-modal media (not text).
/// Returns the MIME type string if recognized, `None` otherwise.
pub fn detect_media(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "ogg" => Some("audio/ogg"),
        "flac" => Some("audio/flac"),
        "m4a" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "pdf" => Some("application/pdf"),
        _ => None,
    }
}

/// Load a media file from disk. The caller must have already verified the
/// path exists and is a file. Returns an error if the file is too large.
pub fn load_attachment(path: &Path) -> std::io::Result<MediaAttachment> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_MEDIA_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "file too large: {} (max {} bytes)",
                path.display(),
                MAX_MEDIA_BYTES
            ),
        ));
    }

    let data = std::fs::read(path)?;
    let mime = detect_media(path)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unknown media type: {}", path.display()),
            )
        })?
        .to_string();

    // We already know the mime from detect_media — dispatch on the prefix.
    let path = path.to_path_buf();
    Ok(if mime.starts_with("image/") {
        let info = crate::extras::image_validate::validate(&data)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "file does not contain supported image data",
                )
            })?;
        if info.mime != mime {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "image extension does not match its contents",
            ));
        }
        MediaAttachment::Image { path, data, mime }
    } else if mime.starts_with("audio/") {
        MediaAttachment::Audio { path, data, mime }
    } else {
        MediaAttachment::Document { path, data, mime }
    })
}

/// Why an audio container cannot ride `provider`'s wire, or `None` when it can.
///
/// The Responses API reads the MIME out of the data URL and rejects the whole
/// request for a format it does not list, so the gate has to look at the
/// container and not only at whether the model takes audio.
pub fn audio_format_refusal(provider: &str, mime: &str) -> Option<String> {
    if !crate::provider::validates_audio_mime(provider)
        || crate::provider::RESPONSES_AUDIO_MIMES.contains(&mime)
    {
        return None;
    }
    Some(format!(
        "the {provider} route cannot send {mime} recordings (it takes {}). Convert it first with the shell tool, for example: ffmpeg -i <file> -ac 1 -ar 16000 -b:a 32k out.mp3",
        crate::provider::RESPONSES_AUDIO_MIMES.join(", ")
    ))
}

/// Why a piece of media cannot be delivered, or `None` when it can.
///
/// Check the catalog, the wire, and — when `mime` is known — the audio container.
/// Unknown modalities and unknown formats are not an explicit refusal.
pub fn media_refusal(
    provider: &str,
    model: &str,
    kind: crate::session::AttachmentKind,
    mime: Option<&str>,
) -> Option<String> {
    use crate::session::AttachmentKind;
    match kind {
        AttachmentKind::Audio => {
            let model_ok = crate::model_discovery::capabilities(provider, model)
                .and_then(|caps| caps.accepts("audio"))
                .unwrap_or(true);
            if !model_ok {
                return Some(format!("{model} does not accept audio input"));
            }
            if !crate::provider::provider_carries_audio(provider) {
                return Some(format!(
                    "the {provider} route cannot carry audio (no audio part on its wire)"
                ));
            }
            if let Some(reason) = mime.and_then(|mime| audio_format_refusal(provider, mime)) {
                return Some(reason);
            }
            None
        }
        AttachmentKind::Image => {
            let model_ok = crate::model_discovery::capabilities(provider, model)
                .and_then(|caps| caps.accepts("image"))
                .unwrap_or(true);
            (!model_ok).then(|| format!("{model} does not accept image input"))
        }
        AttachmentKind::Document | AttachmentKind::Other => None,
    }
}

/// Whether the route can deliver this attachment.
pub fn model_accepts(provider: &str, model: &str, attachment: &SessionAttachment) -> bool {
    media_refusal(provider, model, attachment.kind, Some(&attachment.mime)).is_none()
}

/// Split freshly loaded media into what the model can accept and what it cannot.
///
/// Returns the accepted media and one warning per refused item. The warnings are
/// for the user: silent dropping would look like a model that ignored them.
pub fn filter_for_model(
    provider: &str,
    model: &str,
    media: Vec<MediaAttachment>,
) -> (Vec<MediaAttachment>, Vec<String>) {
    let mut accepted = Vec::with_capacity(media.len());
    let mut warnings = Vec::new();
    for attachment in media {
        let kind = match &attachment {
            MediaAttachment::Image { .. } => crate::session::AttachmentKind::Image,
            MediaAttachment::Audio { .. } => crate::session::AttachmentKind::Audio,
            MediaAttachment::Document { .. } => crate::session::AttachmentKind::Document,
        };
        let mime = match &attachment {
            MediaAttachment::Image { mime, .. }
            | MediaAttachment::Audio { mime, .. }
            | MediaAttachment::Document { mime, .. } => mime.as_str(),
        };
        let refusal = media_refusal(provider, model, kind, Some(mime));
        if refusal.is_none() {
            accepted.push(attachment);
        } else {
            let name = match &attachment {
                MediaAttachment::Image { path, .. }
                | MediaAttachment::Audio { path, .. }
                | MediaAttachment::Document { path, .. } => path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("attachment")
                    .to_string(),
            };
            let reason = refusal.unwrap_or_default();
            // The warning names the reason, not the modality: "no audio part on
            // its wire" and "does not accept audio input" are different problems
            // with different fixes.
            warnings.push(format!("dropped {name}: {reason}"));
        }
    }
    (accepted, warnings)
}

/// Audio MIME type from a file signature, independent of the file name.
///
/// Reading audio based on its extension alone would misclassify a renamed file,
/// and reading it as text produces either an error or mojibake.
pub fn audio_mime_from_magic(signature: &[u8]) -> Option<&'static str> {
    if signature.len() >= 12 && &signature[..4] == b"RIFF" && &signature[8..12] == b"WAVE" {
        return Some("audio/wav");
    }
    // A bare MPEG frame sync (0xFF 0xEx) is not enough: ordinary binary files
    // start with 0xFF too, and misclassifying them would turn a clear UTF-8
    // error into a bogus audio attachment. Tagged MP3 only.
    if signature.starts_with(b"ID3") {
        return Some("audio/mpeg");
    }
    if signature.starts_with(b"OggS") {
        return Some("audio/ogg");
    }
    if signature.starts_with(b"fLaC") {
        return Some("audio/flac");
    }
    if signature.len() >= 12 && &signature[4..8] == b"ftyp" {
        return Some("audio/mp4");
    }
    None
}
