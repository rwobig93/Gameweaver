//! XML files, edited by element path and attribute.
//!
//! The locator is the item `path` and `key` joined with `/` (a leading `/` is ignored). Every
//! step is an element name from the root down; the last step may be an attribute:
//!
//! | Locator | Target |
//! | --- | --- |
//! | `a/b/c` | The character data of element `c` |
//! | `a/b[@attr]` or `a/b/@attr` | The attribute `attr` of element `b` |
//!
//! A step below the root may pick one of several elements of the same name by an attribute:
//! `ServerSettings/property[@name='ServerPort']/@value`. The value stands in single or double
//! quotes, is compared with the attribute as a reader sees it, and may hold a `/`. More than one
//! element that fits is a conflict. A step without a selector is the first element of its name.
//! An item that writes an attribute another item selects by is refused, because the next apply
//! would pick something else.
//!
//! The first step must be the document's root element. Missing elements and attributes are
//! created, a selected element with the attribute it is selected by (an empty document gets an
//! XML declaration and the new root). Elements with child
//! elements cannot take character data; that is a conflict, never an overwrite. A merge refuses
//! items that set the text of an element and put another element into it, because the next apply
//! would meet that conflict.
//!
//! The document is edited in place by byte range, so the declaration, comments, processing
//! instructions, CDATA outside the edited elements, attribute order, quoting and whitespace of
//! everything the items do not name stay byte for byte. Item values are already entity-escaped
//! by the renderer; they are checked (no markup, only the five predefined entities and character
//! references) and written without escaping again.
//!
//! The engine refuses documents with a DTD, so no entity is ever declared or expanded, and
//! limits depth and element count. A document with more than one byte order mark is refused, and
//! so is a result the engine could not read again.

use std::collections::HashMap;

use quick_xml::Reader;
use quick_xml::escape::{escape, unescape};
use quick_xml::events::Event;

use super::{Format, FormatError, Mode, Overlap, check_size, prepare};
use crate::model::{ConfigItem, ItemId};
use crate::placeholders::RenderedItem;

/// The XML engine.
#[derive(Clone, Copy, Debug, Default)]
pub struct Xml;

const MAX_DEPTH: usize = 128;
const MAX_ELEMENTS: usize = 100_000;
/// Longest value of a selector.
const MAX_SELECTOR_VALUE: usize = 200;
const DECLARATION: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>";

impl Format for Xml {
    fn apply(
        &self,
        existing: Option<&str>,
        items: &[RenderedItem],
        mode: Mode,
    ) -> Result<String, FormatError> {
        super::refuse_removals(items, "XML")?;
        let existing = prepare(existing, items, mode)?;
        let (bom, body) = match existing.strip_prefix('\u{feff}') {
            Some(rest) => (true, rest),
            None => (false, existing),
        };
        // The XML reader drops a leading mark itself, which would shift every byte range.
        if body.starts_with('\u{feff}') {
            return Err(parse_error("more than one byte order mark"));
        }
        let targets = items
            .iter()
            .map(|item| Target::of(&item.id))
            .collect::<Result<Vec<_>, _>>()?;
        if mode == Mode::Merge {
            check_repeatable(items, &targets)?;
        }
        let mut text = body.to_owned();
        for (item, target) in items.iter().zip(&targets) {
            let value = checked_value(item, target)?;
            let tree = Tree::parse(&text)?;
            tree.edit(&mut text, target, value, &item.id.to_string())?;
            check_size(text.len())?;
        }
        Tree::parse(&text)?;
        let out = if bom { format!("\u{feff}{text}") } else { text };
        check_size(out.len())?;
        Ok(out)
    }
}

/// Element names from the root down, without selectors.
type Names<'a> = Vec<&'a str>;

/// The targets that get in each other's way, as indexes into `targets`.
struct Clashes {
    /// The first is in an element the second may set the text of: one pair for each lower
    /// target, with the nearest upper one, and of equal ones the last.
    nested: Vec<(usize, usize)>,
    /// The first writes an attribute the second selects by.
    unstable: Vec<(usize, usize)>,
}

