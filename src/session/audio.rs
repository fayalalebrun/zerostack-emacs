//! The Responses audio window is separate from the text context window.
use super::{AttachmentKind, Session};
use std::sync::Mutex;

const WINDOW_MS: u64 = 20 * 60 * 1000;
const WINDOW_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Default, Clone, Copy)]
pub(crate) struct Usage {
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

#[cfg(test)]
/// The window snapshot is process-wide, so every test that publishes or reads
/// it holds this lock.
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The window this session last reported, for the audio `read` result.
pub(crate) fn snapshot() -> Option<Usage> {
    *USAGE.lock().unwrap_or_else(|e| e.into_inner())
}

/// One line for a tool result that just read a recording: what is left of the
/// window once that recording is on the wire. The model can size its next read
/// instead of meeting the limit at rejection time.
pub(crate) fn window_after(used: Usage, clip_ms: Option<u64>, clip_bytes: u64) -> String {
    let total_ms = used.ms.saturating_add(clip_ms.unwrap_or_default());
    let total_bytes = used.bytes.saturating_add(clip_bytes);
    if total_ms > WINDOW_MS || total_bytes > WINDOW_BYTES {
        return "This recording fills the audio window: older recordings will be dropped from context to fit.".to_string();
    }
    let left = (WINDOW_MS - total_ms) / 1000;
    let unmeasured = used.unknown + usize::from(clip_ms.is_none());
    match unmeasured {
        0 => format!(
            "Audio window after this recording: {}m {:02}s left of 20m.",
            left / 60,
            left % 60
        ),
        n => format!(
            "Audio window after this recording: at most {}m {:02}s left of 20m ({n} unmeasured).",
            left / 60,
            left % 60
        ),
    }
}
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

/// Whether the route will actually send this recording: a container the wire
/// refuses takes no room in the window.
fn sends_audio(provider: &str, mime: &str) -> bool {
    !crate::provider::validates_audio_mime(provider)
        || crate::provider::RESPONSES_AUDIO_MIMES.contains(&mime)
}

impl Session {
    fn responses_audio(&self) -> bool {
        crate::provider::validates_audio_mime(&self.provider)
    }

    /// Active recordings in the transcript plus uploads not yet attached: what
    /// the next request would carry.
    fn active_usage(&self) -> Usage {
        let mut usage = Usage::default();
        for msg in self.messages.iter().skip(self.compacted_context().1) {
            for clip in msg
                .attachments
                .iter()
                .chain(msg.tool_result.iter().flat_map(|r| r.attachments.iter()))
            {
                if clip.kind == AttachmentKind::Audio
                    && !clip.audio_evicted
                    && !clip.request_evicted
                    && sends_audio(&self.provider, &clip.mime)
                {
                    usage.add(clip.duration_ms, clip.size_bytes);
                }
            }
        }
        #[cfg(feature = "multimodal")]
        for media in &self.pending_media {
            if let crate::extras::multimodal::MediaAttachment::Audio { data, .. } = media {
                usage.add(
                    crate::extras::truncate::wav_duration_ms(data),
                    data.len() as u64,
                );
            }
        }
        usage
    }

    /// Publish the window as it stands now, so `get_context_remaining` and an
    /// audio `read` describe the budget the next request faces instead of the
    /// one at the last trim. Call it after attaching media to the transcript.
    pub(crate) fn refresh_audio_usage(&mut self) {
        if !self.responses_audio() {
            return;
        }
        let usage = self.active_usage();
        *USAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(usage);
    }

    /// Run before loading history into memory. Pending uploads stay together.
    pub(crate) fn preflight_audio(&mut self) -> Option<String> {
        self.trim_audio(false)
    }

    /// On rejection remove older recordings until the request fits the window
    /// again, then let the caller send it once more. Returns None when nothing
    /// is left to remove, so a single recording that alone exceeds the window
    /// reaches the user as the provider's error.
    pub(crate) fn retry_audio(&mut self, error: &str) -> Option<String> {
        if !error.contains("audio_too_large")
            || !error.contains("The combined audio input is too large")
        {
            return None;
        }
        self.trim_audio(true)
    }

