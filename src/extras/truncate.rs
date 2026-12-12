/// Truncate `s` to at most `max` bytes on a UTF-8 char boundary, appending
/// `marker` so callers know content was capped. Plain `String::truncate` panics
/// mid-character (e.g. on CJK); this walks back to the nearest boundary.
pub(crate) fn truncate_cjk(s: &str, max: usize, marker: &str) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut cut = max;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = s[..cut].to_string();
    out.push_str(marker);
    out
}

/// Keep the first `max` lines of `s`. Returns `(head, total_lines)` where
/// `total_lines` is the original line count. If `total_lines <= max`, `head`
/// equals `s` (no truncation needed). Callers should append a tool-specific
/// recovery hint when truncation occurred.
pub(crate) fn head_lines(s: &str, max: usize) -> (String, usize) {
    let total = s.lines().count();
    if total <= max {
        return (s.to_string(), total);
    }
    let head: String = s.lines().take(max).collect::<Vec<_>>().join("\n");
    (head, total)
}

/// Bytes per token used by the shared estimator. The provider counts a little
/// differently, so this is deliberately round and is only used to bound output.
pub(crate) const APPROX_BYTES_PER_TOKEN: usize = 4;

/// Tokens implied by a byte count, rounded up.
pub(crate) fn approx_tokens_from_bytes(bytes: usize) -> u64 {
    (bytes.div_ceil(APPROX_BYTES_PER_TOKEN)) as u64
}

/// Byte budget implied by a token count.
pub(crate) fn approx_bytes_for_tokens(tokens: u64) -> usize {
    (tokens as usize).saturating_mul(APPROX_BYTES_PER_TOKEN)
}

/// How model-visible text is bounded. The provider declares one of these per
/// model, so every tool answers to the same rule instead of its own cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TruncationPolicy {
    Tokens(u64),
    Bytes(usize),
}

impl TruncationPolicy {
    /// Byte budget this policy allows.
    pub(crate) fn byte_budget(self) -> usize {
        match self {
            TruncationPolicy::Tokens(tokens) => approx_bytes_for_tokens(tokens),
            TruncationPolicy::Bytes(bytes) => bytes,
        }
    }
}

/// Policy used when the model declares none. Matches the value the Codex
/// catalog publishes for current models (10k tokens).
pub(crate) const DEFAULT_TRUNCATION_POLICY: TruncationPolicy = TruncationPolicy::Tokens(10_000);

/// Middle truncation: keep the start and the end, elide the centre.
///
/// Tool output usually carries its signal at both ends — the command echo and
/// the summary line, or the first match and the failure. Dropping only the
/// middle keeps both, unlike head-only truncation.
pub(crate) fn truncate_middle(text: &str, byte_budget: usize, notice: &str) -> String {
    if text.len() <= byte_budget {
        return text.to_string();
    }
    // Reserve room for the notice itself so the result honours the budget.
    let usable = byte_budget.saturating_sub(notice.len() + 2);
    let head_bytes = usable * 3 / 5;
    let tail_bytes = usable.saturating_sub(head_bytes);
    let mut head_end = head_bytes.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len().saturating_sub(tail_bytes);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if tail_start <= head_end {
        // Degenerate budget: fall back to a plain head cut.
        return truncate_cjk(text, head_end, notice);
    }
    format!("{}\n{}\n{}", &text[..head_end], notice, &text[tail_start..])
}

/// Bound `text` to `policy`, keeping both ends.
pub(crate) fn truncate_to_policy(text: &str, policy: TruncationPolicy) -> String {
    let budget = policy.byte_budget();
    if budget == 0 || text.len() <= budget {
        return text.to_string();
    }
    let (limit, unit) = match policy {
        TruncationPolicy::Tokens(tokens) => (tokens, "tokens"),
        TruncationPolicy::Bytes(bytes) => (bytes as u64, "bytes"),
    };
    let notice = format!(
        "[truncated to ~{limit} {unit}; {} bytes elided]",
        text.len().saturating_sub(budget)
    );
    truncate_middle(text, budget, &notice)
}

use std::sync::Mutex;

static TOOL_TRUNCATION_POLICY: Mutex<Option<TruncationPolicy>> = Mutex::new(None);

/// Set the tool-output policy for this process. `None` restores the default.
pub(crate) fn set_tool_truncation_policy(policy: Option<TruncationPolicy>) {
    *TOOL_TRUNCATION_POLICY
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = policy;
}

/// Active tool-output policy: the model's, or the default when none is known.
pub(crate) fn tool_truncation_policy() -> TruncationPolicy {
    TOOL_TRUNCATION_POLICY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or(DEFAULT_TRUNCATION_POLICY)
}

