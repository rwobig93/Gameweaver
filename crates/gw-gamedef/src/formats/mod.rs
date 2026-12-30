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
//! An item with `remove` is taken out of an INI or JSON file; what is not there stays that way.
//!
//! Item values are the fragments [`crate::render_resource`] produces: INI and raw text as is,
//! a JSON value, or entity-escaped XML character data that is written without escaping again.

pub mod ini;
pub mod json;
pub mod raw;
pub mod xml;

use std::collections::HashMap;

use crate::model::{ConfigItem, ContentType};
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

/// An item of a set whose place in the file lies below the place of another item of the set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overlap {
    /// Index of the item that sits below the other one.
    pub item: usize,
    /// What applying the set does with it.
    pub reason: String,
}

/// The items of a resource that another item of the same resource gets in the way of.
///
/// These sets are refused when they are merged into a file and a second apply could not repeat
/// the first, or the item never shows up in the file. Items with a locator the format refuses are
/// left out.
pub fn overlaps(content: ContentType, items: &[ConfigItem]) -> Vec<Overlap> {
    match content {
        ContentType::Json => json::overlaps(items),
        ContentType::Xml => xml::overlaps(items),
        _ => Vec::new(),
    }
}

/// The items marked `omit_when_empty` that a file of type `content` cannot be without, or that a
/// second apply would take out again and with them something else. `load_existing` says whether
/// the items are merged into the file that is there.
pub fn unfit_omissions(
    content: ContentType,
    load_existing: bool,
    items: &[ConfigItem],
) -> Vec<Overlap> {
    let marked = items.iter().enumerate().filter(|(_, i)| i.omit_when_empty);
    match content {
        ContentType::Ini => Vec::new(),
        ContentType::Json => json::unfit_omissions(items),
        ContentType::Raw => raw::unfit_omissions(load_existing, items),
        _ => marked
            .map(|(item, _)| Overlap {
                item,
                reason: "only an item of an INI, JSON or raw file can be left out".to_owned(),
            })
            .collect(),
    }
}

/// Refuses items to remove, for the formats that have no way to.
pub(crate) fn refuse_removals(
    items: &[RenderedItem],
    format: &'static str,
) -> Result<(), FormatError> {
    match items.iter().find(|i| i.remove) {
        None => Ok(()),
        Some(item) => Err(FormatError::Locator {
            item: item.id.to_string(),
            reason: format!("an item of a {format} file cannot be removed"),
        }),
    }
}

/// One place in a tree that an item sets.
pub(crate) struct Place<'a> {
    /// Index of the item.
    pub index: usize,
    /// Names from the root down.
    pub steps: &'a [String],
    /// Whether the item sets the whole value at `steps` and not only a part such as an attribute.
    pub whole: bool,
}

/// Pairs of places where the first lies strictly below the second, which an item sets as a whole:
/// one pair for each lower place, with the nearest upper one, and of equal ones the last.
pub(crate) fn nested<'a>(places: &'a [Place<'a>]) -> Vec<(&'a Place<'a>, &'a Place<'a>)> {
    let whole: HashMap<&[String], &Place<'_>> = places
        .iter()
        .filter(|p| p.whole)
        .map(|p| (p.steps, p))
        .collect();
    places
        .iter()
        .filter_map(|low| {
            (0..low.steps.len())
                .rev()
                .find_map(|len| whole.get(&low.steps[..len]))
                .map(|high| (low, *high))
        })
        .collect()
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