impl Clashes {
    fn of(targets: &[Target]) -> Self {
        let mut texts: HashMap<Names<'_>, Vec<usize>> = HashMap::new();
        let mut selected: HashMap<(Names<'_>, &str), usize> = HashMap::new();
        for (index, target) in targets.iter().enumerate() {
            if target.attr.is_none() {
                texts.entry(target.names()).or_default().push(index);
            }
            for (depth, step) in target.steps.iter().enumerate() {
                if let Some(select) = &step.select {
                    let names = target.steps[..=depth].iter().map(|s| s.name.as_str());
                    selected
                        .entry((names.collect(), select.attr.as_str()))
                        .or_insert(index);
                }
            }
        }
        let nested = |low: &Target| {
            let names = low.names();
            (1..names.len()).rev().find_map(|len| {
                let above = texts.get(&names[..len])?;
                above.iter().rev().copied().find(|high| {
                    let mut steps = targets[*high].steps.iter().zip(&low.steps);
                    steps.all(|(a, b)| a.may_be(b))
                })
            })
        };
        let numbered = || targets.iter().enumerate();
        Self {
            nested: numbered()
                .filter_map(|(low, target)| Some((low, nested(target)?)))
                .collect(),
            unstable: numbered()
                .filter_map(|(index, target)| {
                    let key = (target.names(), target.attr.as_deref()?);
                    Some((index, *selected.get(&key)?))
                })
                .collect(),
        }
    }
}

const UNSTABLE: &str = "it sets an attribute that another item selects its element by";

fn check_repeatable(items: &[RenderedItem], targets: &[Target]) -> Result<(), FormatError> {
    let clashes = Clashes::of(targets);
    let conflict = |index: usize, reason: &str| {
        Err(FormatError::Conflict {
            item: items[index].id.to_string(),
            reason: reason.to_owned(),
        })
    };
    if let Some((_, high)) = clashes.nested.first() {
        return conflict(
            *high,
            "another item puts an element into the one it sets the text of",
        );
    }
    match clashes.unstable.first() {
        Some((writer, _)) => conflict(*writer, UNSTABLE),
        None => Ok(()),
    }
}

/// See [`super::overlaps`].
pub(super) fn overlaps(items: &[ConfigItem]) -> Vec<Overlap> {
    let (indexes, targets): (Vec<usize>, Vec<Target>) = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| Some((index, Target::of(&item.id()).ok()?)))
        .unzip();
    let clashes = Clashes::of(&targets);
    let nested = clashes.nested.iter().map(|(low, high)| Overlap {
        item: indexes[*low],
        reason: format!(
            "item `{}` sets the text of an element this item is in; a merge refuses both",
            items[indexes[*high]].id()
        ),
    });
    let unstable = clashes.unstable.iter().map(|(writer, reader)| Overlap {
        item: indexes[*writer],
        reason: format!(
            "{UNSTABLE}, `{}`; a merge refuses both",
            items[indexes[*reader]].id()
        ),
    });
    nested.chain(unstable).collect()
}

/// Whether `id` picks an element by an attribute, which engines before that feature refuse.
pub fn selects(id: &ItemId) -> bool {
    Target::of(id).is_ok_and(|target| target.steps.iter().any(|step| step.select.is_some()))
}

/// Refuses an `id` that names no element or attribute of any document.
pub fn check_locator(id: &ItemId) -> Result<(), FormatError> {
    Target::of(id).map(drop)
}

/// The element of a name whose attribute has a value.
#[derive(Debug, PartialEq, Eq)]
struct Select {
    attr: String,
    /// As a reader sees it, without entities.
    value: String,
}

/// One element of a locator.
#[derive(Debug, PartialEq, Eq)]
struct Step {
    name: String,
    select: Option<Select>,
}

