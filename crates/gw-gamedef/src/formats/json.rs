//! JSON files, edited by JSON Pointer (RFC 6901).
//!
//! The item `path` is a pointer (`""` is the whole document); a non-empty `key` is appended as
//! one more member name, escaped as needed. Item values are JSON fragments, parsed and then set
//! at the pointer. Missing objects along the pointer are created, `-` or an index equal to the
//! array length appends to an array, and a scalar in the way is a conflict, never replaced.
//!
//! When a later item replaces a value that an earlier item sits in, a merge is refused unless the
//! earlier item still fits into the new value, because the next apply starts from that file.
//! An item to remove takes its member out of the object it sits in. An element of an array is only
//! removed when an earlier item of the set has written the array: in an array that stays from one
//! apply to the next, the same index would hit another element each time.
//! A document nested deeper than the reader accepts is not written.
//!
//! The document is held as an ordered tree, so member order and numbers (`1.0`, `1e3`) of
//! everything the items do not name are kept. The result is pretty-printed with 2-space indent
//! and a final newline; string escapes may be normalized.

use serde::de::IgnoredAny;

use super::{Format, FormatError, Mode, Overlap, Place, check_size, nested, prepare};
use crate::model::{ConfigItem, ItemId};
use crate::placeholders::RenderedItem;

/// The JSON engine.
#[derive(Clone, Copy, Debug, Default)]
pub struct Json;

/// An ordered JSON value; numbers keep their source text.
#[derive(Clone, Debug, PartialEq)]
enum Node {
    Null,
    Bool(bool),
    Number(String),
    Str(String),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
}

impl Format for Json {
    fn apply(
        &self,
        existing: Option<&str>,
        items: &[RenderedItem],
        mode: Mode,
    ) -> Result<String, FormatError> {
        let existing = prepare(existing, items, mode)?;
        let mut root = if existing.trim().is_empty() {
            Node::Object(Vec::new())
        } else {
            parse_document(existing).map_err(|reason| FormatError::Parse {
                format: "JSON",
                reason,
            })?
        };
        let mut edits = Vec::with_capacity(items.len());
        for item in items {
            let id = item.id.to_string();
            let tokens = pointer_tokens(&item.id)?;
            if item.remove {
                let written = edits
                    .iter()
                    .any(|(_, upper, _): &(String, Vec<String>, Node)| is_above(upper, &tokens));
                remove(&mut root, &tokens, written, &id)?;
                continue;
            }
            let value = parse_document(&item.value).map_err(|_| FormatError::Value {
                item: id.clone(),
                reason: "not a JSON value".to_owned(),
            })?;
            if tokens.len() + value.depth() > MAX_DEPTH {
                return Err(FormatError::Value {
                    item: id,
                    reason: "nested too deeply at this place".to_owned(),
                });
            }
            set(&mut root, &tokens, value.clone(), &id)?;
            edits.push((id, tokens, value));
        }
        if mode == Mode::Merge {
            check_repeatable(&root, &edits)?;
        }
        let mut out = String::new();
        write_node(&root, 0, &mut out);
        out.push('\n');
        check_size(out.len())?;
        Ok(out)
    }
}

impl Node {
    /// Levels of nesting, 1 for a scalar.
    fn depth(&self) -> usize {
        let below = match self {
            Self::Array(elements) => elements.iter().map(Self::depth).max(),
            Self::Object(members) => members.iter().map(|(_, m)| m.depth()).max(),
            _ => None,
        };
        1 + below.unwrap_or(0)
    }
}

/// Refuses items that the next apply could not set in `written`, the document they produced.
fn check_repeatable(
    written: &Node,
    edits: &[(String, Vec<String>, Node)],
) -> Result<(), FormatError> {
    let places: Vec<Place<'_>> = edits
        .iter()
        .enumerate()
        .map(|(index, (_, steps, _))| Place {
            index,
            steps,
            whole: true,
        })
        .collect();
    if nested(&places)
        .iter()
        .all(|(low, high)| high.index < low.index)
    {
        return Ok(());
    }
    let mut again = written.clone();
    for (id, tokens, value) in edits {
        set(&mut again, tokens, value.clone(), id).map_err(|_| FormatError::Conflict {
            item: id.clone(),
            reason: "another item replaces the value it sits in".to_owned(),
        })?;
    }
    Ok(())
}

/// See [`super::overlaps`].
pub(super) fn overlaps(items: &[ConfigItem]) -> Vec<Overlap> {
    let pointers: Vec<(usize, Vec<String>)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| Some((index, pointer_tokens(&item.id()).ok()?)))
        .collect();
    let places: Vec<Place<'_>> = pointers
        .iter()
        .map(|(index, steps)| Place {
            index: *index,
            steps,
            whole: true,
        })
        .collect();
    nested(&places)
        .into_iter()
        .filter_map(|(low, high)| {
            let upper = items[high.index].id();
            let reason = if low.index < high.index {
                format!("the later item `{upper}` replaces the value this item sits in")
            } else if can_hold_items(items[high.index].value.as_str()) {
                return None;
            } else {
                format!("item `{upper}` sets a value that cannot hold this item")
            };
            Some(Overlap {
                item: low.index,
                reason,
            })
        })
        .collect()
}