/// Bound tool output by the active policy.
pub(crate) fn apply_tool_policy(text: &str) -> String {
    truncate_to_policy(text, tool_truncation_policy())
}

/// Approximate tokens an image costs once the provider resizes it.
///
/// Follows the provider's tiling rule: a fixed base plus a charge per 512x512
/// tile, capped at four tiles.
pub(crate) fn estimate_image_tokens(width: u32, height: u32) -> u64 {
    let tiles_w = width.max(1).div_ceil(512).min(2) as u64;
    let tiles_h = height.max(1).div_ceil(512).min(2) as u64;
    85 + 170 * tiles_w * tiles_h
}

/// Approximate tokens an audio clip costs. Providers bill audio per second of
/// input; without a duration the byte length is used as a rough stand-in.
pub(crate) fn estimate_audio_tokens(duration_ms: Option<u64>, bytes: usize) -> u64 {
    match duration_ms {
        Some(ms) if ms > 0 => (ms.div_ceil(100)).max(1),
        _ => approx_tokens_from_bytes(bytes).max(1),
    }
}

/// Approximate tokens a document attachment costs.
pub(crate) fn estimate_document_tokens(bytes: usize) -> u64 {
    approx_tokens_from_bytes(bytes).max(1)
}

/// Duration of a WAV payload in milliseconds, read from its `fmt ` and `data`
/// chunks. Returns `None` for other containers, which are estimated by size.
pub(crate) fn wav_duration_ms(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    let mut byte_rate = 0u32;
    let mut data_len = 0u32;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let body = pos + 8;
        if id == b"fmt " && size >= 12 && body + 12 <= bytes.len() {
            byte_rate = u32::from_le_bytes([
                bytes[body + 8],
                bytes[body + 9],
                bytes[body + 10],
                bytes[body + 11],
            ]);
        } else if id == b"data" {
            // A streamed or truncated file may declare more than the buffer holds.
            data_len = size.min(bytes.len().saturating_sub(body)) as u32;
            break;
        }
        pos = body + size + (size & 1);
    }
    if byte_rate == 0 || data_len == 0 {
        return None;
    }
    Some((data_len as u64).saturating_mul(1000) / byte_rate as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn middle_truncation_keeps_both_ends() {
        let text = format!("START{}END", "x".repeat(5_000));
        let out = truncate_to_policy(&text, TruncationPolicy::Bytes(400));
        assert!(out.starts_with("START"), "{out}");
        assert!(out.ends_with("END"), "{out}");
        assert!(out.contains("truncated"), "{out}");
        assert!(out.len() <= 400, "len={} out={out}", out.len());
    }

    #[test]
    fn short_text_is_untouched() {
        let text = "short output";
        assert_eq!(
            truncate_to_policy(text, TruncationPolicy::Tokens(1_000)),
            text
        );
    }

    #[test]
    fn token_policy_maps_to_four_bytes_per_token() {
        assert_eq!(TruncationPolicy::Tokens(10).byte_budget(), 40);
        assert_eq!(TruncationPolicy::Bytes(40).byte_budget(), 40);
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        let text = "é".repeat(1_000);
        let out = truncate_to_policy(&text, TruncationPolicy::Bytes(60));
        assert!(out.len() <= 60, "len={}", out.len());
        assert!(out.starts_with('é'));
    }

    #[test]
    fn policy_is_settable_and_restorable() {
        set_tool_truncation_policy(Some(TruncationPolicy::Tokens(5)));
        assert_eq!(tool_truncation_policy(), TruncationPolicy::Tokens(5));
        set_tool_truncation_policy(None);
        assert_eq!(tool_truncation_policy(), DEFAULT_TRUNCATION_POLICY);
    }

    #[test]
    fn image_tokens_grow_with_area_and_are_bounded() {
        let small = estimate_image_tokens(256, 256);
        let large = estimate_image_tokens(2_000, 2_000);
        assert!(large >= small);
        assert!(large <= 85 + 170 * 4);
    }

    #[test]
    fn audio_tokens_prefer_duration_then_bytes() {
        assert_eq!(estimate_audio_tokens(Some(2_000), 10), 20);
        assert_eq!(estimate_audio_tokens(None, 400), 100);
        assert_eq!(estimate_audio_tokens(Some(0), 400), 100);
    }

    #[test]
    fn wav_duration_is_read_from_header() {
        // 8 kHz, mono, 16-bit PCM => 16000 bytes per second of audio.
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&0u32.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes()); // byte rate
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend(std::iter::repeat_n(0u8, 16_000));

        assert_eq!(wav_duration_ms(&wav), Some(1_000));
    }

    #[test]
    fn non_wav_payload_has_no_duration() {
        assert_eq!(wav_duration_ms(b"not audio at all"), None);
    }
}
