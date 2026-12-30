//! Raw text files, edited by line number or replaced as a whole.
//!
//! The locator is the item `path` (or the `key` when the path is empty):
//!
//! | Locator | Effect |
//! | --- | --- |
//! | `line:N` | Sets line `N` to the value; `N` one past the end appends, and further ones after it when no number is missing, so that numbered lines can be a whole file |
//! | `insert:N` | Makes sure a line equal to the value exists, inserting it before line `N` (one past the end appends) if no such line does |
//! | `delete:N` | Removes every line equal to the value, an empty value every empty line; `N` only tells delete items apart |
//! | `content` | Replaces the whole file with the value; it cannot be combined with line edits |
//!
//! Line numbers count from 1 and skip the lines that insert and delete items manage, that is
//! every line equal to an insert or delete value. Those lines are the only ones the inserts and
//! deletes add or remove, so the numbering is the same before and after an apply, and applying
//! the result again changes nothing. Without insert and delete items the numbering is the plain
//! one. A value cannot be both inserted and deleted, and a `line:N` value cannot equal an insert
//! or delete value, because the line would then leave the numbering. The order of items does not
//! matter. A numbered line can be left out while its value is empty, but only of a file that is
//! written whole: in one that stays, nobody could tell which line it was. [`moved_up`] closes the
//! gap. Line endings and an unterminated last line are kept.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    Format, FormatError, Line, Mode, Overlap, check_size, detect_eol, join_lines, prepare,
    split_lines,
};
use crate::model::ConfigItem;
use crate::placeholders::RenderedItem;

/// The raw text engine.
#[derive(Clone, Copy, Debug, Default)]
pub struct Raw;

#[derive(Clone, Copy)]
enum Op {
    Set(usize),
    Insert(usize),
    Delete,
    Content,
}

fn parse_locator(item: &RenderedItem) -> Result<Op, FormatError> {
    let locator = if item.id.path.is_empty() {
        &item.id.key
    } else {
        &item.id.path
    };
    let bad = |reason: &str| FormatError::Locator {
        item: item.id.to_string(),
        reason: reason.to_owned(),
    };
    if locator == "content" {
        return Ok(Op::Content);
    }
    let (op, number) = locator
        .split_once(':')
        .ok_or_else(|| bad("expected `line:N`, `insert:N`, `delete:N` or `content`"))?;
    let n: usize = number
        .parse()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(|| bad("line numbers start at 1"))?;
    match op {
        "line" => Ok(Op::Set(n)),
        "insert" => Ok(Op::Insert(n)),
        "delete" => Ok(Op::Delete),
        _ => Err(bad(
            "expected `line:N`, `insert:N`, `delete:N` or `content`",
        )),
    }
}

/// The number of a `line:N` locator.
pub fn line_number(locator: &str) -> Option<usize> {
    let number = locator.strip_prefix("line:")?.parse().ok();
    number.filter(|n| *n >= 1)
}

/// `locator` in a file without the numbered lines `gone`: what stands below them moves up.
pub fn moved_up(locator: &str, gone: &[usize]) -> String {
    let moved = locator.split_once(':').and_then(|(op, number)| {
        let number: usize = number.parse().ok()?;
        let above = gone.iter().filter(|gone| **gone < number).count();
        Some(format!("{op}:{}", number - above))
    });
    moved.unwrap_or_else(|| locator.to_owned())
}

/// See [`super::unfit_omissions`].
pub(super) fn unfit_omissions(load_existing: bool, items: &[ConfigItem]) -> Vec<Overlap> {
    let marked = items.iter().enumerate().filter(|(_, i)| i.omit_when_empty);
    marked
        .filter_map(|(item, marked)| {
            let locator = if marked.path.is_empty() {
                &marked.key
            } else {
                &marked.path
            };
            let reason = if load_existing {
                "a line can be left out only of a raw file that is written whole, with \
                 `load_existing` false"
            } else if line_number(locator).is_none() {
                "only a `line:N` item of a raw file can be left out"
            } else {
                return None;
            };
            Some(Overlap {
                item,
                reason: reason.to_owned(),
            })
        })
        .collect()
}

fn conflict(item: &RenderedItem, reason: &str) -> FormatError {
    FormatError::Conflict {
        item: item.id.to_string(),
        reason: reason.to_owned(),
    }
}

