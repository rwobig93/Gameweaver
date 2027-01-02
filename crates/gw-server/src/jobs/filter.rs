//! The filter for the free text of job runs: log lines, results and errors.
//!
//! The texts come from errors of libraries, from answers of other servers and from names people
//! chose, and everyone who may read a run sees them. [`TextFilter::clean`] takes out passwords
//! and tokens, the sign-in data and the query of addresses on the web, IP addresses, paths of
//! this machine and characters that do not show. When in doubt it hides: a readable text that
//! was hidden costs a word, a secret that was shown cannot be taken back.
//!
//! Four numbers with dots can be a version or an address. They stay only right after a word such
//! as `version`, or as a part of a file name, so a job that logs a version says so.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use gw_common::net::Url;
use gw_protocol::console::is_bidi_control;

use crate::audit::diff;

/// Stands for a password, a token or another value nobody should read.
pub const HIDDEN: &str = "[hidden]";
/// Stands for an IP or hardware address.
pub const ADDRESS: &str = "[address]";
/// Stands for a path on this machine.
pub const PATH: &str = "[path]";
/// Stands for the name or mail address of an account.
pub const ACCOUNT: &str = "[account]";
/// Stands for a web address that cannot be read.
pub const LINK: &str = "[link]";
/// Stands for a whole text that the filter does not trust itself with.
pub const WITHHELD: &str = "[text withheld]";

const MARKS: &[&str] = &[HIDDEN, ADDRESS, PATH, ACCOUNT, LINK];
/// Longest text that is looked at, in bytes; the rest is dropped before anything else.
const WINDOW: usize = 8 * 1024;

/// Parts of words after which a secret follows.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "passcode",
    "secret",
    "token",
    "credential",
    "authorization",
    "bearer",
    "cookie",
    "api_key",
    "apikey",
    "private_key",
    "access_key",
    "session_id",
    "sessionid",
    "totp",
    "recovery_code",
];
/// Whole names that take a secret in `name=value`, besides those of the audit log.
const SECRET_NAMES: &[&str] = &[
    "key",
    "auth",
    "pass",
    "pwd",
    "pw",
    "pin",
    "otp",
    "sig",
    "signature",
    "session",
    "sid",
];
/// Words between a secret's name and the secret.
const CONNECTORS: &[&str] = &[
    "=", ":", "=>", "->", "is", "was", "bearer", "basic", "digest", "token",
];

const VERSION_WORDS: &[&str] = &[
    "version", "versions", "ver", "v", "build", "builds", "release",
];
/// What may stand between a version word and its number.
const AFTER_VERSION_WORD: &[&str] = &["is", "was", "now", "=", ":"];
/// What may stand between two versions.
const BETWEEN_VERSIONS: &[&str] = &["to", "and", "or", "than", "->", "=>", "\u{2192}"];
/// What follows a version in the name of a file or a build.
const VERSION_SUFFIXES: &[&str] = &[
    "alpha", "beta", "rc", "pre", "dev", "hotfix", "patch", "release", "snapshot", "build",
    "final", "zip", "jar", "tar", "tgz", "gz", "xz", "7z", "exe", "msi", "linux", "windows", "win",
    "x64", "x86", "amd64", "arm64", "server",
];

/// Length from which a run of letters and digits can be a token.
const TOKEN_MIN: usize = 16;
/// Length from which it is taken for one whatever it looks like.
const TOKEN_LONG: usize = 32;

/// Takes what nobody should read out of free text.
#[derive(Debug, Clone, Default)]
pub struct TextFilter {
    /// Directories whose names may hold spaces, as they can appear in a text.
    dirs: Vec<String>,
}

/// What the words before say about a number with dots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Before {
    Anything,
    VersionWord,
    Version,
}

