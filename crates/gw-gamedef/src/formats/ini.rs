//! INI files: sections, keys, duplicate keys and Unreal-style `(k=v,k=v)` tuple values.
//!
//! The file is kept as lines. Only the value part of a line the items name is rewritten, so
//! comments, blank lines, ordering, spacing around `=`, line endings, a byte order mark and
//! unknown keys survive. Section and key names match without regard to case (Unreal reads them
//! that way) and keep the casing the file already has.
//!
//! - Blanks around a section name are not part of it, in the file and in an item: `[ x ]` and
//!   `[x]` are one section, and a blank name means the lines before the first section.
//! - A key the file lacks is appended to its section; a missing section is appended to the file.
//!   Keys before the first section belong to the empty category.
//! - A non-duplicate item sets the value on every existing line of its key in the section.
//! - Items with `duplicate_key` form a group that is the complete list of that key's values in
//!   the section: existing lines are reused in order, extra lines are removed, more values are
//!   added after the last one.
//! - A value of the form `(k=v,...)` merges into an existing tuple value per sub-key and keeps
//!   the sub-keys the item does not name. An item with a `path` sets that one sub-key inside the
//!   tuple of its key, creating the line or the sub-key when missing.
//! - Items whose result the next apply would read differently are refused: a sub-key or
//!   sub-value that does not read back as one tuple entry, a tuple value naming a sub-key twice,
//!   and a sub-key item next to a plain value for the same key.

use std::collections::HashSet;

use super::{
    Format, FormatError, Line, Mode, detect_eol, insert_lines, join_lines, prepare, split_lines,
};
use crate::placeholders::RenderedItem;

/// The INI engine.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ini;

impl Format for Ini {
    fn apply(
        &self,
        existing: Option<&str>,
        items: &[RenderedItem],
        mode: Mode,
    ) -> Result<String, FormatError> {
        let existing = prepare(existing, items, mode)?;
        let (bom, body) = match existing.strip_prefix('\u{feff}') {
            Some(rest) => (true, rest),
            None => (false, existing),
        };
        let mut doc = Doc {
            lines: split_lines(body),
            eol: String::new(),
        };
        doc.eol = detect_eol(&doc.lines);
        for group in groups(items)? {
            doc.apply_group(&group)?;
        }
        let mut out = String::new();
        if bom {
            out.push('\u{feff}');
        }
        out.push_str(&join_lines(&doc.lines));
        super::check_size(out.len())?;
        Ok(out)
    }
}

struct Group {
    id: String,
    category: String,
    key: String,
    sub: String,
    /// The values to write; none takes the key or sub-key out of the file.
    values: Vec<String>,
    duplicate: bool,
}

fn groups(items: &[RenderedItem]) -> Result<Vec<Group>, FormatError> {
    let mut out: Vec<Group> = Vec::new();
    for item in items {
        let id = item.id.to_string();
        let locator_err = |reason: &str| FormatError::Locator {
            item: id.clone(),
            reason: reason.to_owned(),
        };
        let ItemParts { category, key, sub } = ItemParts::of(item);
        if category.contains(['[', ']', '\r', '\n']) {
            return Err(locator_err(
                "INI sections cannot contain brackets or line breaks",
            ));
        }
        // A section name reads back without the blanks around it. Written with them it would never
        // be found again and every apply would add the section once more.
        let category = category.trim();
        let reads_back_as_other_line = key.starts_with(['[', ';', '#', '\u{feff}']);
        if key.is_empty()
            || key.contains(['=', '\r', '\n'])
            || key.trim() != key
            || reads_back_as_other_line
        {
            return Err(locator_err(
                "INI keys are non-empty, without `=` or line breaks and do not start with `[`, `;`, `#` or a byte order mark",
            ));
        }
        if sub.contains(['=', ',', '(', ')', '"', '\r', '\n']) || sub.trim() != sub {
            return Err(locator_err(
                "a tuple sub-key cannot contain `=`, `,`, `(`, `)` or `\"` and has no surrounding blanks",
            ));
        }
        if item.value.contains(['\r', '\n']) {
            return Err(FormatError::Value {
                item: id,
                reason: "INI values are one line".to_owned(),
            });
        }
        if !sub.is_empty() && !is_one_entry(&format!("{sub}={}", item.value)) {
            return Err(FormatError::Value {
                item: id,
                reason: "a tuple sub-value needs balanced quotes and parentheses and no `,` outside them"
                    .to_owned(),
            });
        }
        let found = out.iter_mut().find(|g| {
            g.category.eq_ignore_ascii_case(category)
                && g.key.eq_ignore_ascii_case(key)
                && g.sub == sub
        });
        match found {
            Some(group) => {
                group.duplicate |= item.duplicate_key;
                if !item.remove {
                    group.values.push(item.value.clone());
                }
            }
            None => out.push(Group {
                id,
                category: category.to_owned(),
                key: key.to_owned(),
                sub: sub.to_owned(),
                values: (!item.remove)
                    .then(|| item.value.clone())
                    .into_iter()
                    .collect(),
                duplicate: item.duplicate_key,
            }),
        }
    }
    check_tuples(&out)?;
    Ok(out)
}