/// The line edits of one apply, checked against each other before the file is read.
#[derive(Default)]
struct Edits<'a> {
    sets: Vec<(usize, &'a RenderedItem)>,
    inserts: Vec<(usize, &'a RenderedItem)>,
    deletes: BTreeSet<&'a str>,
    /// Every insert and delete value: the lines these items add or remove.
    managed: BTreeSet<&'a str>,
}

impl<'a> Edits<'a> {
    fn add(&mut self, op: Op, item: &'a RenderedItem) {
        match op {
            Op::Set(at) => self.sets.push((at, item)),
            Op::Insert(at) => {
                self.inserts.push((at, item));
                self.managed.insert(&item.value);
            }
            Op::Delete => {
                self.deletes.insert(&item.value);
                self.managed.insert(&item.value);
            }
            Op::Content => {}
        }
    }

    fn is_empty(&self) -> bool {
        self.sets.is_empty() && self.managed.is_empty()
    }

    /// Refuses the combinations that have no single result to settle on.
    fn check(&self) -> Result<(), FormatError> {
        if let Some((_, item)) = self
            .inserts
            .iter()
            .find(|(_, i)| self.deletes.contains(i.value.as_str()))
        {
            return Err(conflict(item, "the line is both inserted and deleted"));
        }
        if let Some((_, item)) = self
            .sets
            .iter()
            .find(|(_, i)| self.managed.contains(i.value.as_str()))
        {
            return Err(conflict(
                item,
                "a numbered line cannot equal an insert or delete value",
            ));
        }
        Ok(())
    }
}

impl Format for Raw {
    fn apply(
        &self,
        existing: Option<&str>,
        items: &[RenderedItem],
        mode: Mode,
    ) -> Result<String, FormatError> {
        super::refuse_removals(items, "raw")?;
        let existing = prepare(existing, items, mode)?;

        let mut whole: Option<&str> = None;
        let mut edits = Edits::default();
        for item in items {
            let op = parse_locator(item)?;
            if matches!(op, Op::Content) {
                whole = Some(&item.value);
            } else if item.value.contains(['\r', '\n']) {
                return Err(FormatError::Value {
                    item: item.id.to_string(),
                    reason: "a line edit holds one line".to_owned(),
                });
            }
            edits.add(op, item);
        }
        if let Some(content) = whole {
            if !edits.is_empty() {
                return Err(FormatError::Conflict {
                    item: "content".to_owned(),
                    reason: "whole-file content cannot be combined with line edits".to_owned(),
                });
            }
            check_size(content.len())?;
            return Ok(content.to_owned());
        }
        edits.check()?;

        let lines = split_lines(existing);
        let eol = detect_eol(&lines);
        let numbered = lines
            .iter()
            .filter(|l| !edits.managed.contains(l.text.as_str()))
            .count();
        let end = numbered + 1;

        let mut set: BTreeMap<usize, &str> = BTreeMap::new();
        edits.sets.sort_by_key(|(at, _)| *at);
        let mut last_number = numbered;
        for (at, item) in &edits.sets {
            if *at > last_number + 1 {
                return Err(conflict(item, "the line is beyond the end of the file"));
            }
            last_number = last_number.max(*at);
            set.insert(*at, &item.value);
        }
        // An insert value named twice goes to the lower position, whatever the item order.
        edits.inserts.sort_by_key(|(at, _)| *at);
        let present: BTreeSet<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        let mut queued: BTreeSet<&str> = BTreeSet::new();
        let mut inserts: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        for (at, item) in &edits.inserts {
            if *at > end {
                return Err(conflict(item, "the line is beyond the end of the file"));
            }
            let value = item.value.as_str();
            if !present.contains(value) && queued.insert(value) {
                inserts.entry(*at).or_default().push(value);
            }
        }

        let fresh = |text: &str| Line {
            text: text.to_owned(),
            eol: eol.clone(),
        };
        let mut out: Vec<Line> = Vec::with_capacity(lines.len() + inserts.len() + 1);
        let mut number = 0;
        for line in &lines {
            if edits.deletes.contains(line.text.as_str()) {
                continue;
            }
            if edits.managed.contains(line.text.as_str()) {
                out.push(line.clone());
                continue;
            }
            number += 1;
            out.extend(inserts.get(&number).into_iter().flatten().map(|t| fresh(t)));
            match set.get(&number) {
                Some(text) => out.push(Line {
                    text: (*text).to_owned(),
                    eol: line.eol.clone(),
                }),
                None => out.push(line.clone()),
            }
        }
        out.extend(inserts.get(&end).into_iter().flatten().map(|t| fresh(t)));
        out.extend(set.range(end..).map(|(_, t)| fresh(t)));
        let last = out.len().saturating_sub(1);
        for line in &mut out[..last] {
            if line.eol.is_empty() {
                line.eol.clone_from(&eol);
            }
        }
        // An empty last line without a terminator would read back as no line at all.
        if let Some(line) = out
            .last_mut()
            .filter(|l| l.text.is_empty() && l.eol.is_empty())
        {
            line.eol.clone_from(&eol);
        }
        // A bare CR followed by an empty line ending in LF would read back as one CRLF.
        for i in 1..out.len() {
            if out[i - 1].eol == "\r" && out[i].text.is_empty() && out[i].eol == "\n" {
                "\r".clone_into(&mut out[i].eol);
            }
        }
        let text = join_lines(&out);
        check_size(text.len())?;
        Ok(text)
    }
}