impl TextFilter {
    /// A filter that knows `dirs` besides the paths it recognizes by their look.
    pub fn new(dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut known = Vec::new();
        for dir in dirs {
            let resolved = std::fs::canonicalize(&dir).ok();
            for dir in [Some(dir), resolved].into_iter().flatten() {
                known.extend(spellings(&dir));
            }
        }
        // The longest first, so a directory inside another one goes as a whole.
        known.sort_by_key(|dir| std::cmp::Reverse(dir.len()));
        known.dedup();
        Self { dirs: known }
    }

    /// `text` on one line, without what nobody should read, in at most `max` bytes.
    pub fn clean(&self, text: &str, max: usize) -> String {
        let once = self.pass(&flatten(text));
        // What the filter wrote has to pass it unchanged. When it does not, two rules got in each
        // other's way and the text may still hold what one of them was to hide.
        let clean = if self.pass(&once) == once {
            once
        } else {
            WITHHELD.to_owned()
        };
        fit(clean, max)
    }

    fn pass(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for dir in &self.dirs {
            text = replace(&text, dir);
        }
        let mut out: Vec<String> = Vec::new();
        let mut before = Before::Anything;
        let mut secret_next = false;
        for word in text.split(' ').filter(|word| !word.is_empty()) {
            if secret_next {
                let connects =
                    CONNECTORS.contains(&bare(word).as_str()) || (word.len() <= 3 && is_sign(word));
                if connects {
                    out.push(word.to_owned());
                    // `password = a b c` has no end that can be told, so the rest goes.
                    if word.contains(['=', ':', '"', '\'', '`']) {
                        out.push(HIDDEN.to_owned());
                        break;
                    }
                    continue;
                }
                out.push(HIDDEN.to_owned());
                if opens_quote(word) {
                    break;
                }
                secret_next = false;
                before = Before::Anything;
                continue;
            }
            let Masked { text, rest_hidden } = mask(word, before);
            before = next_before(before, word, &text);
            secret_next = text == word && is_secret_word(word);
            if out.last() != Some(&text) || !MARKS.contains(&text.as_str()) {
                out.push(text);
            }
            if rest_hidden {
                break;
            }
        }
        out.join(" ")
    }
}

/// A word after the filter.
struct Masked {
    text: String,
    /// The word gives a secret a value, and nobody can tell where that ends.
    rest_hidden: bool,
}

impl Masked {
    const fn plain(text: String) -> Self {
        Self {
            text,
            rest_hidden: false,
        }
    }
}

/// How `dir` can be spelled in a text.
fn spellings(dir: &Path) -> Vec<String> {
    let text = dir.to_string_lossy().into_owned();
    let text = text
        .strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .trim_end_matches(['/', '\\'])
        .to_owned();
    // A root or a name like `data` is no secret, and replacing it would spoil other words.
    if text.len() < 4 || !text.contains(['/', '\\']) {
        return Vec::new();
    }
    vec![
        text.replace('\\', "/"),
        text.replace('\\', r"\\"),
        text.replace('/', r"\"),
        text,
    ]
}

/// `text` with every `dir` replaced by [`PATH`], whatever the case of its ASCII letters.
fn replace(text: &str, dir: &str) -> String {
    let (lower, needle) = (text.to_ascii_lowercase(), dir.to_ascii_lowercase());
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(at) = lower[from..].find(&needle).map(|at| from + at) {
        out.push_str(&text[from..at]);
        out.push_str(PATH);
        from = at + needle.len();
    }
    out.push_str(&text[from..]);
    out
}

/// The start of `text` as words between single spaces, without terminal sequences and characters
/// that do not show. Those could hide a word from the filter.
fn flatten(text: &str) -> String {
    let mut end = text.len().min(WINDOW);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end);
    let mut chars = text[..end].chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' if chars.peek() == Some(&'[') => {
                chars.next();
                while chars.next_if(|c| !matches!(c, '@'..='~')).is_some() {}
                chars.next();
            }
            c if c.is_whitespace() || c.is_control() => out.push(' '),
            c if is_invisible(c) => {}
            c => out.push(c),
        }
    }
    if end < text.len() {
        // The last word may be half of an address whose other half says that it has a password.
        let last = out.rfind(' ').unwrap_or_default();
        out.truncate(last);
    }
    out
}