/// Refuses whole-value groups that a second apply would not leave as the first one did.
fn check_tuples(groups: &[Group]) -> Result<(), FormatError> {
    for whole in groups.iter().filter(|g| g.sub.is_empty()) {
        // Without `duplicate_key` only the last value is written.
        let skipped = if whole.duplicate {
            0
        } else {
            whole.values.len().saturating_sub(1)
        };
        let values = &whole.values[skipped..];
        if !whole.duplicate && values.iter().any(|v| repeats_a_name(v)) {
            return Err(FormatError::Value {
                item: whole.id.clone(),
                reason: "a tuple value names a sub-key twice".to_owned(),
            });
        }
        let sub = groups.iter().find(|g| {
            !g.sub.is_empty()
                && g.category.eq_ignore_ascii_case(&whole.category)
                && g.key.eq_ignore_ascii_case(&whole.key)
        });
        if let Some(sub) = sub
            && values.iter().any(|v| parse_tuple(v).is_none())
        {
            return Err(FormatError::Conflict {
                item: sub.id.clone(),
                reason: "another item sets its key to a value that is not a `(k=v,...)` tuple"
                    .to_owned(),
            });
        }
    }
    Ok(())
}

/// Whether `entry` written into a tuple is read back as exactly that one entry.
fn is_one_entry(entry: &str) -> bool {
    parse_tuple(&format!("({entry})")).is_some_and(|entries| entries == [entry])
}

fn repeats_a_name(value: &str) -> bool {
    let mut seen = HashSet::new();
    parse_tuple(value)
        .unwrap_or_default()
        .iter()
        .filter_map(|e| entry_split(e).map(|at| e[..at].trim().to_ascii_lowercase()))
        .any(|name| !seen.insert(name))
}

struct ItemParts<'a> {
    category: &'a str,
    key: &'a str,
    sub: &'a str,
}

impl<'a> ItemParts<'a> {
    fn of(item: &'a RenderedItem) -> Self {
        Self {
            category: &item.id.category,
            key: &item.id.key,
            sub: &item.id.path,
        }
    }
}

enum Kind<'a> {
    Blank,
    Comment,
    Section(&'a str),
    Pair { key: &'a str, value_start: usize },
    Other,
}

fn classify(text: &str) -> Kind<'_> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Kind::Blank;
    }
    if trimmed.starts_with([';', '#']) {
        return Kind::Comment;
    }
    if let Some(inner) = trimmed.strip_prefix('[') {
        return match inner.find(']') {
            Some(end) => Kind::Section(inner[..end].trim()),
            None => Kind::Other,
        };
    }
    if let Some(eq) = text.find('=') {
        let key = text[..eq].trim();
        if !key.is_empty() {
            let after = &text[eq + 1..];
            let value_start = eq + 1 + (after.len() - after.trim_start_matches([' ', '\t']).len());
            return Kind::Pair { key, value_start };
        }
    }
    Kind::Other
}

struct Doc {
    lines: Vec<Line>,
    eol: String,
}

impl Doc {
    /// Name of the section each line sits in (`""` before the first header).
    fn sections(&self) -> Vec<&str> {
        let mut current = "";
        self.lines
            .iter()
            .map(|line| {
                if let Kind::Section(name) = classify(&line.text) {
                    current = name;
                }
                current
            })
            .collect()
    }

