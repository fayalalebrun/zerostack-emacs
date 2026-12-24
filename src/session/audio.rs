//! The Responses audio window is separate from the text context window.
use super::{AttachmentKind, MessageRole, Session};
use std::sync::Mutex;

const WINDOW_MS: u64 = 20 * 60 * 1000;
const WINDOW_BYTES: u64 = 64 * 1024 * 1024;
const RETRIES: usize = 3;

#[derive(Default, Clone, Copy)]
struct Usage {
    ms: u64,
    bytes: u64,
    clips: usize,
    unknown: usize,
}
impl Usage {
    fn add(&mut self, ms: Option<u64>, bytes: u64) {
        self.ms = self.ms.saturating_add(ms.unwrap_or_default());
        self.bytes = self.bytes.saturating_add(bytes);
        self.clips += 1;
        self.unknown += usize::from(ms.is_none());
    }
}

// Same lifetime as the context_remaining tool's token snapshot.
static USAGE: Mutex<Option<Usage>> = Mutex::new(None);
pub(crate) fn report() -> String {
    let Some(u) = *USAGE.lock().unwrap_or_else(|e| e.into_inner()) else {
        return String::new();
    };
    let left = WINDOW_MS.saturating_sub(u.ms) / 1000;
    let remaining = if u.unknown == 0 {
        format!("{}m {:02}s / 20m", left / 60, left % 60)
    } else {
        format!(
            "unknown ({} unmeasured; at most {}s / 1200s)",
            u.unknown, left
        )
    };
    format!(
        "\nAudio remaining: {remaining}\nActive recordings: {}",
        u.clips
    )
}

impl Session {
    fn responses_audio(&self) -> bool {
        matches!(self.provider.as_str(), "openai-codex" | "codex" | "openai")
    }

    /// Run before loading history into memory. Pending uploads stay together.
    pub(crate) fn preflight_audio(&mut self) -> Option<String> {
        let mut pending = Usage::default();
        #[cfg(feature = "multimodal")]
        for media in &self.pending_media {
            if let crate::extras::multimodal::MediaAttachment::Audio { data, .. } = media {
                pending.add(
                    crate::extras::truncate::wav_duration_ms(data),
                    data.len() as u64,
                );
            }
        }
        self.trim_audio(self.messages.len(), pending, false)
    }

    /// On rejection restore both limits and remove at least one older occurrence. Never remove
    /// the current upload or tool output, even when it alone exceeds the limit.
    pub(crate) fn retry_audio(&mut self, error: &str, attempts: &mut usize) -> Option<String> {
        if *attempts >= RETRIES
            || !error.contains("audio_too_large")
            || !error.contains("The combined audio input is too large")
        {
            return None;
        }
        let start = self
            .messages
            .iter()
            .rposition(|m| m.role == MessageRole::User)?;
        let note = self.trim_audio(start, Usage::default(), true)?;
        *attempts += 1;
        Some(note)
    }

