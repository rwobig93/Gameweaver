//! Config file merge engine: applies rendered config items to INI, XML, JSON and raw files.
//!
//! Each format is a pure function from the existing file text and the rendered items to the
//! new file text, so the server can preview a diff and Woven can write the result. Applying
//! the same items twice yields the same text. Merging keeps everything the items do not name
//! (comments, order, unknown keys); overwriting starts from an empty file.
//!
//! Locators, by the item identity `(path, category, key)`:
//!
//! | Format | Locator |
//! | --- | --- |
//! | INI | `category` is the section (empty for keys before the first section), `key` the key, `path` an optional sub-key inside an Unreal tuple value |
//! | XML | `path` and `key` are joined with `/`; see [`xml`] |
//! | JSON | `path` is an RFC 6901 pointer, `key` an optional final member name appended to it |
//! | Raw | `path` is `line:N`, `insert:N`, `delete:N` or `content`; see [`raw`] |
//!
//! Item values are the fragments [`crate::render_resource`] produces: INI and raw text as is,
//! a JSON value, or entity-escaped XML character data that is written without escaping again.

pub mod ini;
pub mod json;
pub mod raw;
pub mod xml;

use crate::model::ContentType;
use crate::placeholders::RenderedItem;

/// Largest document the engine reads or produces, in bytes.
pub const MAX_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;
/// Most items one apply accepts.
pub const MAX_ITEMS: usize = 4096;

/// How items meet an existing file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Set the items inside the existing file and keep everything else.
    Merge,
    /// Ignore the existing file and write only the items.
    Overwrite,
}

/// A merge failure. Messages never contain item values, which can be secrets.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    /// The existing file is not valid for its format; it is never overwritten silently.
    #[error("existing {format} file cannot be parsed: {reason}")]
    Parse {
        /// Format name.
        format: &'static str,
        /// What is wrong.
        reason: String,
    },
    /// An item's locator is malformed for the format.
    #[error("item `{item}` has an invalid locator: {reason}")]
    Locator {
        /// Item identity.
        item: String,
        /// What is wrong.
        reason: String,
    },
    /// An item's rendered value is not valid for the format.
    #[error("item `{item}` has an invalid value: {reason}")]
    Value {
        /// Item identity.
        item: String,
        /// What is wrong.
        reason: String,
    },
    /// An item cannot be placed in the existing document without destroying content.
    #[error("item `{item}` conflicts with the existing file: {reason}")]
    Conflict {
        /// Item identity.
        item: String,
        /// What is wrong.
        reason: String,
    },
    /// The input or the result exceeds [`MAX_DOCUMENT_BYTES`], or too many items were given.
    #[error("{what} exceeds the limit of {limit}")]
    TooLarge {
        /// What was too large.
        what: &'static str,
        /// The limit.
        limit: usize,
    },
    /// The content type takes no items.
    #[error("content type {0:?} is not written by config apply")]
    Unsupported(ContentType),
}

/// One config file format.
pub trait Format: Send + Sync {
    /// Applies `items` to `existing` (`None` when the file does not exist) and returns the new
    /// file text. [`Mode::Overwrite`] ignores `existing`.
    fn apply(
        &self,
        existing: Option<&str>,
        items: &[RenderedItem],
        mode: Mode,
    ) -> Result<String, FormatError>;
}

/// The format engine for `content`, or `None` for content that config apply does not edit
/// ([`ContentType::Deleted`] removes the file instead).
pub fn format_for(content: ContentType) -> Option<&'static dyn Format> {
    match content {
        ContentType::Ini => Some(&ini::Ini),
        ContentType::Json => Some(&json::Json),
        ContentType::Xml => Some(&xml::Xml),
        ContentType::Raw => Some(&raw::Raw),
        _ => None,
    }
}

/// Applies `items` for a resource of type `content`.
pub fn apply(
    content: ContentType,
    existing: Option<&str>,
    items: &[RenderedItem],
    mode: Mode,
) -> Result<String, FormatError> {
    format_for(content)
        .ok_or(FormatError::Unsupported(content))?
        .apply(existing, items, mode)
}

/// Common input checks: size and item count, and the existing text to start from.
pub(crate) fn prepare<'a>(
    existing: Option<&'a str>,
    items: &[RenderedItem],
    mode: Mode,
) -> Result<&'a str, FormatError> {
    if items.len() > MAX_ITEMS {
        return Err(FormatError::TooLarge {
            what: "item count",
            limit: MAX_ITEMS,
        });
    }
    let existing = match mode {
        Mode::Merge => existing.unwrap_or(""),
        Mode::Overwrite => "",
    };
    check_size(existing.len())?;
    Ok(existing)
}

pub(crate) fn check_size(len: usize) -> Result<(), FormatError> {
    if len > MAX_DOCUMENT_BYTES {
        return Err(FormatError::TooLarge {
            what: "document size",
            limit: MAX_DOCUMENT_BYTES,
        });
    }
    Ok(())
}

/// A text line and its terminator (`""` only for an unterminated last line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    pub text: String,
    pub eol: String,
}

/// Splits `text` into lines, keeping each terminator (`\n`, `\r\n` or a lone `\r`).
pub(crate) fn split_lines(text: &str) -> Vec<Line> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let eol_len = match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => 2,
            b'\n' | b'\r' => 1,
            _ => {
                i += 1;
                continue;
            }
        };
        lines.push(Line {
            text: text[start..i].to_owned(),
            eol: text[i..i + eol_len].to_owned(),
        });
        i += eol_len;
        start = i;
    }
    if start < bytes.len() {
        lines.push(Line {
            text: text[start..].to_owned(),
            eol: String::new(),
        });
    }
    lines
}

/// The terminator the file already uses, `\n` for a file without one.
pub(crate) fn detect_eol(lines: &[Line]) -> String {
    lines
        .iter()
        .find(|l| !l.eol.is_empty())
        .map_or_else(|| "\n".to_owned(), |l| l.eol.clone())
}

/// Joins lines back into text, each with its own terminator.
pub(crate) fn join_lines(lines: &[Line]) -> String {
    let mut out = String::with_capacity(lines.iter().map(|l| l.text.len() + l.eol.len()).sum());
    for line in lines {
        out.push_str(&line.text);
        out.push_str(&line.eol);
    }
    out
}

/// Inserts `new` lines at `at`; when the insert goes after an unterminated last line, that line
/// gets the terminator first so the new lines start on their own line.
pub(crate) fn insert_lines(lines: &mut Vec<Line>, at: usize, new: Vec<String>, eol: &str) {
    if new.is_empty() {
        return;
    }
    let lines_len = lines.len();
    let at = at.min(lines_len);
    let new_lines: Vec<Line> = new
        .into_iter()
        .map(|text| Line {
            text,
            eol: eol.to_owned(),
        })
        .collect();
    if let Some(last) = lines
        .last_mut()
        .filter(|l| at == lines_len && l.eol.is_empty())
    {
        eol.clone_into(&mut last.eol);
    }
    lines.splice(at..at, new_lines);
}