    fn pairs(&self, category: &str, key: &str) -> Vec<usize> {
        let sections = self.sections();
        self.lines
            .iter()
            .enumerate()
            .filter(|(i, line)| {
                matches!(classify(&line.text), Kind::Pair { key: k, .. } if k.eq_ignore_ascii_case(key))
                    && sections[*i].eq_ignore_ascii_case(category)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Line index where a new pair of `category` goes, or `None` if the section is missing.
    /// The global category always exists: its block is the lines before the first header.
    fn insertion_point(&self, category: &str) -> Option<usize> {
        let mut in_block = category.is_empty();
        let mut point = category.is_empty().then_some(0);
        for (i, line) in self.lines.iter().enumerate() {
            match classify(&line.text) {
                Kind::Section(name) => {
                    in_block = name.eq_ignore_ascii_case(category);
                    if in_block {
                        point = Some(i + 1);
                    }
                }
                Kind::Pair { .. } | Kind::Other if in_block => point = Some(i + 1),
                _ => {}
            }
        }
        point
    }

    fn append_pair(&mut self, category: &str, text: String) {
        if let Some(at) = self.insertion_point(category) {
            if category.is_empty() && at == 0 && !self.lines.is_empty() {
                let eol = self.eol.clone();
                insert_lines(&mut self.lines, 0, vec![text, String::new()], &eol);
            } else {
                let eol = self.eol.clone();
                insert_lines(&mut self.lines, at, vec![text], &eol);
            }
            return;
        }
        let mut new = Vec::new();
        if self.lines.last().is_some_and(|l| !l.text.trim().is_empty()) {
            new.push(String::new());
        }
        new.push(format!("[{category}]"));
        new.push(text);
        let eol = self.eol.clone();
        let end = self.lines.len();
        insert_lines(&mut self.lines, end, new, &eol);
    }

    fn apply_group(&mut self, group: &Group) -> Result<(), FormatError> {
        let positions = self.pairs(&group.category, &group.key);
        if group.values.is_empty() {
            self.remove_group(group, &positions);
            return Ok(());
        }
        if !group.sub.is_empty() {
            return self.apply_sub(group, &positions);
        }
        if group.duplicate {
            self.apply_duplicates(group, &positions);
            return Ok(());
        }
        let Some(value) = group.values.last() else {
            return Ok(());
        };
        if positions.is_empty() {
            self.append_pair(&group.category, format!("{}={value}", group.key));
            return Ok(());
        }
        for at in positions {
            let merged = match (current_value(&self.lines[at].text), parse_tuple(value)) {
                (Some(old), Some(incoming)) => parse_tuple(old).map(|before| {
                    let mut entries = before.clone();
                    for entry in &incoming {
                        merge_entry(&mut entries, entry);
                    }
                    // Rendering an unchanged `( )` would rewrite it as `()`.
                    if entries == before {
                        old.to_owned()
                    } else {
                        render_tuple(&entries)
                    }
                }),
                _ => None,
            };
            set_value(&mut self.lines[at], merged.as_deref().unwrap_or(value));
        }
        Ok(())
    }

    fn remove_group(&mut self, group: &Group, positions: &[usize]) {
        if group.sub.is_empty() {
            for at in positions.iter().rev() {
                self.lines.remove(*at);
            }
            return;
        }
        for at in positions {
            let old = current_value(&self.lines[*at].text).unwrap_or_default();
            let Some(mut entries) = parse_tuple(old) else {
                continue;
            };
            let before = entries.len();
            entries.retain(|entry| {
                entry_split(entry)
                    .is_none_or(|split| !entry[..split].trim().eq_ignore_ascii_case(&group.sub))
            });
            if entries.len() < before {
                let rendered = render_tuple(&entries);
                set_value(&mut self.lines[*at], &rendered);
            }
        }
    }

    fn apply_duplicates(&mut self, group: &Group, positions: &[usize]) {
        let reuse = positions.len().min(group.values.len());
        for (at, value) in positions.iter().zip(&group.values) {
            set_value(&mut self.lines[*at], value);
        }
        for at in positions[reuse..].iter().rev() {
            self.lines.remove(*at);
        }
        let extra: Vec<String> = group.values[reuse..]
            .iter()
            .map(|v| format!("{}={v}", group.key))
            .collect();
        if extra.is_empty() {
            return;
        }
        match positions[..reuse].last() {
            Some(last) => {
                let eol = self.eol.clone();
                insert_lines(&mut self.lines, last + 1, extra, &eol);
            }
            None => {
                for line in extra {
                    self.append_pair(&group.category, line);
                }
            }
        }
    }

    fn apply_sub(&mut self, group: &Group, positions: &[usize]) -> Result<(), FormatError> {
        let Some(value) = group.values.last() else {
            return Ok(());
        };
        let entry = format!("{}={value}", group.sub);
        if positions.is_empty() {
            self.append_pair(&group.category, format!("{}=({entry})", group.key));
            return Ok(());
        }
        for at in positions {
            let old = current_value(&self.lines[*at].text).unwrap_or_default();
            let Some(mut entries) = parse_tuple(old) else {
                return Err(FormatError::Conflict {
                    item: group.id.clone(),
                    reason: "the existing value is not a `(k=v,...)` tuple".to_owned(),
                });
            };
            merge_entry(&mut entries, &entry);
            let rendered = render_tuple(&entries);
            set_value(&mut self.lines[*at], &rendered);
        }
        Ok(())
    }
}

/// The value of a `key=value` line without trailing whitespace.
fn current_value(text: &str) -> Option<&str> {
    match classify(text) {
        Kind::Pair { value_start, .. } => Some(text[value_start..].trim_end()),
        _ => None,
    }
}

/// Replaces the value of a pair line; a line that already holds `new` stays byte-identical.
fn set_value(line: &mut Line, new: &str) {
    let Kind::Pair { value_start, .. } = classify(&line.text) else {
        return;
    };
    // The blanks around a value are not part of what a reader sees, so a value written with
    // leading or trailing blanks reads back without them and must not be written again.
    if line.text[value_start..].trim_end() != new.trim_start_matches([' ', '\t']).trim_end() {
        line.text.truncate(value_start);
        line.text.push_str(new.trim_start_matches([' ', '\t']));
    }
}

/// Splits `value` into the raw entries of a `(...)` tuple, or `None` if it is not one.
fn parse_tuple(value: &str) -> Option<Vec<String>> {
    let inner = value.trim().strip_prefix('(')?.strip_suffix(')')?;
    let mut entries = Vec::new();
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    for (i, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth = depth.checked_sub(1)?,
            ',' if !quoted && depth == 0 => {
                entries.push(inner[start..i].to_owned());
                start = i + 1;
            }
            _ => {}
        }
    }
    if quoted || depth != 0 {
        return None;
    }
    if !inner[start..].trim().is_empty() || !entries.is_empty() {
        entries.push(inner[start..].to_owned());
    }
    Some(entries)
}

fn render_tuple(entries: &[String]) -> String {
    format!("({})", entries.join(","))
}

/// Byte offset of the `=` that splits an entry into name and value.
fn entry_split(entry: &str) -> Option<usize> {
    let mut quoted = false;
    let mut depth = 0usize;
    for (i, ch) in entry.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth = depth.saturating_sub(1),
            '=' if !quoted && depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

/// Sets `entry` (`name=value`) in `entries`: replaces the value of the entry with the same name
/// (case-insensitively), or appends it. An unchanged entry keeps its original spelling.
fn merge_entry(entries: &mut Vec<String>, entry: &str) {
    let Some(split) = entry_split(entry) else {
        if !entries.iter().any(|e| e.trim() == entry.trim()) {
            entries.push(entry.trim().to_owned());
        }
        return;
    };
    let name = entry[..split].trim();
    let value = entry[split + 1..].trim();
    for existing in entries.iter_mut() {
        let Some(at) = entry_split(existing) else {
            continue;
        };
        if existing[..at].trim().eq_ignore_ascii_case(name) {
            if existing[at + 1..].trim() != value {
                *existing = format!("{}={value}", &existing[..at]);
            }
            return;
        }
    }
    entries.push(format!("{name}={value}"));
}
