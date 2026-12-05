//! Text cleaning shared by the loader and the interface.
//!
//! Strings that come from model and impulse-response files are untrusted:
//! they may contain terminal escape sequences, control characters, bidi
//! overrides or zero-width marks.  This module is deliberately dependency-free
//! (std only) and lives at the crate root so `crate::nam` and `crate::ui` can
//! both use it without depending on each other.

/// Picks the singular or plural form for a count.
pub(crate) fn plural<'a>(count: u32, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 {
        singular
    } else {
        plural
    }
}

/// Cleans a string that came from a file before it is displayed.
///
/// - ANSI CSI and OSC sequences are removed, including unterminated ones;
/// - control characters are removed, except whitespace controls (tab, newline,
///   carriage return), which become a single space;
/// - format characters (soft hyphen, zero-width and bidi marks, BOM) are
///   removed;
/// - whitespace is collapsed and the ends are trimmed;
/// - the result is truncated to `max_chars` characters, with `…` appended when
///   truncation happened;
/// - wide characters and combining marks are kept.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

/// True when [`clean_text`] would have something to remove from `value`:
/// an escape or other control character, or a format character.
pub(crate) fn needs_cleaning(value: &str) -> bool {
    value.chars().any(|c| c.is_control() || is_format(c))
}

pub fn clean_text(input: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\u{7}' {
                            break;
                        }
                        if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if c.is_control() {
            if c.is_whitespace() {
                out.push(' ');
            }
            continue;
        }
        if is_format(c) {
            continue;
        }
        out.push(c);
    }

    let cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if max_chars == 0 {
        return String::new();
    }
    if cleaned.chars().count() <= max_chars {
        return cleaned;
    }
    let mut truncated: String = cleaned.chars().take(max_chars - 1).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::clean_text;

    #[test]
    fn clean_text_matches_the_study_table() {
        let cases: &[(&str, usize, &str)] = &[
            ("Test Model", 20, "Test Model"),
            ("", 10, ""),
            ("A\0B", 20, "AB"),
            ("A\nB\tC", 20, "A B C"),
            ("  a   b  ", 20, "a b"),
            ("\x1b[31mred\x1b[0m", 20, "red"),
            ("\x1b]0;titre\u{7}x", 20, "x"),
            ("a\u{202e}b", 20, "ab"),
            ("a\u{200b}b", 20, "ab"),
            ("\u{7f}", 10, ""),
            ("\u{2028}", 10, ""),
            ("e\u{301}", 10, "e\u{301}"),
            ("名 前", 10, "名 前"),
            ("🙂", 10, "🙂"),
            ("abcdef", 4, "abc…"),
            (&"x".repeat(200), 10, "xxxxxxxxx…"),
            ("a\tb\nc", 4, "a b…"),
            ("a\x1b", 20, "a"),
            ("a\x1b[31", 20, "a"),
        ];
        for &(input, max_chars, expected) in cases {
            assert_eq!(
                clean_text(input, max_chars),
                expected,
                "input {input:?}, max_chars {max_chars}"
            );
        }
    }

    #[test]
    fn osc_ends_only_at_escape_backslash() {
        // ESC \ is the string terminator; the text after it survives.
        assert_eq!(clean_text("\x1b]0;title\x1b\\x", 20), "x");
        // An ESC inside the OSC that is not followed by a backslash does not end it.
        assert_eq!(clean_text("\x1b]0;title\x1bXy", 20), "");
        // Backslashes inside the OSC do not end it, even when doubled.
        assert_eq!(clean_text("\x1b]0;title\\\\x", 20), "");
    }
}
