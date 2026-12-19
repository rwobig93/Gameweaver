//! Character classes for untrusted text that ends up in files, command lines, spreadsheets
//! and logs.
//!
//! The sets are explicit ranges instead of a Unicode category table: they cover the Cf
//! (format) characters that hide or reorder text, plus the line separators that plain
//! `char::is_control` misses.

/// Invisible Cf (format) characters: bidi controls and isolates, zero width characters, soft
/// hyphen, word joiner, byte order mark, Arabic and Mongolian format characters, interlinear
/// annotation controls and tag characters.
pub fn is_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Line breaks beyond the ASCII ones: next line, line separator and paragraph separator.
pub fn is_unicode_line_break(ch: char) -> bool {
    matches!(ch, '\u{0085}' | '\u{2028}' | '\u{2029}')
}

/// Characters that look like `.`, `/`, `\` or `:` and that some normalising layers (Windows
/// best-fit mapping, unicode normalisation in other tools) turn into the ASCII character.
pub fn is_path_lookalike(ch: char) -> bool {
    matches!(
        ch,
        '\u{2024}'
            | '\u{2025}'
            | '\u{2044}'
            | '\u{2215}'
            | '\u{2216}'
            | '\u{2236}'
            | '\u{2571}'
            | '\u{2572}'
            | '\u{29F5}'
            | '\u{29F8}'
            | '\u{3002}'
            | '\u{A789}'
            | '\u{FE52}'
            | '\u{FE55}'
            | '\u{FE68}'
            | '\u{FF0E}'
            | '\u{FF0F}'
            | '\u{FF1A}'
            | '\u{FF3C}'
            | '\u{FF61}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_match_their_members_only() {
        for ch in ['\u{202E}', '\u{200B}', '\u{FEFF}', '\u{2066}', '\u{00AD}'] {
            assert!(is_format_char(ch), "{ch:?}");
        }
        for ch in ['a', 'é', '日', ' ', '\u{A0}', '\u{2028}'] {
            assert!(!is_format_char(ch), "{ch:?}");
        }
        assert!(is_unicode_line_break('\u{2028}') && is_unicode_line_break('\u{2029}'));
        assert!(!is_unicode_line_break('\n'));
        assert!(is_path_lookalike('\u{FF0F}') && !is_path_lookalike('/'));
        assert!(!is_path_lookalike('é'));
    }
}