fn is_invisible(c: char) -> bool {
    is_bidi_control(c)
        || matches!(
            c,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202f}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

/// `text` cut to `max` bytes.
fn fit(mut text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut end = max.saturating_sub(3);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(&"..."[..max.min(3)]);
    text
}

/// `word` in lower case without the punctuation around it.
fn bare(word: &str) -> String {
    let trimmed = word.trim_matches(|c: char| c.is_ascii_punctuation());
    if trimmed.is_empty() {
        word.to_owned()
    } else {
        trimmed.to_lowercase().replace('-', "_")
    }
}

/// Only punctuation, such as a dash between two words.
fn is_sign(word: &str) -> bool {
    word.chars().all(|c| c.is_ascii_punctuation())
}

fn is_secret_word(word: &str) -> bool {
    let word = bare(word);
    SECRET_WORDS.iter().any(|secret| word.contains(secret))
}

/// Whether `name=value` with this name holds a secret.
fn is_secret_name(name: &str) -> bool {
    let name = bare(name);
    SECRET_NAMES.contains(&name.as_str()) || is_secret_word(&name) || diff::is_secret("", &name)
}

/// Whether a quoted text starts in `word` and goes on after it.
fn opens_quote(word: &str) -> bool {
    word.matches('"').count() % 2 == 1
        || (word.starts_with(['\'', '`']) && word.matches(&word[..1]).count() == 1)
}

fn next_before(before: Before, word: &str, masked: &str) -> Before {
    let plain = bare(word);
    // `version, 10.0.0.5` starts something new.
    if word.ends_with([',', ';', '.', ')', ']']) {
        return Before::Anything;
    }
    if VERSION_WORDS.contains(&plain.as_str()) {
        return Before::VersionWord;
    }
    let is_version = masked == word
        && plain.contains('.')
        && plain
            .trim_start_matches('v')
            .starts_with(|c: char| c.is_ascii_digit());
    match before {
        Before::VersionWord if AFTER_VERSION_WORD.contains(&plain.as_str()) => before,
        Before::VersionWord | Before::Version if is_version => Before::Version,
        Before::Version if BETWEEN_VERSIONS.contains(&plain.as_str()) => before,
        _ => Before::Anything,
    }
}

/// Apply every rule to one word.
fn mask(word: &str, before: Before) -> Masked {
    if MARKS.contains(&word) {
        return Masked::plain(word.to_owned());
    }
    if let Some(at) = word.find("://") {
        return mask_link(word, at);
    }
    // `name:password@host`, whatever the password holds.
    if has_account(word) && !parts(word).any(|part| secret_value(part).is_some()) {
        return Masked::plain(ACCOUNT.to_owned());
    }
    mask_parts(word, before)
}

/// The values of a word such as `a=1,password=b`.
fn parts(word: &str) -> impl Iterator<Item = &str> {
    word.split_inclusive([',', ';', '&', '|'])
}

fn mask_parts(word: &str, before: Before) -> Masked {
    let mut out = String::new();
    for (index, part) in parts(word).enumerate() {
        let before = if index == 0 { before } else { Before::Anything };
        if let Some(name) = secret_value(part) {
            out.push_str(&part[..name]);
            out.push_str(HIDDEN);
            return Masked {
                text: out,
                rest_hidden: true,
            };
        }
        match part.split_once('=') {
            Some((name, value)) if !name.is_empty() && !value.is_empty() => {
                let before = if VERSION_WORDS.contains(&bare(name).as_str()) {
                    Before::VersionWord
                } else {
                    Before::Anything
                };
                out.push_str(&mask_plain(name, Before::Anything));
                out.push('=');
                out.push_str(&mask_plain(value, before));
            }
            _ => out.push_str(&mask_plain(part, before)),
        }
    }
    Masked::plain(out)
}

/// Where the value starts when `part` gives a secret one.
fn secret_value(part: &str) -> Option<usize> {
    part.match_indices(['=', ':'])
        .find(|(at, _)| is_secret_name(&part[..*at]))
        .map(|(at, _)| at + 1)
}

/// Whether `word` is `name@host`, but not the `@Name` of a mod.
fn has_account(word: &str) -> bool {
    word.trim_start_matches(|c: char| c.is_ascii_punctuation())
        .contains('@')
}

/// A web address keeps its scheme, host name, port and path.
fn mask_link(word: &str, at: usize) -> Masked {
    let start = word[..at]
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .map_or(0, |i| {
            i + word[i..].chars().next().map_or(1, char::len_utf8)
        });
    let before = mask_parts(&word[..start], Before::Anything);
    if before.rest_hidden {
        return before;
    }
    let link = link_end(&word[start..]);
    let tail = &word[start + link.len()..];
    let shown = link_without_secrets(link).unwrap_or_else(|| LINK.to_owned());
    Masked::plain(format!("{}{shown}{tail}", before.text))
}

/// `link` without the punctuation of the sentence around it.
fn link_end(mut link: &str) -> &str {
    while let Some(last) = link.chars().next_back() {
        let sentence = matches!(
            last,
            ')' | '>' | '"' | '\'' | '`' | ',' | '.' | ';' | ':' | '!'
        );
        let open = last == ']' && link.matches(']').count() > link.matches('[').count();
        if !(sentence || open) {
            break;
        }
        link = &link[..link.len() - last.len_utf8()];
    }
    link
}

fn link_without_secrets(link: &str) -> Option<String> {
    const MARKED: &str = "address.invalid";
    let url = Url::parse(&link.replacen("://[address]", &format!("://{MARKED}"), 1)).ok()?;
    if url.scheme() == "file" {
        return Some(PATH.to_owned());
    }
    let host = url.host_str().filter(|host| !host.is_empty())?;
    let plain = host.trim_matches(['[', ']']);
    let host = if plain == MARKED
        || plain.parse::<Ipv4Addr>().is_ok()
        || plain.parse::<Ipv6Addr>().is_ok()
    {
        ADDRESS
    } else if host.contains(['%', '@']) || mask_numbers(host, Before::Anything) != host {
        return None;
    } else {
        host
    };
    let mut out = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        out.push(':');
        out.push_str(&port.to_string());
    }
    for (index, segment) in url.path().split('/').enumerate() {
        if index > 0 {
            out.push('/');
        }
        let shown = mask_numbers(segment, Before::Anything);
        if segment.contains(['@', '=', ':']) || shown != segment || looks_like_token(segment) {
            out.push_str(HIDDEN);
        } else {
            out.push_str(segment);
        }
    }
    Some(out.trim_end_matches('/').to_owned())
}