impl Step {
    /// `name` or `name[@attr='value']`.
    fn parse(text: &str) -> Result<Self, &'static str> {
        const FORM: &str = "a selector looks like `element[@name='value']`";
        let Some((name, rest)) = text.split_once('[') else {
            return Ok(Self {
                name: checked_name(text)?,
                select: None,
            });
        };
        let (attr, value) = rest
            .strip_prefix('@')
            .and_then(|r| r.strip_suffix(']'))
            .and_then(|r| r.split_once('='))
            .ok_or(FORM)?;
        let quote = value.chars().next().filter(|c| matches!(c, '\'' | '"'));
        let value = quote
            .and_then(|q| value.strip_prefix(q)?.strip_suffix(q))
            .ok_or(FORM)?;
        if value.is_empty()
            || value.len() > MAX_SELECTOR_VALUE
            || value.chars().any(char::is_control)
            || quote.is_some_and(|q| value.contains(q))
        {
            return Err("the value of a selector is 1 to 200 bytes without its own quote");
        }
        Ok(Self {
            name: checked_name(name)?,
            select: Some(Select {
                attr: checked_name(attr)?,
                value: value.to_owned(),
            }),
        })
    }

    /// Whether both can be the same element of the same parent.
    fn may_be(&self, other: &Self) -> bool {
        self.name == other.name
            && match (&self.select, &other.select) {
                (Some(a), Some(b)) => a.attr != b.attr || a.value == b.value,
                _ => true,
            }
    }

    /// The start of a new element without its closing `>`.
    fn open(&self) -> String {
        match &self.select {
            Some(Select { attr, value }) => {
                format!("<{} {attr}=\"{}\"", self.name, escape(value.as_str()))
            }
            None => format!("<{}", self.name),
        }
    }
}

fn checked_name(name: &str) -> Result<String, &'static str> {
    if is_name(name) {
        Ok(name.to_owned())
    } else {
        Err("steps must be XML names")
    }
}

/// `text` split at each `/` outside the quotes of a selector.
fn split_steps(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut quote, mut inside) = (0, None, false);
    for (at, ch) in text.char_indices() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (None, '\'' | '"') if inside => quote = Some(ch),
            (None, '[') => inside = true,
            (None, ']') => inside = false,
            (None, '/') => {
                parts.push(&text[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// A parsed locator.
#[derive(Debug, PartialEq, Eq)]
struct Target {
    steps: Vec<Step>,
    attr: Option<String>,
}

impl Target {
    fn of(id: &ItemId) -> Result<Self, FormatError> {
        let bad = |reason: &str| FormatError::Locator {
            item: id.to_string(),
            reason: reason.to_owned(),
        };
        let joined = match (id.path.is_empty(), id.key.is_empty()) {
            (_, true) => id.path.clone(),
            (true, false) => id.key.clone(),
            (false, false) => format!("{}/{}", id.path, id.key),
        };
        let joined = joined.strip_prefix('/').unwrap_or(&joined);
        let mut parts = split_steps(joined);
        let mut attr = None;
        if let Some(last) = parts.last().copied() {
            if let Some(name) = last.strip_prefix('@') {
                attr = Some(name);
                parts.pop();
            } else if let Some((element, rest)) =
                last.split_once("[@").filter(|_| !last.contains('='))
            {
                let name = rest
                    .strip_suffix(']')
                    .ok_or_else(|| bad("an attribute looks like `element[@name]`"))?;
                attr = Some(name);
                let len = parts.len();
                parts[len - 1] = element;
            }
        }
        if parts.is_empty() || parts.len() > MAX_DEPTH {
            return Err(bad("a path names between 1 and 128 elements"));
        }
        let steps = parts
            .into_iter()
            .map(Step::parse)
            .collect::<Result<Vec<_>, _>>()
            .map_err(bad)?;
        let attr = attr.map(checked_name).transpose().map_err(bad)?;
        if steps[0].select.is_some() {
            return Err(bad("the root element takes no selector"));
        }
        let own = steps.last().and_then(|step| step.select.as_ref());
        if own.is_some_and(|select| Some(&select.attr) == attr.as_ref()) {
            return Err(bad("an item cannot set the attribute it selects by"));
        }
        Ok(Self { steps, attr })
    }

    fn names(&self) -> Names<'_> {
        self.steps.iter().map(|step| step.name.as_str()).collect()
    }
}

fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == ':')
        && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '-' | '.'))
}

