//! Raw text files, edited by line number or replaced as a whole.
//!
//! The locator is the item `path` (or the `key` when the path is empty):
//!
//! | Locator | Effect |
//! | --- | --- |
//! | `line:N` | Sets line `N` (counted from 1) to the value; `N` one past the end appends |
//! | `insert:N` | Makes sure a line equal to the value exists, inserting it before line `N` if no such line does |
//! | `delete:N` | Removes line `N` when it equals the value; any other content there is left alone; an empty value is refused |
//! | `content` | Replaces the whole file with the value; it cannot be combined with line edits |
//!
//! All line numbers refer to the file as it was before the edits, so the order of items does not
//! matter. Insert and delete test the line content, which makes applying twice a no-op. Line
//! endings and an unterminated last line are kept.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    Format, FormatError, Line, Mode, check_size, detect_eol, join_lines, prepare, split_lines,
};
use crate::placeholders::RenderedItem;

/// The raw text engine.
#[derive(Clone, Copy, Debug, Default)]
pub struct Raw;

enum Op {
    Set(usize),
    Insert(usize),
    Delete(usize),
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
        "delete" => Ok(Op::Delete(n)),
        _ => Err(bad(
            "expected `line:N`, `insert:N`, `delete:N` or `content`",
        )),
    }
}

impl Format for Raw {
    fn apply(
        &self,
        existing: Option<&str>,
        items: &[RenderedItem],
        mode: Mode,
    ) -> Result<String, FormatError> {
        let existing = prepare(existing, items, mode)?;
        let lines = split_lines(existing);
        let eol = detect_eol(&lines);
        let n = lines.len();

        let mut whole: Option<&str> = None;
        let mut set: BTreeMap<usize, &str> = BTreeMap::new();
        let mut appended: Vec<&str> = Vec::new();
        let mut deletes: BTreeSet<usize> = BTreeSet::new();
        let mut inserts: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        let mut edited = false;

        for item in items {
            let op = parse_locator(item)?;
            let line_op = !matches!(op, Op::Content);
            edited |= line_op;
            let id = || item.id.to_string();
            if line_op && item.value.contains(['\r', '\n']) {
                return Err(FormatError::Value {
                    item: id(),
                    reason: "a line edit holds one line".to_owned(),
                });
            }
            let out_of_range = |what: &str| FormatError::Conflict {
                item: id(),
                reason: what.to_owned(),
            };
            match op {
                Op::Content => whole = Some(&item.value),
                Op::Set(at) if at <= n => {
                    set.insert(at, &item.value);
                }
                Op::Set(at) if at == n + 1 => appended.push(&item.value),
                Op::Set(_) => return Err(out_of_range("the line is beyond the end of the file")),
                Op::Insert(at) if at <= n + 1 => {
                    let present = lines.iter().any(|l| l.text == item.value)
                        || inserts.values().any(|q| q.contains(&item.value.as_str()));
                    if !present {
                        inserts.entry(at).or_default().push(&item.value);
                    }
                }
                Op::Insert(_) => {
                    return Err(out_of_range("the line is beyond the end of the file"));
                }
                Op::Delete(_) if item.value.is_empty() => {
                    return Err(FormatError::Value {
                        item: id(),
                        reason: "a delete names the line content; an empty line cannot be told from the next one after a delete".to_owned(),
                    });
                }
                Op::Delete(at) => {
                    if lines.get(at - 1).is_some_and(|l| l.text == item.value) {
                        deletes.insert(at);
                    }
                }
            }
        }

        if let Some(content) = whole {
            if edited {
                return Err(FormatError::Conflict {
                    item: "content".to_owned(),
                    reason: "whole-file content cannot be combined with line edits".to_owned(),
                });
            }
            check_size(content.len())?;
            return Ok(content.to_owned());
        }
        if let Some(at) = set.keys().find(|at| deletes.contains(at)) {
            return Err(FormatError::Conflict {
                item: format!("line:{at}"),
                reason: "the line is both set and deleted".to_owned(),
            });
        }

        let fresh = |text: &str| Line {
            text: text.to_owned(),
            eol: eol.clone(),
        };
        let mut out: Vec<Line> = Vec::with_capacity(n + appended.len());
        for (i, line) in lines.iter().enumerate() {
            let number = i + 1;
            out.extend(inserts.get(&number).into_iter().flatten().map(|t| fresh(t)));
            if deletes.contains(&number) {
                continue;
            }
            match set.get(&number) {
                Some(text) => out.push(Line {
                    text: (*text).to_owned(),
                    eol: line.eol.clone(),
                }),
                None => out.push(line.clone()),
            }
        }
        out.extend(
            inserts
                .get(&(n + 1))
                .into_iter()
                .flatten()
                .map(|t| fresh(t)),
        );
        out.extend(appended.iter().map(|t| fresh(t)));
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