/// A word without a web address and without a value for a name.
fn mask_plain(word: &str, before: Before) -> String {
    if MARKS.contains(&word) {
        return word.to_owned();
    }
    if has_account(word) {
        return ACCOUNT.to_owned();
    }
    if let Some(at) = word.find(PATH) {
        return format!("{}{PATH}", mask_plain(&word[..at], before));
    }
    if word.contains('\\') {
        return PATH.to_owned();
    }
    if let Some(at) = path_start(word) {
        return format!("{}{PATH}", mask_plain(&word[..at], before));
    }
    let numbers = mask_numbers(word, before);
    if numbers == word && looks_like_token(word) {
        return HIDDEN.to_owned();
    }
    numbers
}

/// Where an absolute path starts in `word`.
fn path_start(word: &str) -> Option<usize> {
    let bytes = word.as_bytes();
    (0..bytes.len()).find(|&at| {
        bytes[at] == b'/'
            && (at == 0 || b"\"'`([{<>=:,;|~".contains(&bytes[at - 1]))
            && bytes.get(at + 1).is_some_and(|next| {
                next.is_ascii_alphanumeric() || b"._~".contains(next) || *next >= 0x80
            })
    })
}

/// `word` with every IP and hardware address replaced. `before` tells whether four numbers with
/// dots are a version here.
fn mask_numbers(word: &str, before: Before) -> String {
    let bytes = word.as_bytes();
    let mut out = String::with_capacity(word.len());
    let (mut at, mut copied) = (0, 0);
    while at < bytes.len() {
        let inside = at > 0 && bytes[at - 1].is_ascii_alphanumeric();
        let end = colon_address(word, at)
            .filter(|_| !inside)
            .or_else(|| dotted_address(word, at, before));
        if let Some(end) = end {
            out.push_str(&word[copied..at]);
            out.push_str(ADDRESS);
            (at, copied) = (end, end);
        } else {
            at += 1;
        }
    }
    out.push_str(&word[copied..]);
    out
}

