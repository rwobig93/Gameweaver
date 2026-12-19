//! Cleaning of untrusted console text before it leaves the host and before it reaches a
//! browser.
//!
//! Game output and RCON replies are untrusted. [`clean_line`] keeps printable text, tabs and
//! ANSI colour sequences (`ESC [ <digits and ;> m`) and drops everything a terminal or a
//! browser could act on: NUL and every other C0 control, DEL, C1 controls (including the
//! 8-bit CSI), every other escape sequence (cursor movement, OSC titles, hyperlinks and
//! clipboard writes, device queries) and the Unicode bidirectional embedding, override and
//! isolate characters that can make text read differently from how it is stored.

/// Longest ANSI colour sequence kept, parameters included; longer ones are dropped.
const MAX_SGR_PARAMS: usize = 32;

/// Whether `c` is a bidirectional embedding, override or isolate control (U+202A to U+202E,
/// U+2066 to U+2069).
pub const fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// `text` without control characters, escape sequences other than colours, and bidi
/// controls, cut to at most `max_bytes` on a character boundary. With `keep_newlines` line
/// feeds stay (multi-line RCON replies); carriage returns are always dropped.
pub fn clean_text(text: &str, max_bytes: usize, keep_newlines: bool) -> String {
    let mut out = String::with_capacity(text.len().min(max_bytes));
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let kept: Option<&str> = match c {
            '\t' => Some("\t"),
            '\n' if keep_newlines => Some("\n"),
            '\u{1B}' => {
                let sequence = escape_sequence(&mut chars);
                push_bounded(&mut out, sequence.as_deref().unwrap_or(""), max_bytes);
                continue;
            }
            c if c.is_control() || is_bidi_control(c) => None,
            _ => {
                let mut buf = [0_u8; 4];
                if !push_bounded(&mut out, c.encode_utf8(&mut buf), max_bytes) {
                    break;
                }
                continue;
            }
        };
        if let Some(kept) = kept
            && !push_bounded(&mut out, kept, max_bytes)
        {
            break;
        }
    }
    out
}

/// One console line: [`clean_text`] without line breaks.
pub fn clean_line(text: &str, max_bytes: usize) -> String {
    clean_text(text, max_bytes, false)
}

/// Whether `text` would come out of [`clean_line`] unchanged (apart from the length cap).
pub fn is_clean_line(text: &str) -> bool {
    clean_line(text, usize::MAX) == text
}

fn push_bounded(out: &mut String, piece: &str, max_bytes: usize) -> bool {
    if out.len() + piece.len() > max_bytes {
        return false;
    }
    out.push_str(piece);
    true
}

/// Consumes the escape sequence after an `ESC` and returns it when it is a colour sequence
/// worth keeping. Every other sequence is consumed and dropped, so its parameters never show
/// up as text either.
fn escape_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    match chars.peek().copied() {
        Some('[') => {
            chars.next();
            let mut params = String::new();
            // CSI: parameter and intermediate bytes 0x20..=0x3F, then a final byte 0x40..=0x7E.
            while let Some(&c) = chars.peek() {
                match c {
                    '\u{20}'..='\u{3F}' => {
                        chars.next();
                        params.push(c);
                    }
                    '\u{40}'..='\u{7E}' => {
                        chars.next();
                        let colour = c == 'm'
                            && params.len() <= MAX_SGR_PARAMS
                            && params.bytes().all(|b| b.is_ascii_digit() || b == b';');
                        return colour.then(|| format!("\u{1B}[{params}m"));
                    }
                    // A broken sequence ends here; the character is handled as text.
                    _ => return None,
                }
            }
            None
        }
        Some(']' | 'P' | 'X' | '^' | '_') => {
            // OSC, DCS, SOS, PM, APC: a string ended by BEL or ESC \.
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '\u{07}' => break,
                    '\u{1B}' => {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                    _ => {}
                }
            }
            None
        }
        Some('\u{20}'..='\u{2F}') => {
            // Intermediate bytes, then one final byte (charset selection such as `ESC ( B`).
            while chars
                .next_if(|c| ('\u{20}'..='\u{2F}').contains(c))
                .is_some()
            {}
            chars.next_if(|c| ('\u{30}'..='\u{7E}').contains(c));
            None
        }
        Some('\u{30}'..='\u{7E}') => {
            // A two-character sequence (keypad modes, resets).
            chars.next();
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_and_bidi_overrides_are_stripped() {
        assert_eq!(clean_line("a\0b\u{7}c\rd\u{7F}e", 100), "abcde");
        assert_eq!(clean_line("tab\tkept", 100), "tab\tkept");
        assert_eq!(clean_line("line\nbreak", 100), "linebreak");
        assert_eq!(clean_text("line\nbreak", 100, true), "line\nbreak");
        assert_eq!(clean_line("user\u{202E}gpj.exe", 100), "usergpj.exe");
        assert_eq!(clean_line("\u{2066}x\u{2069}\u{202A}", 100), "x");
        assert_eq!(clean_line("c1\u{9B}31m\u{85}", 100), "c131m");
    }

    #[test]
    fn colours_stay_and_other_sequences_go() {
        assert_eq!(
            clean_line("\u{1B}[1;31mred\u{1B}[0m", 100),
            "\u{1B}[1;31mred\u{1B}[0m"
        );
        assert_eq!(clean_line("\u{1B}[2J\u{1B}[Hclear", 100), "clear");
        assert_eq!(
            clean_line("\u{1B}]0;title\u{7}after", 100),
            "after",
            "OSC with BEL"
        );
        assert_eq!(
            clean_line("\u{1B}]8;;https://x\u{1B}\\link\u{1B}]8;;\u{1B}\\", 100),
            "link"
        );
        assert_eq!(clean_line("\u{1B}]52;c;Zm9v\u{7}", 100), "");
        assert_eq!(clean_line("\u{1B}(Bx\u{1B}", 100), "x");
        assert_eq!(clean_line("\u{1B}[?25lhidden", 100), "hidden");
        let long = format!("\u{1B}[{}m", "1;".repeat(40));
        assert_eq!(clean_line(&long, 200), "");
    }

    #[test]
    fn the_cap_cuts_on_a_character_boundary() {
        assert_eq!(clean_line("ééé", 5), "éé");
        assert_eq!(clean_line(&"x".repeat(5000), 4096).len(), 4096);
        assert_eq!(clean_line("ab\u{1B}[31m", 4), "ab");
    }

    #[test]
    fn clean_lines_are_recognised() {
        assert!(is_clean_line("plain \u{1B}[32mgreen"));
        assert!(!is_clean_line("bell\u{7}"));
        assert!(!is_clean_line("bidi\u{202E}"));
    }
}
