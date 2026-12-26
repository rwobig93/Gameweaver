//! Property tests of the config merge engine: applying the same items twice changes nothing,
//! and hostile existing files and items are refused or merged without panicking.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use gw_gamedef::formats::{self, Mode};
use gw_gamedef::{ContentType, ItemId, RenderedItem};
use proptest::prelude::*;

fn rendered(path: String, category: String, key: String, value: String, dup: bool) -> RenderedItem {
    RenderedItem {
        id: ItemId {
            path,
            category,
            key,
        },
        value,
        duplicate_key: dup,
    }
}

/// Text built from the characters that give each format its structure.
fn text(alphabet: &'static str) -> impl Strategy<Value = String> {
    proptest::collection::vec(
        proptest::sample::select(alphabet.chars().collect::<Vec<_>>()),
        0..60,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

fn ini_items() -> impl Strategy<Value = Vec<RenderedItem>> {
    let plain = proptest::collection::vec(
        (
            "[A-Za-z]{0,3}",
            "[A-Za-z+!.]{1,4}",
            "[A-Za-z0-9=;# ]{0,6}",
            any::<bool>(),
        )
            .prop_map(|(category, key, value, dup)| {
                rendered(String::new(), category, key, value, dup)
            }),
        0..6,
    );
    prop_oneof![plain, ini_tuple_items()]
}

/// Sub-key and whole-tuple items on a few shared keys, with the delimiters of the tuple syntax.
fn ini_tuple_items() -> impl Strategy<Value = Vec<RenderedItem>> {
    let path = prop_oneof![3 => Just(String::new()), 3 => "[aAb]", 1 => "[a\"(),= ]{1,3}"];
    let value = prop_oneof![
        "[a1\"(),=\\\\ ]{0,6}",
        "\\((([aAb]=[1\" ]{0,2}|[x ]{0,1}),?){0,3}\\)",
    ];
    proptest::collection::vec(
        (path, "[kK]", value, any::<bool>())
            .prop_map(|(path, key, value, dup)| rendered(path, "S".to_owned(), key, value, dup)),
        0..4,
    )
}

/// `-` is left out: it appends to an array, so applying it twice appends twice by design.
fn json_items() -> impl Strategy<Value = Vec<RenderedItem>> {
    // Pointers none of which is a prefix of another, so no item can put a scalar in the way
    // of a later one.
    let pointers = ["/a/b", "/x/0", "/p", "/q/r", "/s~1t"];
    let value = proptest::sample::select(
        &[
            "1",
            "\"v\"",
            "true",
            "null",
            "{}",
            "[1,2]",
            "{\"k\":1}",
            "1.50",
        ][..],
    );
    let nested =
        proptest::collection::btree_map(0..pointers.len(), ("[a-z]{0,2}", value.clone()), 0..5)
            .prop_map(move |map| {
                map.into_iter()
                    .map(|(i, (key, value))| {
                        rendered(
                            pointers[i].to_owned(),
                            String::new(),
                            key,
                            value.to_owned(),
                            false,
                        )
                    })
                    .collect::<Vec<_>>()
            });
    let whole = value.prop_map(|value| {
        vec![rendered(
            String::new(),
            String::new(),
            String::new(),
            value.to_owned(),
            false,
        )]
    });
    prop_oneof![4 => nested, 1 => whole]
}

fn xml_items() -> impl Strategy<Value = Vec<RenderedItem>> {
    let path =
        proptest::sample::select(&["a/b", "a/b[@x]", "a/c/@y", "a/c/d", "a[@z]", "a/e/f/g"][..]);
    let value = proptest::sample::select(&["1", "x &amp; y", "&lt;t&gt;", "&#10;", ""][..]);
    proptest::collection::vec(
        (path, value).prop_map(|(path, value)| {
            rendered(
                path.to_owned(),
                String::new(),
                String::new(),
                value.to_owned(),
                false,
            )
        }),
        0..6,
    )
}

/// Any mix of line sets, inserts, deletes and whole-file content, with empty values and values
/// that often equal existing lines. Combinations the engine refuses are skipped by the test.
fn raw_items() -> impl Strategy<Value = Vec<RenderedItem>> {
    let kind = prop_oneof![
        3 => Just("line"),
        3 => Just("insert"),
        3 => Just("delete"),
        1 => Just("content"),
    ];
    let value = prop_oneof!["[ab ]{0,3}", "[a-z ]{0,5}"];
    let edit = (kind, 1_u8..7, value, any::<bool>()).prop_map(|(kind, n, value, dup)| {
        let path = if kind == "content" {
            kind.to_owned()
        } else {
            format!("{kind}:{n}")
        };
        rendered(path, String::new(), String::new(), value, dup)
    });
    let whole = "[a-z \n]{0,8}".prop_map(|value| {
        vec![rendered(
            "content".to_owned(),
            String::new(),
            String::new(),
            value,
            false,
        )]
    });
    prop_oneof![6 => proptest::collection::vec(edit, 0..7), 1 => whole]
}

/// The merge is a fixed point after one application, in both modes.
fn assert_idempotent(
    content: ContentType,
    existing: &str,
    items: &[RenderedItem],
) -> Result<(), TestCaseError> {
    for mode in [Mode::Merge, Mode::Overwrite] {
        if let Ok(first) = formats::apply(content, Some(existing), items, mode) {
            let second = formats::apply(content, Some(&first), items, mode);
            prop_assert_eq!(
                second.as_deref(),
                Ok(first.as_str()),
                "{:?} {:?}",
                content,
                mode
            );
            if mode == Mode::Overwrite {
                let from_nothing = formats::apply(content, None, items, mode);
                prop_assert_eq!(from_nothing.as_deref(), Ok(first.as_str()));
            }
        }
    }
    Ok(())
}

proptest! {
    #[test]
    fn ini_merge_is_idempotent(existing in prop_oneof![
        text("[]=;#aAb+ \n\r"),
        text("[S]\nk=(aAb1\",) \\"),
        Just("[S]\nk=(a=1,b=\"x,y\")\n".to_owned()),
    ], items in ini_items()) {
        assert_idempotent(ContentType::Ini, &existing, &items)?;
    }

    #[test]
    fn json_merge_is_idempotent(existing in prop_oneof![
        text("{}[]\":,01ab \n"),
        Just("{\"a\":{\"b\":1},\"x\":[0]}".to_owned()),
        Just("{\"a\":[1],\"x\":{}}".to_owned()),
    ], items in json_items()) {
        assert_idempotent(ContentType::Json, &existing, &items)?;
    }

    #[test]
    fn xml_merge_is_idempotent(existing in prop_oneof![
        text("<>/ab=\"'&;!-[]?cde\n"),
        Just("<a><b x=\"1\"/><c>t</c></a>".to_owned()),
        Just("<?xml version=\"1.0\"?>\n<a z=\"0\"><!-- c --><b>1</b></a>".to_owned()),
    ], items in xml_items()) {
        assert_idempotent(ContentType::Xml, &existing, &items)?;
    }

    #[test]
    fn raw_merge_is_idempotent(existing in text("ab \n\r"), items in raw_items()) {
        assert_idempotent(ContentType::Raw, &existing, &items)?;
        if let Ok(merged) = formats::apply(ContentType::Raw, Some(&existing), &items, Mode::Merge) {
            let lines: Vec<&str> = merged.split(['\r', '\n']).collect();
            for item in &items {
                if item.id.path.starts_with("insert:") {
                    prop_assert!(lines.contains(&item.value.as_str()), "insert missing");
                }
                if item.id.path.starts_with("delete:") && !item.value.is_empty() {
                    prop_assert!(!lines.contains(&item.value.as_str()), "delete left a line");
                }
            }
        }
    }

    #[test]
    fn merged_ini_keeps_what_the_items_do_not_name(
        keep_key in "[a-z]{3,6}",
        keep_value in "[a-z0-9]{1,6}",
        value in "[a-z0-9]{0,6}",
    ) {
        let existing = format!("# note\n[S]\n{keep_key}={keep_value}\n");
        let item = rendered(String::new(), "S".to_owned(), "other".to_owned(), value.clone(), false);
        let merged = formats::apply(ContentType::Ini, Some(&existing), &[item], Mode::Merge).unwrap();
        prop_assert!(merged.starts_with("# note\n[S]\n"));
        let kept = format!("{keep_key}={keep_value}");
        prop_assert!(merged.lines().any(|l| l == kept));
        let set = format!("other={value}");
        prop_assert!(merged.lines().any(|l| l == set));
    }
}