/// The end of the IPv6 or hardware address that starts at `at`.
fn colon_address(word: &str, at: usize) -> Option<usize> {
    let bytes = word.as_bytes();
    if !(bytes[at].is_ascii_hexdigit() || bytes[at] == b':') {
        return None;
    }
    let mut end = at;
    while end < bytes.len() && (bytes[end].is_ascii_hexdigit() || b":.".contains(&bytes[end])) {
        end += 1;
    }
    let run = &word[at..end];
    if run.matches(':').count() < 2 {
        return None;
    }
    let of = |text: &str| {
        let hardware = text.split(':').count() == 6 && text.split(':').all(|part| part.len() == 2);
        text.parse::<Ipv6Addr>().is_ok() || hardware
    };
    let trimmed = run.trim_end_matches(['.', ':']);
    let found = [run, trimmed].into_iter().find(|text| of(text))?;
    let mut end = at + found.len();
    if bytes.get(end) == Some(&b'%') {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
            end += 1;
        }
    }
    Some(end)
}

/// The end of the four numbers with dots that start at `at` when they are an address and not a
/// version.
fn dotted_address(word: &str, at: usize, before: Before) -> Option<usize> {
    let bytes = word.as_bytes();
    let number = |b: &u8| b.is_ascii_digit() || *b == b'.';
    if !bytes[at].is_ascii_digit() || (at > 0 && number(&bytes[at - 1])) {
        return None;
    }
    let len = bytes[at..].iter().take_while(|b| number(b)).count();
    let run = word[at..at + len].trim_end_matches('.');
    let end = at + run.len();
    let parts: Vec<&str> = run.split('.').collect();
    let octets = parts.len() >= 4
        && parts[..4]
            .iter()
            .all(|part| part.len() <= 3 && part.parse::<u16>().is_ok_and(|n| n <= 255));
    if !octets {
        return None;
    }
    let rest = &word[end..];
    let has_number = |sign: char| {
        rest.strip_prefix(sign)
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
    };
    if has_number(':') || has_number('/') {
        return Some(end);
    }
    let letters: String = {
        let start = word[..at]
            .rfind(|c: char| !c.is_ascii_alphabetic())
            .map_or(0, |i| {
                i + word[i..].chars().next().map_or(1, char::len_utf8)
            });
        word[start..at].to_ascii_lowercase()
    };
    let suffix: String = rest
        .strip_prefix(['-', '_', '+', '.'])
        .unwrap_or_default()
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    let suffix = suffix.trim_end_matches(|c: char| c.is_ascii_digit() && !is_suffix(&suffix));
    // In `version peer:10.0.0.5` the word before the number says something else.
    let follows = before != Before::Anything && !word[..at].contains(char::is_alphabetic);
    let version = follows || VERSION_WORDS.contains(&letters.as_str()) || is_suffix(suffix);
    (!version).then_some(end)
}

fn is_suffix(text: &str) -> bool {
    VERSION_SUFFIXES.contains(&text)
}

