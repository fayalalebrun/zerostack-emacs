//! Request-body limits are separate from the context window.
//!
//! Inline media is base64-encoded in every request that carries it, and a
//! gateway may reject the body without reporting a token count. A rejected
//! request drops its oldest inline attachment and retries, leaving the newest
//! one — the upload or tool output the model just asked for — in place.

use super::{AttachmentKind, Session};

/// Whether a provider response says the request body could not be read because
/// it was too large. Gateways spell this as a generic 400 instead of naming a
/// context limit.
pub(crate) fn is_request_body_too_large_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "read body failed",
        "payload too large",
        "request entity too large",
        "request body too large",
        "body too large",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

impl Session {
    /// Drop the oldest inline attachment after the provider rejected a request
    /// as too large, then let the caller send it once more. Returns a note only
    /// when something was actually dropped, so an oversized text transcript
    /// falls through to context-limit recovery.
    pub(crate) fn retry_request_body(&mut self, error: &str) -> Option<String> {
        if !is_request_body_too_large_error(error) {
            return None;
        }
        self.drop_oldest_inline_attachment()
    }

    fn drop_oldest_inline_attachment(&mut self) -> Option<String> {
        let first = self.compacted_context().1;
        let mut candidates = Vec::new();
        for (message_index, message) in self.messages.iter().enumerate().skip(first) {
            for (attachment_index, attachment) in message.attachments.iter().enumerate() {
                if self.attachment_is_inline(attachment) {
                    candidates.push((message_index, false, attachment_index, attachment.kind));
                }
            }
            if let Some(result) = message.tool_result.as_ref() {
                for (attachment_index, attachment) in result.attachments.iter().enumerate() {
                    if self.attachment_is_inline(attachment) {
                        candidates.push((message_index, true, attachment_index, attachment.kind));
                    }
                }
            }
        }
        // The newest attachment is the current upload or the tool result the
        // model just asked for. It stays even when it alone is too large.
        if candidates.len() <= 1 {
            return None;
        }
        let (message_index, in_tool_result, attachment_index, kind) = candidates[0];
        let tokens = {
            let message = &mut self.messages[message_index];
            let attachment = if in_tool_result {
                &mut message
                    .tool_result
                    .as_mut()
                    .expect("candidate has a tool result")
                    .attachments[attachment_index]
            } else {
                &mut message.attachments[attachment_index]
            };
            attachment.request_evicted = true;
            std::mem::take(&mut attachment.token_estimate)
        };
        let message = &mut self.messages[message_index];
        let charge = tokens.min(
            message
                .estimated_tokens
                .saturating_sub(Self::estimate_tokens(&message.content)),
        );
        message.estimated_tokens -= charge;
        self.total_estimated_tokens = self.total_estimated_tokens.saturating_sub(charge);
        if kind == AttachmentKind::Audio {
            self.refresh_audio_usage();
        }
        Some(format!(
            "request size · 1 {} dropped from context · oldest first",
            match kind {
                AttachmentKind::Image => "image",
                AttachmentKind::Audio => "recording",
                AttachmentKind::Document => "document",
                AttachmentKind::Other => "attachment",
            }
        ))
    }

    #[cfg(feature = "multimodal")]
    fn attachment_is_inline(&self, attachment: &super::SessionAttachment) -> bool {
        if attachment.request_evicted || attachment.audio_evicted {
            return false;
        }
        if crate::extras::multimodal::media_refusal(
            &self.provider,
            &self.model,
            attachment.kind,
            Some(&attachment.mime),
        )
        .is_some()
        {
            return false;
        }
        true
    }

    #[cfg(not(feature = "multimodal"))]
    fn attachment_is_inline(&self, _attachment: &super::SessionAttachment) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{AttachmentKind, MessageRole, SessionAttachment};

    fn image(filename: &str) -> SessionAttachment {
        let mut attachment =
            SessionAttachment::from_stored(filename, filename, "image/jpeg", 1_024);
        attachment.token_estimate = 500;
        attachment
    }

    #[test]
    fn oversized_request_errors_drop_the_oldest_attachment_and_keep_the_newest() {
        let mut session = Session::new("opencode-go", "deepseek-v4.1-flash", 1_000_000);
        session.add_message(MessageRole::User, "first");
        session.messages[0].attachments.push(image("old.jpg"));
        session.messages[0].estimated_tokens += 500;
        session.total_estimated_tokens += 500;
        session.add_message(MessageRole::User, "second");
        session.messages[1].attachments.push(image("new.jpg"));
        session.messages[1].estimated_tokens += 500;
        session.total_estimated_tokens += 500;

        let before = session.total_estimated_tokens;
        let error = "ProviderResponseError: status 400 Bad Request: \"Upstream request failed: [400001] The request is invalid: read body failed.\"";
        assert!(
            session
                .retry_request_body("invalid_request_error")
                .is_none()
        );
        let note = session
            .retry_request_body(error)
            .expect("one image is dropped");
        assert!(note.contains("image dropped"), "{note}");
        assert!(session.messages[0].attachments[0].request_evicted);
        assert!(!session.messages[1].attachments[0].request_evicted);
        assert_eq!(session.total_estimated_tokens, before - 500);
        assert_eq!(session.messages[0].attachments[0].token_estimate, 0);
        assert!(
            session.retry_request_body(error).is_none(),
            "the newest attachment stays"
        );
    }

    #[test]
    fn already_evicted_and_summarized_attachments_are_not_candidates() {
        let mut session = Session::new("opencode-go", "deepseek-v4.1-flash", 1_000_000);
        session.add_message(MessageRole::User, "summarized");
        let mut old = image("old.jpg");
        old.request_evicted = true;
        session.messages[0].attachments.push(old);
        session.add_message(MessageRole::User, "first active");
        session.messages[1].attachments.push(image("first.jpg"));
        session.add_message(MessageRole::User, "newest");
        session.messages[2].attachments.push(image("newest.jpg"));
        session.compress("summary".to_string(), 2, 100);
        // The summary + the newest message remain, with a single active image.
        assert!(
            session.retry_request_body("Payload Too Large").is_none(),
            "no older active attachment remains"
        );
    }

    #[test]
    fn evicting_audio_updates_the_audio_window() {
        let _guard = crate::session::audio::test_lock();
        let mut session = Session::new("openai-codex", "gpt-6.3-astra", 1_000_000);
        session.add_message(MessageRole::User, "first");
        let mut old = SessionAttachment::from_stored("old.wav", "old.wav", "audio/wav", 1_024);
        old.kind = AttachmentKind::Audio;
        old.token_estimate = 50;
        session.messages[0].attachments.push(old);
        session.add_message(MessageRole::User, "newest");
        let mut newest = SessionAttachment::from_stored("new.wav", "new.wav", "audio/wav", 1_024);
        newest.kind = AttachmentKind::Audio;
        newest.token_estimate = 50;
        session.messages[1].attachments.push(newest);
        session.refresh_audio_usage();
        let note = session
            .retry_request_body("request body too large")
            .expect("an older recording is dropped");
        assert!(note.contains("recording dropped"), "{note}");
        assert!(session.messages[0].attachments[0].request_evicted);
        assert!(!session.messages[1].attachments[0].request_evicted);
    }
}
