use crate::session::format::{display_width, word_wrap};
#[test]
fn wrap_fits_within_width() {
    let result = word_wrap("hello world", 20);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0], "hello world");
}

#[test]
fn wrap_empty() {
    let result = word_wrap("", 10);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0], "");
}

#[test]
fn wrap_zero_width() {
    let result = word_wrap("hello world", 0);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0], "hello world");
}

#[test]
fn wrap_at_word_boundary() {
    let result = word_wrap("hello world foo bar", 12);
    assert_eq!(result.len(), 2);
    assert_eq!(result[0], "hello world");
    assert_eq!(result[1], "foo bar");
}

#[test]
fn wrap_long_single_word() {
    let result = word_wrap("supercalifragilisticexpialidocious", 10);
    assert!(result.len() > 1);
    for line in &result {
        assert!(display_width(line) <= 10);
    }
}

#[test]
fn wrap_preserves_bullet() {
    let result = word_wrap("  • hello world this is a test with a longer bullet", 20);
    assert!(result[0].contains('•'));
}

#[test]
fn wrap_multiple_spaces() {
    let result = word_wrap("a  b  c", 10);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0], "a  b  c");
}

// ── markdown_to_styled: inline code ─────────────────────────────────