/// Whether `word` holds something that reads like a key or a token: long, and mixed in a way
/// that names and versions are not.
fn looks_like_token(word: &str) -> bool {
    word.split(|c: char| {
        !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '=' | '~'))
    })
    .any(|run| {
        let run = run.trim_matches(|c: char| c.is_ascii_punctuation());
        if run.len() < TOKEN_MIN || is_id(run) {
            return false;
        }
        let longest = run
            .split(|c: char| !c.is_ascii_alphanumeric())
            .map(str::len)
            .max()
            .unwrap_or_default();
        let changes = run
            .as_bytes()
            .windows(2)
            .filter(|pair| changes_kind(pair[0], pair[1]))
            .count();
        longest >= TOKEN_LONG || (changes >= 5 && changes * 5 >= run.len())
    })
}

/// Between two characters of a different kind, except after a capital at the start of a word.
fn changes_kind(a: u8, b: u8) -> bool {
    let kind = |c: u8| match c {
        b'a'..=b'z' => 1,
        b'A'..=b'Z' => 2,
        b'0'..=b'9' => 3,
        _ => 0,
    };
    let (a, b) = (kind(a), kind(b));
    a != 0 && b != 0 && a != b && (a, b) != (2, 1)
}

/// An id of a game, a server or a run. They are no secrets.
fn is_id(text: &str) -> bool {
    text.len() == 36 && uuid::Uuid::try_parse(text).is_ok()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn clean(text: &str) -> String {
        TextFilter::default().clean(text, 500)
    }

    /// Built at run time, so no secret scanner takes it for a real one.
    fn secret() -> String {
        ["hunter", "2", "Qz", "9x"].concat()
    }

    #[test]
    fn plain_texts_stay_as_they_are() {
        for text in [
            "added Valheim (896660), 3 of 58",
            "store details: 58 entries",
            "Minecraft: Java Edition and/or Bedrock",
            "12 added; 80 servers on the list, 68 already in the catalog, 0 errors",
            "cannot read from api.steamcmd.net: Steam answered HTTP 502. Try again later",
            "the store answered HTTP 429; waiting 60 s before attempt 2 of 5",
            "game 018f0000-0000-7000-8000-0000000000ff has no image",
            "held back (0a1b2c3d4e5f) upstream: 1 new",
            "started 2027-01-01T04:00:00.000Z, took 12:30:45",
            "Palworld-Server-Linux.tar.gz is 1.5 GiB",
            "@CUP Terrains and @ace are up to date",
            "std::io::Error (os error 2)",
            "100% of 1/2 done, n/a",
        ] {
            assert_eq!(clean(text), text);
        }
    }

    #[test]
    fn versions_with_four_numbers_stay_readable() {
        for text in [
            "version 1.2.3.4",
            "Valheim: version 1.2.3.4 is available",
            "found version 1.2.3.3 -> 1.2.3.4",
            "from version 1.2.3.3 to 1.2.3.4",
            "version: 10.0.0.5",
            "v1.2.3.4",
            "version=1.2.3.4",
            "version (1.2.3.4)",
            "version 1.2.3.3->1.2.3.4",
            "build 1.2.3.4, released today",
            "bedrock-server-1.2.3.4.zip",
            "1.2.3.4-beta2 and 1.2.3.4-rc",
            "1.21.4 and 1.2.3.400",
        ] {
            assert_eq!(clean(text), text);
        }
    }

    #[test]
    fn addresses_are_hidden() {
        for (text, shown) in [
            (
                "cannot connect to 203.0.113.7",
                "cannot connect to [address]",
            ),
            (
                "read the version from 203.0.113.7",
                "read the version from [address]",
            ),
            ("1.2.3.4", "[address]"),
            ("version 1.2.3.4:27015", "version [address]:27015"),
            ("version 10.0.0.0/8 x", "version [address]/8 x"),
            ("version peer:10.0.0.5", "version peer:[address]"),
            ("version from10.0.0.5", "version from[address]"),
            ("(10.0.0.5)", "([address])"),
            ("ip=10.0.0.5,port=1", "ip=[address],port=1"),
            ("peer 10.0.0.5.", "peer [address]."),
            ("10.0.0.5.nip.io", "[address].nip.io"),
            ("10.0.0.1-10.0.0.9", "[address]-[address]"),
            (
                "connect [2001:db8::1]:443 failed",
                "connect [[address]]:443 failed",
            ),
            ("fe80::1%eth0 is down", "[address] is down"),
            ("::ffff:10.0.0.5", "[address]"),
            ("at aa:bb:cc:dd:ee:ff", "at [address]"),
            ("http://10.0.0.5:8080/x", "http://[address]:8080/x"),
            ("http://[::1]/x", "http://[address]/x"),
            ("http://0x7f.1/x", "http://[address]/x"),
            ("redis://10.0.0.5/0", "redis://[address]/0"),
        ] {
            assert_eq!(clean(text), shown);
        }
    }

    #[test]
    fn web_addresses_lose_sign_in_data_and_query() {
        let secret = secret();
        for (text, shown) in [
            (
                format!("GET https://bob:{secret}@example.com/a/b?key={secret}#x failed"),
                "GET https://example.com/a/b failed",
            ),
            (
                format!("(https://example.com/list?token={secret})"),
                "(https://example.com/list)",
            ),
            (
                format!("postgres://gw:{secret}@db.internal:5432/gw"),
                "postgres://db.internal:5432/gw",
            ),
            (
                format!("url=https://u:{secret}@h.example/"),
                "url=https://h.example",
            ),
            (
                "https://discord.com/api/webhooks/1234567890/aB3dE5fG7hJ9kL1mN3pQ5rS7".to_owned(),
                "https://discord.com/api/webhooks/1234567890/[hidden]",
            ),
            (format!("https://a b:{secret}@c"), "https://a [account]"),
            (format!("bob:{secret}@example.com"), "[account]"),
            ("mail to bob@example.com".to_owned(), "mail to [account]"),
            ("http://%zz/".to_owned(), LINK),
            ("file:///var/lib/x".to_owned(), PATH),
        ] {
            assert_eq!(clean(&text), shown, "{text}");
        }
    }

    #[test]
    fn secrets_are_hidden_in_every_spelling() {
        let secret = secret();
        for text in [
            format!("password {secret}"),
            format!("the password is {secret}"),
            format!("password={secret}"),
            format!("password = {secret} {secret}"),
            format!("Password: {secret} and {secret}"),
            format!("rcon_password=\"{secret} {secret}\" x"),
            format!("{{\"api_key\":\"{secret}\",\"b\":\"{secret}\"}}"),
            format!("\"secret\": \"{secret} {secret}\""),
            format!("Authorization: Bearer {secret}"),
            format!("authorization Bearer {secret}"),
            format!("x-api-key: {secret}"),
            format!("a=1,pwd={secret},{secret}"),
            format!("login?user=a&pass={secret}"),
            format!("pass\u{200b}word={secret}"),
            format!("\u{1b}[31mtoken\u{1b}[0m {secret}"),
            format!("token\n{secret}"),
            format!("cookie: a={secret}; b={secret}"),
        ] {
            let shown = clean(&text);
            assert!(!shown.contains(&secret), "{text:?} -> {shown}");
            assert!(shown.contains(HIDDEN), "{text:?} -> {shown}");
        }
    }

    #[test]
    fn keys_and_tokens_are_recognized_without_a_name() {
        let hex = "0123456789abcdef".repeat(2);
        let url_safe = ["aB3-dE5_fG7", "hJ9kL1mN3pQ", "5rS7tU9vW1x"].concat();
        let signed = format!("eyJ{url_safe}.eyJ{url_safe}.{url_safe}");
        for token in [hex.to_uppercase(), hex, url_safe, signed] {
            for text in [
                format!("refused {token}"),
                format!("refused ({token})"),
                format!("key/{token}/x"),
            ] {
                let shown = clean(&text);
                assert!(!shown.contains(&token), "{text} -> {shown}");
            }
        }
    }

    #[test]
    fn paths_of_this_machine_are_hidden() {
        for (text, shown) in [
            ("cannot open /var/lib/gameweaver/x.db", "cannot open [path]"),
            ("open(\"/srv/x\")", "open(\"[path]"),
            (r"C:\Program Files\Gameweaver\data: denied", "[path] denied"),
            ("C:/Users/bob/x", "C:[path]"),
            ("dir=/srv/data ok", "dir=[path] ok"),
            (r"\\nas\share\x", PATH),
        ] {
            assert_eq!(clean(text), shown, "{text}");
        }
        let filter = TextFilter::new([PathBuf::from("/srv/my games/gw data")]);
        assert_eq!(
            filter.clean("cannot write /srv/my games/gw data/catalog/a.json now", 500),
            "cannot write [path] now"
        );
        assert_eq!(
            filter.clean("cannot write /SRV/My Games/gw data now", 500),
            "cannot write [path] now"
        );
    }

    #[test]
    fn texts_are_one_line_of_limited_length_without_hidden_characters() {
        assert_eq!(clean("a\r\nb\tc\u{2028}d\u{202e}e\0f"), "a b c de f");
        assert_eq!(clean(&"ab ".repeat(400)).len(), 500);
        let wide = clean(&"\u{1f600} ".repeat(400));
        assert!(wide.len() <= 500 && wide.ends_with("..."), "{wide}");
        for max in 0..8 {
            assert!(
                TextFilter::default()
                    .clean("\u{1f600}\u{1f600}\u{1f600}", max)
                    .len()
                    <= max
            );
        }
        // The half of an address that is left after the cut does not show its password.
        let secret = secret();
        let long = format!(
            "{} https://bob:{secret}{}@h",
            "x ".repeat(4000),
            "y".repeat(500)
        );
        assert!(!TextFilter::default().clean(&long, 9000).contains(&secret));
    }

    proptest! {
        #[test]
        fn any_text_is_safe_to_clean(text in "\\PC{0,300}", max in 0_usize..600) {
            let shown = TextFilter::default().clean(&text, max);
            prop_assert!(shown.len() <= max);
            prop_assert!(!shown.chars().any(char::is_control));
        }

        #[test]
        fn a_password_in_an_address_never_shows(
            before in "[a-z:=,(\"' ]{0,20}",
            password in "[A-Za-z0-9!$*_-]{12,24}",
            after in "[a-z:=,)\"' ]{0,20}",
        ) {
            let text = format!("{before}https://user:{password}@example.com/x{after}");
            let shown = TextFilter::default().clean(&text, 500);
            prop_assert!(!shown.contains(&password), "{text} -> {shown}");
        }

        #[test]
        fn a_password_after_its_name_never_shows(
            name in "(rcon_)?password|(api|access)[_-]key|secret|client_secret|token",
            sign in "=|: | = |: \"| is | ",
            password in "[A-Za-z0-9!$*/@:=_-]{12,24}",
        ) {
            let text = format!("refused {name}{sign}{password} again");
            let shown = TextFilter::default().clean(&text, 500);
            prop_assert!(!shown.contains(&password), "{text} -> {shown}");
        }

        #[test]
        fn an_address_never_shows(
            a in 1_u8..=255, b: u8, c: u8, d: u8,
            lead in "(peer|from|to|at|by|for|read the version from|the version peer)[ :=]?\\(?",
            port in proptest::option::of(1_u16..),
        ) {
            let address = Ipv4Addr::new(a, b, c, d).to_string();
            let port = port.map_or_default(|p| format!(":{p}"));
            let shown = TextFilter::default().clean(&format!("{lead}{address}{port}"), 500);
            prop_assert!(!shown.contains(&address), "{lead}{address}{port} -> {shown}");
        }
    }
}
