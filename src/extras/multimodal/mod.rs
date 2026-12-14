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

/// Why a piece of media cannot be delivered, or `None` when it can.
///
/// Both halves must agree. The model decides from the catalog, and the provider
/// decides from its wire: rig encodes audio on chat completions and has no audio
/// part on the Responses API, where it substitutes a text placeholder. Reporting
/// only the model half is what made a recording look attached while the model
/// heard silence.
pub fn media_refusal(
    provider: &str,
    model: &str,
    kind: crate::session::AttachmentKind,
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
    media_refusal(provider, model, attachment.kind).is_none()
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
        let refusal = media_refusal(provider, model, kind);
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

/// A media file a tool has read and wants delivered to the model.
///
/// Tools cannot reach the session, and rig's tool-result content has no audio
/// variant, so audio cannot ride a tool result the way an image can. A tool
/// registers the file here; the session attaches it to the tool-result record,
/// which is what `tool_result_messages` converts into a user message with audio.
#[derive(Debug, Clone)]
pub struct PendingMedia {
    pub path: std::path::PathBuf,
    pub mime: String,
}

static PENDING_MEDIA: std::sync::Mutex<Vec<PendingMedia>> = std::sync::Mutex::new(Vec::new());

/// Record that a tool read `path` and wants `mime` delivered with its result.
pub fn remember_pending_media(path: &Path, mime: &str) {
    let mut guard = PENDING_MEDIA
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if guard.iter().any(|pending| pending.path == path) {
        return;
    }
    guard.push(PendingMedia {
        path: path.to_path_buf(),
        mime: mime.to_string(),
    });
}

/// Take the pending media a tool result refers to.
///
/// Matching is by the path appearing in the result text: the tool has already
/// written the path into its output, and there is no call id to key on. An entry
/// is consumed once, so a repeated read of the same file does not attach twice.
pub fn take_pending_media_for(output: &str) -> Vec<PendingMedia> {
    let mut guard = PENDING_MEDIA
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut taken = Vec::new();
    let mut index = 0;
    while index < guard.len() {
        if output.contains(&guard[index].path.to_string_lossy().to_string()) {
            taken.push(guard.remove(index));
        } else {
            index += 1;
        }
    }
    taken
}

/// Clear the pending list. For tests.
pub fn clear_pending_media() {
    PENDING_MEDIA
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}