    /// Drop the oldest active recordings until the request fits the window, or
    /// until only the newest one is left. `rejected` means the provider refused
    /// a request the estimate accepted, so one recording goes before the
    /// estimate is trusted again.
    ///
    /// The newest recording is the current upload or the tool output the model
    /// just asked for; it stays even when it alone exceeds the window.
    fn trim_audio(&mut self, rejected: bool) -> Option<String> {
        if !self.responses_audio() {
            *USAGE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return None;
        }
        let first = self.compacted_context().1;
        let mut usage = self.active_usage();
        let mut removed = Usage::default();
        let mut clips = Vec::new();
        let provider = self.provider.clone();
        for (index, msg) in self.messages.iter_mut().enumerate().skip(first) {
            for clip in msg.attachments.iter_mut().chain(
                msg.tool_result
                    .iter_mut()
                    .flat_map(|r| r.attachments.iter_mut()),
            ) {
                if clip.kind == AttachmentKind::Audio
                    && !clip.audio_evicted
                    && !clip.request_evicted
                    && sends_audio(&provider, &clip.mime)
                {
                    clips.push((index, clip));
                }
            }
        }
        let keep = clips.len().saturating_sub(1);
        let mut charges = Vec::new();
        for (position, (index, clip)) in clips.into_iter().enumerate() {
            if position == keep {
                break;
            }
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
    use crate::session::{MessageRole, SessionAttachment};
    const ERROR: &str = "audio_too_large: The combined audio input is too large.";
    fn clip(session: &mut Session, seconds: u64) {
        session.add_message(MessageRole::User, "listen");
        let mut audio = SessionAttachment::from_stored("same.wav", "same.wav", "audio/wav", 42);
        audio.duration_ms = Some(seconds * 1000);
        session.messages.last_mut().unwrap().attachments.push(audio);
    }
    /// A recording the model read inside the turn that is still running.
    fn recording(session: &mut Session, seconds: u64) {
        session.add_tool_result("read", "recording");
        let mut audio = SessionAttachment::from_stored("new.wav", "new.wav", "audio/wav", 42);
        audio.duration_ms = Some(seconds * 1000);
        session
            .messages
            .last_mut()
            .unwrap()
            .tool_result
            .as_mut()
            .unwrap()
            .attachments
            .push(audio);
    }
    #[test]
    fn retry_fits_a_batch_of_tool_recordings_in_one_pass() {
        let _guard = test_lock();
        let mut s = Session::new("openai-codex", "gpt", 10000);
        for _ in 0..60 {
            clip(&mut s, 20);
        }
        s.add_message(MessageRole::User, "read three more");
        for seconds in [65, 66, 86] {
            recording(&mut s, seconds);
        }
        assert!(s.retry_audio(ERROR).is_some());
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
        let _guard = test_lock();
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

    /// The wire refuses a container it does not list, so that recording never
    /// rides a request: it must take no room in the window and must not push a
    /// real recording out.
    #[test]
    fn a_container_the_wire_refuses_takes_no_room_in_the_window() {
        let _guard = test_lock();
        let mut s = Session::new("openai-codex", "gpt", 10000);
        clip(&mut s, 19 * 60);
        s.add_tool_result("read", "recording");
        let mut flac =
            SessionAttachment::from_stored("game.flac", "game.flac", "audio/flac", 939_950);
        flac.duration_ms = Some(5 * 60 * 1000);
        s.messages
            .last_mut()
            .unwrap()
            .tool_result
            .as_mut()
            .unwrap()
            .attachments
            .push(flac);
        s.refresh_audio_usage();
        let report = report();
        assert!(report.contains("Audio remaining: 1m 00s / 20m"), "{report}");
        assert!(report.contains("Active recordings: 1"), "{report}");
        assert!(s.preflight_audio().is_none(), "{report}");
    }
    /// One turn labels a sweep and reads its recordings in batches. Every batch
    /// pushes the request past the window, and the turn has to outlive as many
    /// rejections as it takes.
    #[test]
    fn a_long_turn_survives_a_rejection_per_batch() {
        let _guard = test_lock();
        let mut s = Session::new("openai-codex", "gpt", 100000);
        for _ in 0..34 {
            clip(&mut s, 35);
        }
        assert!(s.preflight_audio().is_none());
        s.add_message(MessageRole::User, "label the next batches");
        for batch in 0..6 {
            for _ in 0..5 {
                recording(&mut s, 35);
            }
            assert!(
                s.retry_audio(ERROR).is_some(),
                "batch {batch} could not retry"
            );
            assert!(
                s.preflight_audio().is_none(),
                "batch {batch} is still over the window"
            );
        }
    }
    /// A turn whose own recordings exceed the window drops its oldest ones: a
    /// request that never fits is worse than a turn that forgets.
    #[test]
    fn a_turn_that_alone_exceeds_the_window_drops_its_own_oldest() {
        let _guard = test_lock();
        let mut s = Session::new("openai-codex", "gpt", 100000);
        s.add_message(MessageRole::User, "listen to the whole tape");
        for _ in 0..40 {
            recording(&mut s, 35);
        }
        assert!(s.retry_audio(ERROR).is_some());
        assert!(s.preflight_audio().is_none());
        let active: Vec<_> = s
            .messages
            .iter()
            .flat_map(|m| m.tool_result.iter())
            .flat_map(|r| r.attachments.iter())
            .filter(|a| !a.audio_evicted)
            .collect();
        assert_eq!(active.len(), 34);
        assert!(active.last().is_some());
    }
    /// Dropping never leaves the request without its newest recording, so an
    /// upload longer than the window is answered by the provider, not silently
    /// thrown away.
    #[test]
    fn the_newest_recording_is_never_dropped() {
        let _guard = test_lock();
        let mut s = Session::new("openai-codex", "gpt", 10000);
        clip(&mut s, 1500);
        assert!(s.preflight_audio().is_none());
        assert!(s.retry_audio(ERROR).is_none());
        assert!(!s.messages[0].attachments[0].audio_evicted);
    }
    #[test]
    fn retry_ignores_errors_that_are_not_the_combined_window() {
        let _guard = test_lock();
        let mut s = Session::new("codex", "gpt", 10000);
        clip(&mut s, 1);
        clip(&mut s, 1);
        assert!(
            s.retry_audio("audio_too_large: The audio input is too long.")
                .is_none()
        );
        assert!(!s.messages[0].attachments[0].audio_evicted);
    }
    /// `get_context_remaining` describes the window as the transcript stands
    /// now, not as it stood at the last trim.
    #[test]
    fn attaching_a_recording_publishes_the_live_window() {
        let _guard = test_lock();
        let mut s = Session::new("openai-codex", "gpt", 10_000);
        clip(&mut s, 30);
        s.refresh_audio_usage();
        assert!(report().contains("Active recordings: 1"), "{}", report());
        recording(&mut s, 30);
        s.refresh_audio_usage();
        let report = report();
        assert!(
            report.contains("Audio remaining: 19m 00s / 20m"),
            "{report}"
        );
        assert!(report.contains("Active recordings: 2"), "{report}");
    }
    /// An evicted recording leaves the budget the next request faces.
    #[test]
    fn an_evicted_recording_leaves_the_published_window() {
        let _guard = test_lock();
        let mut s = Session::new("openai-codex", "gpt", 10_000);
        clip(&mut s, 600);
        clip(&mut s, 600);
        s.refresh_audio_usage();
        clip(&mut s, 60);
        assert!(s.preflight_audio().is_some());
        let report = report();
        assert!(report.contains("Audio remaining: 9m 00s / 20m"), "{report}");
        assert!(report.contains("Active recordings: 2"), "{report}");
    }
    #[test]
    fn window_after_sizes_the_next_read() {
        let used = Usage {
            ms: 10 * 60 * 1000,
            bytes: 0,
            clips: 3,
            unknown: 0,
        };
        assert_eq!(
            window_after(used, Some(60_000), 1_024),
            "Audio window after this recording: 9m 00s left of 20m."
        );
        assert!(
            window_after(used, Some(11 * 60 * 1000), 1_024).contains("fills the audio window"),
            "a recording that does not fit says so"
        );
        assert!(window_after(used, None, 1_024).contains("unmeasured"));
    }
}