/// Whether a value template is an object, an array or `null`. A leading `{{` is a placeholder.
fn can_hold_items(template: &str) -> bool {
    let value = template.trim_start();
    value.starts_with(['{', '[', 'n']) && !value.starts_with("{{")
}

fn pointer_tokens(id: &ItemId) -> Result<Vec<String>, FormatError> {
    let bad = |reason: &str| FormatError::Locator {
        item: id.to_string(),
        reason: reason.to_owned(),
    };
    let mut pointer = id.path.clone();
    if !id.key.is_empty() {
        pointer.push('/');
        pointer.push_str(&id.key.replace('~', "~0").replace('/', "~1"));
    }
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    let Some(rest) = pointer.strip_prefix('/') else {
        return Err(bad("a JSON Pointer is empty or starts with `/`"));
    };
    let mut tokens = Vec::new();
    for raw in rest.split('/') {
        let mut token = String::with_capacity(raw.len());
        let mut chars = raw.chars();
        while let Some(ch) = chars.next() {
            if ch != '~' {
                token.push(ch);
                continue;
            }
            match chars.next() {
                Some('0') => token.push('~'),
                Some('1') => token.push('/'),
                _ => return Err(bad("`~` must be followed by 0 or 1")),
            }
        }
        tokens.push(token);
    }
    if tokens.len() > 64 {
        return Err(bad("a pointer has at most 64 tokens"));
    }
    Ok(tokens)
}

fn set(node: &mut Node, tokens: &[String], value: Node, id: &str) -> Result<(), FormatError> {
    let Some((token, rest)) = tokens.split_first() else {
        *node = value;
        return Ok(());
    };
    if matches!(node, Node::Null) {
        *node = Node::Object(Vec::new());
    }
    let conflict = |reason: &str| FormatError::Conflict {
        item: id.to_owned(),
        reason: reason.to_owned(),
    };
    match node {
        Node::Object(members) => {
            if let Some((_, child)) = members.iter_mut().find(|(k, _)| k == token) {
                return set(child, rest, value, id);
            }
            let mut child = Node::Null;
            set(&mut child, rest, value, id)?;
            members.push((token.clone(), child));
            Ok(())
        }
        Node::Array(elements) => {
            let index = if token == "-" {
                elements.len()
            } else if token.bytes().all(|b| b.is_ascii_digit()) && !token.is_empty() {
                token
                    .parse::<usize>()
                    .map_err(|_| conflict("array index out of range"))?
            } else {
                return Err(conflict("an array needs an index or `-`"));
            };
            if let Some(child) = elements.get_mut(index) {
                return set(child, rest, value, id);
            }
            if index != elements.len() {
                return Err(conflict("array index beyond the end"));
            }
            let mut child = Node::Null;
            set(&mut child, rest, value, id)?;
            elements.push(child);
            Ok(())
        }
        _ => Err(conflict(
            "a value that is not an object or array is in the way",
        )),
    }
}

fn is_above(upper: &[String], lower: &[String]) -> bool {
    upper.len() < lower.len() && lower.starts_with(upper)
}

fn array_index(token: &str) -> Option<usize> {
    let digits = !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| token.parse().ok()).flatten()
}

/// Takes the value at `tokens` out of `node`. `written` says that this apply has set a value
/// above it. Nothing happens when there is no such value.
fn remove(node: &mut Node, tokens: &[String], written: bool, id: &str) -> Result<(), FormatError> {
    let Some((token, rest)) = tokens.split_first() else {
        return Err(FormatError::Locator {
            item: id.to_owned(),
            reason: "the whole document cannot be removed".to_owned(),
        });
    };
    match node {
        Node::Object(members) if rest.is_empty() => members.retain(|(name, _)| name != token),
        Node::Object(members) => {
            if let Some((_, child)) = members.iter_mut().find(|(name, _)| name == token) {
                return remove(child, rest, written, id);
            }
        }
        Node::Array(elements) => {
            let Some(index) = array_index(token).filter(|index| *index < elements.len()) else {
                return Ok(());
            };
            if !rest.is_empty() {
                return remove(&mut elements[index], rest, written, id);
            }
            if !written {
                return Err(FormatError::Conflict {
                    item: id.to_owned(),
                    reason: ARRAY_ELEMENT.to_owned(),
                });
            }
            elements.remove(index);
        }
        _ => {}
    }
    Ok(())
}

const ARRAY_ELEMENT: &str =
    "an array element can only be left out below an earlier item that sets the array";

/// See [`super::unfit_omissions`].
pub(super) fn unfit_omissions(items: &[ConfigItem]) -> Vec<Overlap> {
    let pointers: Vec<Option<Vec<String>>> = items
        .iter()
        .map(|item| pointer_tokens(&item.id()).ok())
        .collect();
    let reason = |index: usize| {
        let tokens = pointers[index].as_ref()?;
        let Some(last) = tokens.last() else {
            return Some("the whole document cannot be left out");
        };
        let element = last == "-" || array_index(last).is_some();
        let set = pointers[..index]
            .iter()
            .flatten()
            .any(|upper| is_above(upper, tokens));
        (element && !set).then_some(ARRAY_ELEMENT)
    };
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.omit_when_empty)
        .filter_map(|(item, _)| {
            Some(Overlap {
                item,
                reason: reason(item)?.to_owned(),
            })
        })
        .collect()
}