    fn trim_audio(&mut self, protected: usize, mut usage: Usage, rejected: bool) -> Option<String> {
        if !self.responses_audio() {
            *USAGE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return None;
        }
        let first = self.compacted_context().1;
        let mut removed = Usage::default();
        let mut clips = Vec::new();
        for (index, msg) in self.messages.iter_mut().enumerate().skip(first) {
            for clip in msg.attachments.iter_mut().chain(
                msg.tool_result
                    .iter_mut()
                    .flat_map(|r| r.attachments.iter_mut()),
            ) {
                if clip.kind == AttachmentKind::Audio && !clip.audio_evicted {
                    usage.add(clip.duration_ms, clip.size_bytes);
                    if index < protected {
                        clips.push((index, clip));
                    }
                }
            }
        }
        let mut charges = Vec::new();
        for (index, clip) in clips {
            if (!rejected || removed.clips > 0)
                && usage.ms <= WINDOW_MS
                && usage.bytes <= WINDOW_BYTES
            {
                break;
            }
            removed.add(clip.duration_ms, clip.size_bytes);
            usage.ms = usage
                .ms
                .saturating_sub(clip.duration_ms.unwrap_or_default());
            usage.bytes = usage.bytes.saturating_sub(clip.size_bytes);
            usage.unknown -= usize::from(clip.duration_ms.is_none());
            usage.clips -= 1;
            clip.audio_evicted = true;
            charges.push((index, std::mem::take(&mut clip.token_estimate)));
        }
        for (index, tokens) in charges {
            let msg = &mut self.messages[index];
            let charge = tokens.min(
                msg.estimated_tokens
                    .saturating_sub(Self::estimate_tokens(&msg.content)),
            );
            msg.estimated_tokens -= charge;
            self.total_estimated_tokens = self.total_estimated_tokens.saturating_sub(charge);
        }
        tracing::debug!(model = %self.model, active = usage.clips, evicted = removed.clips,
            bytes = usage.bytes, measured_ms = usage.ms, unmeasured = usage.unknown, "audio preflight");
        *USAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(usage);
        (removed.clips > 0).then(|| {
            format!(
                "audio compaction · {} removed from context · {}",
                removed.clips,
                if removed.unknown > 0 {
                    "duration unknown".to_string()
                } else {
                    format!("{}m {:02}s", removed.ms / 60000, removed.ms / 1000 % 60)
                }
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionAttachment;
    const ERROR: &str = "audio_too_large: The combined audio input is too large.";
    fn clip(session: &mut Session, seconds: u64) {
        session.add_message(MessageRole::User, "listen");
        let mut audio = SessionAttachment::from_stored("same.wav", "same.wav", "audio/wav", 42);
        audio.duration_ms = Some(seconds * 1000);
        session.messages.last_mut().unwrap().attachments.push(audio);
    }
    #[test]
    fn retry_fits_a_batch_of_tool_recordings_in_one_pass() {
        let mut s = Session::new("openai-codex", "gpt", 10000);
        for _ in 0..60 {
            clip(&mut s, 20);
        }
        s.add_message(MessageRole::User, "read three more");
        for seconds in [65, 66, 86] {
            s.add_tool_result("read", "recording");
            let mut audio = SessionAttachment::from_stored("new.wav", "new.wav", "audio/wav", 42);
            audio.duration_ms = Some(seconds * 1000);
            s.messages
                .last_mut()
                .unwrap()
                .tool_result
                .as_mut()
                .unwrap()
                .attachments
                .push(audio);
        }
        let mut attempts = 0;
        s.retry_audio(ERROR, &mut attempts).unwrap();
        assert_eq!(attempts, 1);
        assert_eq!(
            s.messages
                .iter()
                .flat_map(|m| &m.attachments)
                .filter(|a| a.audio_evicted)
                .count(),
            11
        );
        assert!(s.preflight_audio().is_none());
    }
    #[test]
    fn window_survives_resume_and_keeps_newest_duplicate() {
        let mut s = Session::new("openai-codex", "gpt", 10000);
        clip(&mut s, 600);
        clip(&mut s, 600);
        assert!(s.preflight_audio().is_none());
        clip(&mut s, 1);
        assert!(s.preflight_audio().is_some());
        let s: Session = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert!(s.messages[0].attachments[0].audio_evicted);
        assert!(!s.messages[1].attachments[0].audio_evicted);
    }
    #[test]
    fn retry_is_specific_bounded_and_protects_current_turn() {
        let mut s = Session::new("codex", "gpt", 10000);
        let mut n = 0;
        clip(&mut s, 1);
        assert!(s.retry_audio(ERROR, &mut n).is_none());
        for _ in 0..4 {
            clip(&mut s, 1);
        }
        assert!(
            s.retry_audio("audio_too_large: The audio input is too long.", &mut n)
                .is_none()
        );
        for _ in 0..3 {
            assert!(s.retry_audio(ERROR, &mut n).is_some());
        }
        assert!(s.retry_audio(ERROR, &mut n).is_none());
        assert!(!s.messages[3].attachments[0].audio_evicted);
    }
}