/// The value after checking it is escaped character data.
fn checked_value<'a>(item: &'a RenderedItem, target: &Target) -> Result<&'a str, FormatError> {
    let bad = |reason: &str| FormatError::Value {
        item: item.id.to_string(),
        reason: reason.to_owned(),
    };
    let value = item.value.as_str();
    if value.contains('<') {
        return Err(bad(
            "markup is not allowed; values are escaped character data",
        ));
    }
    if target.attr.is_some() && value.contains(['"', '\'']) {
        return Err(bad("quotes in an attribute value must be entities"));
    }
    if value
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(bad("control characters are not allowed"));
    }
    let mut rest = value;
    while let Some(at) = rest.find('&') {
        let after = &rest[at + 1..];
        let end = after
            .find(';')
            .filter(|e| *e <= 10)
            .ok_or_else(|| bad("`&` must start an entity"))?;
        if !is_entity(&after[..end]) {
            return Err(bad("only predefined entities and character references"));
        }
        rest = &after[end + 1..];
    }
    Ok(value)
}

fn is_entity(name: &str) -> bool {
    match name {
        "amp" | "lt" | "gt" | "quot" | "apos" => true,
        _ => name.strip_prefix('#').is_some_and(|n| {
            let (digits, radix) = n.strip_prefix(['x', 'X']).map_or((n, 10), |h| (h, 16));
            !digits.is_empty()
                && u32::from_str_radix(digits, radix)
                    .ok()
                    .and_then(char::from_u32)
                    .is_some()
        }),
    }
}

struct Elem {
    name: String,
    start: usize,
    start_end: usize,
    end_tag: Option<(usize, usize)>,
    children: Vec<usize>,
}

impl Elem {
    /// End of the element including its end tag.
    fn end(&self) -> usize {
        self.end_tag.map_or(self.start_end, |(_, e)| e)
    }
}

struct Tree {
    elems: Vec<Elem>,
    root: Option<usize>,
}

fn parse_error(reason: impl Into<String>) -> FormatError {
    FormatError::Parse {
        format: "XML",
        reason: reason.into(),
    }
}