/// Checks `text` with `serde_json` (RFC 8259, depth limited), then builds the ordered tree.
fn parse_document(text: &str) -> Result<Node, String> {
    // serde_json checks the syntax; its ignore path has no depth limit, so Parser adds one.
    serde_json::from_str::<IgnoredAny>(text).map_err(|e| e.to_string())?;
    let mut parser = Parser {
        text,
        pos: 0,
        depth: 0,
    };
    let node = parser.value()?;
    Ok(node)
}

/// Recursive-descent reader for text `serde_json` already accepted.
struct Parser<'a> {
    text: &'a str,
    pos: usize,
    depth: usize,
}

const MAX_DEPTH: usize = 128;

impl Parser<'_> {
    fn bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    fn skip_ws(&mut self) {
        while self
            .bytes()
            .get(self.pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.pos += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        self.skip_ws();
        if self.bytes().get(self.pos) == Some(&byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn string(&mut self) -> Result<String, String> {
        let start = self.pos;
        self.pos += 1;
        loop {
            match self.bytes().get(self.pos) {
                Some(b'\\') => self.pos += 2,
                Some(b'"') => {
                    self.pos += 1;
                    break;
                }
                Some(_) => self.pos += 1,
                None => return Err("unterminated string".to_owned()),
            }
        }
        serde_json::from_str::<String>(&self.text[start..self.pos]).map_err(|e| e.to_string())
    }

    fn value(&mut self) -> Result<Node, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("nested too deeply".to_owned());
        }
        let node = self.value_inner();
        self.depth -= 1;
        node
    }

    fn value_inner(&mut self) -> Result<Node, String> {
        self.skip_ws();
        match self.bytes().get(self.pos) {
            Some(b'{') => {
                self.pos += 1;
                let mut members = Vec::new();
                if self.eat(b'}') {
                    return Ok(Node::Object(members));
                }
                loop {
                    self.skip_ws();
                    let key = self.string()?;
                    if !self.eat(b':') {
                        return Err("expected `:`".to_owned());
                    }
                    members.push((key, self.value()?));
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b'}') {
                        return Ok(Node::Object(members));
                    }
                    return Err("expected `,` or `}`".to_owned());
                }
            }
            Some(b'[') => {
                self.pos += 1;
                let mut elements = Vec::new();
                if self.eat(b']') {
                    return Ok(Node::Array(elements));
                }
                loop {
                    elements.push(self.value()?);
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b']') {
                        return Ok(Node::Array(elements));
                    }
                    return Err("expected `,` or `]`".to_owned());
                }
            }
            Some(b'"') => self.string().map(Node::Str),
            Some(b't') => self.literal("true", Node::Bool(true)),
            Some(b'f') => self.literal("false", Node::Bool(false)),
            Some(b'n') => self.literal("null", Node::Null),
            Some(_) => {
                let start = self.pos;
                while self
                    .bytes()
                    .get(self.pos)
                    .is_some_and(|b| matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'))
                {
                    self.pos += 1;
                }
                if start == self.pos {
                    return Err("unexpected character".to_owned());
                }
                Ok(Node::Number(self.text[start..self.pos].to_owned()))
            }
            None => Err("unexpected end".to_owned()),
        }
    }

    fn literal(&mut self, word: &str, node: Node) -> Result<Node, String> {
        if self.text[self.pos..].starts_with(word) {
            self.pos += word.len();
            Ok(node)
        } else {
            Err("unexpected literal".to_owned())
        }
    }
}

fn write_node(node: &Node, depth: usize, out: &mut String) {
    match node {
        Node::Null => out.push_str("null"),
        Node::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Node::Number(n) => out.push_str(n),
        Node::Str(s) => write_string(s, out),
        Node::Array(elements) if elements.is_empty() => out.push_str("[]"),
        Node::Array(elements) => {
            out.push_str("[\n");
            for (i, element) in elements.iter().enumerate() {
                indent(depth + 1, out);
                write_node(element, depth + 1, out);
                out.push_str(if i + 1 < elements.len() { ",\n" } else { "\n" });
            }
            indent(depth, out);
            out.push(']');
        }
        Node::Object(members) if members.is_empty() => out.push_str("{}"),
        Node::Object(members) => {
            out.push_str("{\n");
            for (i, (key, member)) in members.iter().enumerate() {
                indent(depth + 1, out);
                write_string(key, out);
                out.push_str(": ");
                write_node(member, depth + 1, out);
                out.push_str(if i + 1 < members.len() { ",\n" } else { "\n" });
            }
            indent(depth, out);
            out.push('}');
        }
    }
}

fn write_string(s: &str, out: &mut String) {
    out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned()));
}

fn indent(depth: usize, out: &mut String) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}
