//! What audit summaries may say about an object, a change or a command.
//!
//! Summaries name objects and fields. They never hold secrets, file contents, argument
//! values or whole commands.

use super::sink::escape_text;
use crate::servers::console::redact;

const MAX_LABEL_CHARS: usize = 96;
const MAX_WORD_CHARS: usize = 32;

/// Text a person chose, such as an object's name or a path, as a summary shows it: values
/// that look secret redacted, control characters escaped and the length limited.
pub fn label(text: &str) -> String {
    escape_text(&redact(text), MAX_LABEL_CHARS)
}

/// `a`, `a and b` or `a, b and c`.
pub fn list<S: AsRef<str>>(items: &[S]) -> String {
    let items: Vec<&str> = items.iter().map(AsRef::as_ref).collect();
    match items.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// "changed name and memory of server Alpha" for the `fields` flagged as changed, or
/// "saved server Alpha without changes".
pub fn changed(object: &str, fields: &[(&str, bool)]) -> String {
    let names: Vec<&str> = fields
        .iter()
        .filter_map(|&(name, changed)| changed.then_some(name))
        .collect();
    if names.is_empty() {
        format!("saved {object} without changes")
    } else {
        format!("changed {} of {object}", list(&names))
    }
}

/// The first word of a console or RCON command when it looks like a command name. Anything
/// else, such as a number or `name=value`, may be a password and is not repeated.
pub fn command_word(line: &str) -> Option<&str> {
    let word = line.split_whitespace().next()?;
    let name = word.strip_prefix('/').unwrap_or(word);
    let looks_like_a_command = word.len() <= MAX_WORD_CHARS
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphabetic() || matches!(c, '_' | '-' | '.'));
    looks_like_a_command.then_some(word)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_cannot_forge_entries_or_carry_secrets() {
        let secret = ["hunter", "2"].concat();
        let shown = label(&format!("a\r\nb\u{2028}c\u{202e} password={secret}"));
        assert!(
            !shown.contains(['\r', '\n', '\u{2028}', '\u{202e}']),
            "{shown}"
        );
        assert!(!shown.contains(&secret), "{shown}");
        assert!(label(&"x".repeat(500)).len() <= MAX_LABEL_CHARS + 3);
    }

    #[test]
    fn changes_read_as_one_sentence() {
        assert_eq!(
            changed("server Alpha", &[("name", true), ("memory", true)]),
            "changed name and memory of server Alpha"
        );
        assert_eq!(list(&["a", "b", "c"]), "a, b and c");
        assert_eq!(
            changed("server Alpha", &[("name", false)]),
            "saved server Alpha without changes"
        );
    }

    #[test]
    fn only_a_command_name_is_repeated() {
        assert_eq!(command_word("  say hello"), Some("say"));
        assert_eq!(command_word("/save-all"), Some("/save-all"));
        for hidden in ["", "1234", "p4ssw0rd", "key=value", "name:value x", "!x"] {
            assert_eq!(command_word(hidden), None, "{hidden}");
        }
        assert_eq!(command_word(&"a".repeat(MAX_WORD_CHARS + 1)), None);
    }
}