impl Tree {
    fn parse(text: &str) -> Result<Self, FormatError> {
        let mut reader = Reader::from_str(text);
        let mut tree = Self {
            elems: Vec::new(),
            root: None,
        };
        let mut stack: Vec<usize> = Vec::new();
        loop {
            let before = usize::try_from(reader.buffer_position()).unwrap_or(usize::MAX);
            let event = reader
                .read_event()
                .map_err(|e| parse_error(e.to_string()))?;
            let after = usize::try_from(reader.buffer_position()).unwrap_or(usize::MAX);
            match event {
                Event::Start(ref e) | Event::Empty(ref e) => {
                    let empty = matches!(event, Event::Empty(_));
                    let index = tree.elems.len();
                    if index >= MAX_ELEMENTS || stack.len() >= MAX_DEPTH {
                        return Err(parse_error("document too deeply nested or too large"));
                    }
                    let parent = stack.last().copied();
                    match parent {
                        Some(p) => tree.elems[p].children.push(index),
                        None if tree.root.is_some() => {
                            return Err(parse_error("more than one root element"));
                        }
                        None => tree.root = Some(index),
                    }
                    tree.elems.push(Elem {
                        name: e.name().into_inner().to_owned(),
                        start: before,
                        start_end: after,
                        end_tag: None,
                        children: Vec::new(),
                    });
                    if !empty {
                        stack.push(index);
                    }
                }
                Event::End(_) => {
                    let index = stack
                        .pop()
                        .ok_or_else(|| parse_error("unbalanced end tag"))?;
                    tree.elems[index].end_tag = Some((before, after));
                }
                Event::Text(t) => {
                    if stack.is_empty() && !t.into_inner().trim().is_empty() {
                        return Err(parse_error("text outside the root element"));
                    }
                }
                Event::DocType(_) => {
                    return Err(parse_error("a DTD is not allowed"));
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !stack.is_empty() {
            return Err(parse_error("unclosed element"));
        }
        Ok(tree)
    }

    /// The child of `parent` that `step` names, or why it is not a single one.
    fn child(&self, text: &str, parent: usize, step: &Step) -> Result<Option<usize>, &'static str> {
        let mut named = self.elems[parent]
            .children
            .iter()
            .copied()
            .filter(|c| self.elems[*c].name == step.name);
        let Some(select) = &step.select else {
            return Ok(named.next());
        };
        let mut found = None;
        for child in named {
            if self.is_selected(text, child, select)? && found.replace(child).is_some() {
                return Err("more than one element has the attribute it selects by");
            }
        }
        Ok(found)
    }

    fn is_selected(&self, text: &str, index: usize, select: &Select) -> Result<bool, &'static str> {
        let elem = &self.elems[index];
        let tag = &text[elem.start..elem.start_end];
        let (attrs, _) = scan_attributes(tag);
        let mut values = attrs
            .iter()
            .filter(|a| a.name == select.attr)
            .map(|a| &tag[a.value.0..a.value.1]);
        let Some(raw) = values.next() else {
            return Ok(false);
        };
        if values.next().is_some() {
            return Err("an element has the attribute it selects by twice");
        }
        Ok(unescape(raw).is_ok_and(|value| *value == *select.value))
    }

    fn edit(
        &self,
        text: &mut String,
        target: &Target,
        value: &str,
        id: &str,
    ) -> Result<(), FormatError> {
        let conflict = |reason: &str| FormatError::Conflict {
            item: id.to_owned(),
            reason: reason.to_owned(),
        };
        let leaf = match &target.attr {
            Some(attr) => Leaf::Attr(attr, value),
            None => Leaf::Text(value),
        };
        let Some(root) = self.root else {
            insert_document(text, &target.steps, &leaf);
            return Ok(());
        };
        if self.elems[root].name != target.steps[0].name {
            return Err(conflict(
                "the first step is not the document's root element",
            ));
        }
        let mut current = root;
        for (depth, step) in target.steps.iter().enumerate().skip(1) {
            if let Some(next) = self.child(text, current, step).map_err(conflict)? {
                current = next;
            } else {
                self.insert_chain(text, current, &target.steps[depth..], &leaf);
                return Ok(());
            }
        }
        match &leaf {
            Leaf::Attr(name, value) => self.set_attribute(text, current, name, value),
            Leaf::Text(value) => {
                if !self.elems[current].children.is_empty() {
                    return Err(conflict("the element has child elements"));
                }
                self.set_text(text, current, value);
            }
        }
        Ok(())
    }

    fn set_text(&self, text: &mut String, index: usize, value: &str) {
        let elem = &self.elems[index];
        if let Some((end_start, _)) = elem.end_tag {
            if text[elem.start_end..end_start] != *value {
                text.replace_range(elem.start_end..end_start, value);
            }
        } else {
            let open = open_tag_of_empty(&text[elem.start..elem.start_end]);
            let replacement = format!("{open}{value}</{}>", elem.name);
            text.replace_range(elem.start..elem.start_end, &replacement);
        }
    }

    fn set_attribute(&self, text: &mut String, index: usize, name: &str, value: &str) {
        let elem = &self.elems[index];
        let tag = &text[elem.start..elem.start_end];
        let (attrs, name_end) = scan_attributes(tag);
        if let Some(found) = attrs.iter().find(|a| a.name == name) {
            if tag[found.value.0..found.value.1] != *value {
                let range = elem.start + found.value.0..elem.start + found.value.1;
                text.replace_range(range, value);
            }
            return;
        }
        let at = attrs.last().map_or(name_end, |a| a.end);
        text.insert_str(elem.start + at, &format!(" {name}=\"{value}\""));
    }

    /// Creates the missing `steps` below `parent`, ending in `leaf`.
    fn insert_chain(&self, text: &mut String, parent: usize, steps: &[Step], leaf: &Leaf<'_>) {
        let elem = &self.elems[parent];
        let parent_indent = indent_before(text, elem.start);
        let unit = unit_for(parent_indent.as_deref());
        let Some((end_start, _)) = elem.end_tag else {
            let open = open_tag_of_empty(&text[elem.start..elem.start_end]);
            let replacement = match &parent_indent {
                Some(p) => {
                    let pad = format!("{p}{unit}");
                    format!(
                        "{open}\n{pad}{}\n{p}</{}>",
                        chain(steps, leaf, Some(&pad), unit),
                        elem.name
                    )
                }
                None => format!("{open}{}</{}>", chain(steps, leaf, None, unit), elem.name),
            };
            text.replace_range(elem.start..elem.start_end, &replacement);
            return;
        };
        if let Some(last) = elem.children.last().map(|c| &self.elems[*c]) {
            let pad = indent_before(text, last.start);
            let at = last.end();
            let insertion = match &pad {
                Some(pad) => format!("\n{pad}{}", chain(steps, leaf, Some(pad), unit)),
                None => chain(steps, leaf, None, unit),
            };
            text.insert_str(at, &insertion);
            return;
        }
        let content = &text[elem.start_end..end_start];
        if let (true, Some(p)) = (content.trim().is_empty(), &parent_indent) {
            let pad = format!("{p}{unit}");
            let replacement = format!("\n{pad}{}\n{p}", chain(steps, leaf, Some(&pad), unit));
            text.replace_range(elem.start_end..end_start, &replacement);
            return;
        }
        text.insert_str(end_start, &chain(steps, leaf, None, unit));
    }
}

enum Leaf<'a> {
    Text(&'a str),
    Attr(&'a str, &'a str),
}

/// A new element chain; with `pad` (the indent of the first element) it spans lines.
fn chain(steps: &[Step], leaf: &Leaf<'_>, pad: Option<&str>, unit: &str) -> String {
    let Some((step, rest)) = steps.split_first() else {
        return String::new();
    };
    let (open, name) = (step.open(), &step.name);
    if rest.is_empty() {
        return match leaf {
            Leaf::Text(value) => format!("{open}>{value}</{name}>"),
            Leaf::Attr(attr, value) => format!("{open} {attr}=\"{value}\"/>"),
        };
    }
    match pad {
        Some(p) => {
            let inner_pad = format!("{p}{unit}");
            format!(
                "{open}>\n{inner_pad}{}\n{p}</{name}>",
                chain(rest, leaf, Some(&inner_pad), unit)
            )
        }
        None => format!("{open}>{}</{name}>", chain(rest, leaf, None, unit)),
    }
}

/// Adds the root element of a document that has none.
fn insert_document(text: &mut String, steps: &[Step], leaf: &Leaf<'_>) {
    let body = chain(steps, leaf, Some(""), "  ");
    if text.trim().is_empty() {
        *text = format!("{DECLARATION}\n{body}\n");
        return;
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&body);
    text.push('\n');
}

/// The start tag of an empty element as an open tag: `<a b="1"/>` becomes `<a b="1">`.
fn open_tag_of_empty(tag: &str) -> String {
    let inner = tag.strip_suffix("/>").unwrap_or(tag.trim_end_matches('>'));
    format!("{}>", inner.trim_end())
}

/// The whitespace between the start of the line and `pos`, if the line holds nothing else
/// before `pos`.
fn indent_before(text: &str, pos: usize) -> Option<String> {
    let line_start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    let indent = &text[line_start..pos];
    (line_start > 0 && indent.chars().all(|c| c == ' ' || c == '\t')).then(|| indent.to_owned())
}

fn unit_for(parent_indent: Option<&str>) -> &'static str {
    if parent_indent.is_some_and(|p| p.contains('\t')) {
        "\t"
    } else {
        "  "
    }
}

struct Attribute<'a> {
    name: &'a str,
    /// Byte range of the value inside its quotes, relative to the tag.
    value: (usize, usize),
    /// Byte after the closing quote.
    end: usize,
}

/// Attributes of a start tag and the end of its name. The tag already parsed, so a malformed
/// one only yields fewer attributes.
fn scan_attributes(tag: &str) -> (Vec<Attribute<'_>>, usize) {
    let bytes = tag.as_bytes();
    let mut i = 1;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'/' | b'>') {
        i += 1;
    }
    let name_end = i;
    let mut attrs = Vec::new();
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || matches!(bytes[i], b'/' | b'>') {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let Some(&quote) = bytes.get(i).filter(|q| matches!(q, b'"' | b'\'')) else {
            break;
        };
        let value_start = i + 1;
        let Some(len) = tag[value_start..].find(quote as char) else {
            break;
        };
        attrs.push(Attribute {
            name,
            value: (value_start, value_start + len),
            end: value_start + len + 1,
        });
        i = value_start + len + 1;
    }
    (attrs, name_end)
}
