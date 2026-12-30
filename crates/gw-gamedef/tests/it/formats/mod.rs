//! Golden and behavior tests of the config merge engine.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod ini;
mod json;
mod raw;
mod render;
mod xml;

use std::path::PathBuf;

use gw_gamedef::formats::{self, FormatError, Mode};
use gw_gamedef::{ContentType, ItemId, RenderedItem};

/// A rendered item.
pub fn item(path: &str, category: &str, key: &str, value: &str) -> RenderedItem {
    RenderedItem {
        id: ItemId {
            path: path.to_owned(),
            category: category.to_owned(),
            key: key.to_owned(),
        },
        value: value.to_owned(),
        duplicate_key: false,
        remove: false,
    }
}

/// A rendered item of a duplicate-key group.
pub fn dup(category: &str, key: &str, value: &str) -> RenderedItem {
    RenderedItem {
        duplicate_key: true,
        ..item("", category, key, value)
    }
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/it/formats/fixtures")
        .join(name)
}

/// Fixture text with line endings normalized, so a checkout with CRLF conversion still matches.
pub fn fixture(name: &str) -> String {
    std::fs::read_to_string(fixture_path(name))
        .unwrap_or_else(|e| panic!("fixture {name}: {e}"))
        .replace("\r\n", "\n")
}

/// Applies `items` in merge mode.
pub fn merge(
    content: ContentType,
    existing: &str,
    items: &[RenderedItem],
) -> Result<String, FormatError> {
    formats::apply(content, Some(existing), items, Mode::Merge)
}

/// Asserts `actual` equals the golden file `name`, and that applying the same items to the
/// result changes nothing.
pub fn assert_golden(name: &str, actual: &str) {
    assert_eq!(
        actual,
        fixture(name),
        "output differs from tests/it/formats/fixtures/{name}"
    );
}

/// Merges, compares with the golden file and checks idempotence.
pub fn golden(content: ContentType, existing: &str, items: &[RenderedItem], expected: &str) {
    let first = merge(content, existing, items).expect("first apply");
    assert_golden(expected, &first);
    let second = merge(content, &first, items).expect("second apply");
    assert_eq!(first, second, "applying twice must not change the file");
}
