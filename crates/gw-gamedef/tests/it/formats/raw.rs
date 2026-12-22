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
        item("insert:5", "", "", "footer"),
    ];
    golden(
        Raw,
        &fixture("raw_existing.txt"),
        &items,
        "raw_insert_delete.txt",
    );
}

#[test]
fn delete_leaves_other_content_and_insert_is_not_repeated() {
    let existing = "a\nb\n";
    assert_eq!(
        merge(Raw, existing, &[item("delete:1", "", "", "b")]).unwrap(),
        existing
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

#[test]
fn deleting_an_empty_line_is_refused() {
    assert!(matches!(
        merge(Raw, "a\n\n\n", &[item("delete:2", "", "", "")]),
        Err(FormatError::Value { .. })
    ));
}
