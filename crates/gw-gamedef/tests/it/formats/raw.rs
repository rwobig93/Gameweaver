use gw_gamedef::ContentType::Raw;
use gw_gamedef::formats::FormatError;

use super::{fixture, golden, item, merge};

#[test]
fn line_edits_use_the_original_numbering() {
    let items = vec![
        item("line:2", "", "", "SECOND"),
        item("line:4", "", "", "FOURTH"),
        item("line:5", "", "", "fifth"),
    ];
    golden(Raw, &fixture("raw_existing.txt"), &items, "raw_set.txt");
}

#[test]
fn insert_and_delete_test_the_line_content() {
    let items = vec![
        item("delete:3", "", "", "third line"),
        item("insert:1", "", "", "header"),
        item("insert:4", "", "", "footer"),
    ];
    golden(
        Raw,
        &fixture("raw_existing.txt"),
        &items,
        "raw_insert_delete.txt",
    );
}

#[test]
fn delete_removes_every_equal_line_and_insert_is_not_repeated() {
    let existing = "a\nb\n";
    assert_eq!(
        merge(Raw, existing, &[item("delete:1", "", "", "z")]).unwrap(),
        existing
    );
    assert_eq!(
        merge(Raw, existing, &[item("delete:1", "", "", "b")]).unwrap(),
        "a\n"
    );
    let once = merge(Raw, existing, &[item("insert:2", "", "", "x")]).unwrap();
    assert_eq!(once, "a\nx\nb\n");
    assert_eq!(
        merge(Raw, &once, &[item("insert:2", "", "", "x")]).unwrap(),
        once
    );
}

#[test]
fn whole_file_content_replaces_everything() {
    let out = merge(Raw, "old\n", &[item("content", "", "", "new text")]).unwrap();
    assert_eq!(out, "new text");
    let err = merge(
        Raw,
        "old\n",
        &[item("content", "", "", "x"), item("line:1", "", "", "y")],
    )
    .unwrap_err();
    assert!(matches!(err, FormatError::Conflict { .. }));
}

#[test]
fn unterminated_files_and_crlf_are_kept() {
    assert_eq!(
        merge(Raw, "a\r\nb", &[item("line:3", "", "", "c")]).unwrap(),
        "a\r\nb\r\nc\r\n"
    );
    assert_eq!(
        merge(Raw, "a\r\nb", &[item("line:2", "", "", "B")]).unwrap(),
        "a\r\nB"
    );
}

#[test]
fn bad_locators_and_ranges_fail() {
    for bad in [
        item("line:0", "", "", "x"),
        item("line:x", "", "", "x"),
        item("nope", "", "", "x"),
        item("line:9", "", "", "x"),
        item("insert:9", "", "", "x"),
        item("line:1", "", "", "two\nlines"),
    ] {
        assert!(merge(Raw, "a\n", &[bad]).is_err());
    }
}

#[test]
fn empty_values_apply_the_same_way_twice() {
    for (existing, items) in [
        ("b", vec![item("line:1", "", "", "")]),
        ("a\nb", vec![item("line:2", "", "", "")]),
        ("a\n", vec![item("line:2", "", "", "")]),
        ("a", vec![item("insert:2", "", "", "")]),
        ("", vec![item("line:1", "", "", "")]),
        ("\n\raaa", vec![item("line:3", "", "", "")]),
    ] {
        let first = merge(Raw, existing, &items).unwrap();
        assert_eq!(merge(Raw, &first, &items).unwrap(), first, "{existing:?}");
    }
    assert_eq!(
        merge(Raw, "a\nb", &[item("line:2", "", "", "")]).unwrap(),
        "a\n\n"
    );
}

/// Applies `items` twice and returns the first result after checking the second matches it.
fn apply_twice(existing: &str, items: &[gw_gamedef::RenderedItem]) -> String {
    let first = merge(Raw, existing, items).unwrap();
    let second = merge(Raw, &first, items).unwrap();
    assert_eq!(second, first, "second apply changed {existing:?}");
    first
}

#[test]
fn deleting_empty_lines_removes_every_one() {
    let items = [item("delete:2", "", "", "")];
    assert_eq!(apply_twice("a\n\n\nb\n\n", &items), "a\nb\n");
    assert_eq!(apply_twice("a\r\r\n\rb", &items), "a\rb");
}

#[test]
fn an_insert_does_not_move_a_delete() {
    let items = [item("insert:1", "", "", "c"), item("delete:4", "", "", "b")];
    assert_eq!(apply_twice("\n\nb\na", &items), "c\n\n\na");
}

#[test]
fn deleting_repeated_lines_removes_them_all() {
    let items = [item("delete:1", "", "", "v")];
    assert_eq!(apply_twice("v\nv\nx\nv\n", &items), "x\n");
}

#[test]
fn numbered_lines_skip_the_lines_inserts_and_deletes_manage() {
    assert_eq!(
        apply_twice(
            "a\nb\nc\n",
            &[item("insert:1", "", "", "h"), item("line:2", "", "", "B")]
        ),
        "h\na\nB\nc\n"
    );
    assert_eq!(
        apply_twice(
            "h\na\nb\n",
            &[item("insert:1", "", "", "h"), item("line:1", "", "", "A")]
        ),
        "h\nA\nb\n"
    );
    assert_eq!(
        apply_twice(
            "a\nx\nb\nc\n",
            &[item("delete:1", "", "", "x"), item("line:3", "", "", "C")]
        ),
        "a\nb\nC\n"
    );
    assert_eq!(
        apply_twice(
            "a\nx\n",
            &[
                item("delete:9", "", "", "x"),
                item("insert:2", "", "", "y"),
                item("line:2", "", "", "z"),
            ]
        ),
        "a\ny\nz\n"
    );
}

#[test]
fn edits_without_a_single_result_are_refused() {
    for items in [
        vec![item("insert:1", "", "", "x"), item("delete:2", "", "", "x")],
        vec![item("insert:1", "", "", "x"), item("line:2", "", "", "x")],
        vec![item("delete:1", "", "", ""), item("line:1", "", "", "")],
    ] {
        assert!(matches!(
            merge(Raw, "a\nb\n", &items),
            Err(FormatError::Conflict { .. })
        ));
    }
}
