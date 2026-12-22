//! Plain text shared by session persistence, listings, and the Emacs protocol.
use super::SessionTokenUsage;
use chrono::Datelike;
use compact_str::CompactString;
use smallvec::{SmallVec, smallvec};
use unicode_width::UnicodeWidthStr;

use crate::extras::truncate::truncate_cjk;

const TOOL_SUMMARY_MAX: usize = 200;

fn display_value(val: &str) -> String {
    if val.len() <= TOOL_SUMMARY_MAX {
        format!("\"{}\"", val)
    } else {
        format!("\"{}\"", truncate_cjk(val, TOOL_SUMMARY_MAX, "..."))
    }
}

/// Returns the display width of a string in terminal columns.
/// CJK characters typically occupy 2 columns; ASCII occupies 1.
#[inline]
pub(crate) fn display_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Returns the display width of a single character.
#[inline]
pub(crate) fn char_display_width(c: char) -> usize {
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
}
/// Formats a tool call showing only the primary file/command parameter.
pub(crate) fn format_tool_call_summary(name: &str, args: &serde_json::Value) -> String {
    let obj = match args {
        serde_json::Value::Object(map) => map,
        _ => return name.to_string(),
    };

    if name == "task" {
        return format_task_summary(obj);
    }

    let primary_keys: &[&str] = match name {
        "read" | "write" | "edit" | "list_dir" => &["path"],
        "grep" | "code_search" => &["query", "pattern", "path"],
        "find_files" => &["pattern"],
        "bash" | "shell" => &["command"],
        _ => &[],
    };

    let mut shown = Vec::new();
    for key in primary_keys {
        if let Some(serde_json::Value::String(val)) = obj.get(*key) {
            let display_val = if matches!(name, "bash" | "shell") {
                val.clone()
            } else {
                display_value(val)
            };
            shown.push(display_val);
        }
    }

    if shown.is_empty() {
        if let Some((_, serde_json::Value::String(val))) = obj.iter().next() {
            format!("{} {}", name, display_value(val))
        } else {
            name.to_string()
        }
    } else {
        format!("{} {}", name, shown.join(" "))
    }
}

fn format_task_summary(obj: &serde_json::Map<String, serde_json::Value>) -> String {
    let prompts = match obj.get("prompts") {
        Some(serde_json::Value::Array(arr)) => arr,
        _ => return "task".to_string(),
    };
    let parts: Vec<String> = prompts
        .iter()
        .filter_map(|v| v.as_str())
        .map(display_value)
        .collect();
    if parts.is_empty() {
        "task".to_string()
    } else {
        format!("task {}", parts.join(" "))
    }
}

/// Suggests a permission allow pattern for a tool+input combination.
pub(crate) fn suggest_pattern(tool: &str, input: &str) -> String {
    match tool {
        "bash" => {
            let first = input.split_whitespace().next().unwrap_or("*");
            format!("{} *", first)
        }
        "read" | "write" | "edit" | "list_dir" => {
            let expanded = crate::fs::expand_tilde(input);
            let path = std::path::Path::new(&expanded);
            let parent = path
                .parent()
                .map(|p| p.to_string_lossy())
                .unwrap_or(std::borrow::Cow::Borrowed("*"));
            if parent.is_empty() {
                "**".to_string()
            } else {
                format!("{}/**/*", parent)
            }
        }
        "grep" | "find_files" => {
            let first = input.split_whitespace().next().unwrap_or("*");
            format!("{}*", first)
        }
        _ => "*".to_string(),
    }
}
pub fn format_time(rfc3339: &str) -> CompactString {
    let dt = chrono::DateTime::parse_from_rfc3339(rfc3339).ok();
    let dt = match dt {
        Some(dt) => dt,
        None => return CompactString::new(rfc3339),
    };
    let local = dt.with_timezone(&chrono::Local);
    let now = chrono::Local::now();
    if local.date_naive() == now.date_naive() {
        CompactString::new(local.format("%H:%M").to_string())
    } else if local.year() == now.year() {
        CompactString::new(local.format("%b %d %H:%M").to_string())
    } else {
        CompactString::new(local.format("%Y-%m-%d %H:%M").to_string())
    }
}
pub(crate) fn thinking_marker(usage: Option<SessionTokenUsage>) -> Option<String> {
    let tokens = usage?.reasoning_tokens;
    (tokens > 0).then(|| format!("thinking:{}", fmt_tokens(tokens)))
}

pub(crate) fn fmt_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{}ms", ms)
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}k", n / 1000)
    } else {
        n.to_string()
    }
}
pub fn sanitize_output(text: &str) -> CompactString {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.next() {
                Some('[') | Some(']') => {
                    for next in &mut chars {
                        if next.is_ascii_alphabetic() || next == '~' {
                            break;
                        }
                    }
                }
                Some(_) => {}
                None => break,
            }
        } else if c.is_ascii_control() && c != '\n' && c != '\t' && c != '\r' {
            continue;
        } else {
            result.push(c);
        }
    }
    CompactString::from(result)
}
pub(crate) fn word_wrap(text: &str, max_width: usize) -> SmallVec<[CompactString; 4]> {
    if text.is_empty() || max_width == 0 {
        return smallvec![CompactString::from(text)];
    }
    if display_width(text) <= max_width {
        return smallvec![CompactString::from(text)];
    }

    let mut lines: SmallVec<[CompactString; 4]> = SmallVec::new();
    let mut line = String::new();
    let mut line_width: usize = 0;

    for word in text.split_inclusive(char::is_whitespace) {
        let word_trimmed = word.trim_end_matches(char::is_whitespace);
        let word_w = display_width(word);
        let trimmed_w = display_width(word_trimmed);

        if word_trimmed.is_empty() {
            if line_width > 0 && line_width < max_width {
                line.push(' ');
                line_width += 1;
            }
            continue;
        }

        if line_width + word_w <= max_width {
            line.push_str(word);
            line_width += word_w;
        } else if !line.is_empty() && line_width + 1 + trimmed_w <= max_width {
            line.push(' ');
            line.push_str(word_trimmed);
            line_width += 1 + trimmed_w;
            if word.ends_with(char::is_whitespace) {
                line.push(' ');
                line_width += 1;
            }
        } else {
            if !line.is_empty() {
                lines.push(CompactString::from(line.trim_end()));
            }
            line.clear();
            line_width = 0;

            if trimmed_w > max_width {
                for ch in word_trimmed.chars() {
                    let cw = char_display_width(ch);
                    if line_width + cw > max_width && !line.is_empty() {
                        lines.push(CompactString::from(&line));
                        line.clear();
                        line_width = 0;
                    }
                    line.push(ch);
                    line_width += cw;
                }
            } else {
                line.push_str(word_trimmed);
                line_width += trimmed_w;
            }
            if word.ends_with(char::is_whitespace) {
                line.push(' ');
                line_width += 1;
            }
        }
    }

    let trimmed = line.trim_end();
    if !trimmed.is_empty() {
        lines.push(CompactString::from(trimmed));
    }

    if lines.is_empty() {
        lines.push(CompactString::from(text));
    }

    lines
}
