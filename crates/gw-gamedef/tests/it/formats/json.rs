use gw_gamedef::ContentType::Json;
use gw_gamedef::formats::{self, FormatError, Mode};

use super::{fixture, golden, item, merge};

#[test]
fn merge_sets_nested_values_and_keeps_the_rest_in_order() {
    let items = vec![
        item("/server/name", "", "", "\"My Server\""),
        item("/server/limits", "", "players", "32"),
        item("/server/pvp", "", "", "true"),
        item("/mods/2", "", "", "\"c\""),
        item("/mods/0", "", "", "\"A\""),
        item("/new/deep/key", "", "", "{\"x\": [1, 2]}"),
        item("/a~1b", "", "", "\"slash\""),
    ];
    golden(
        Json,
        &fixture("json_existing.json"),
        &items,
        "json_merged.json",
    );
}

#[test]
fn a_dash_appends_each_time_it_is_applied() {
    let once = merge(Json, "{\"a\":[1]}", &[item("/a/-", "", "", "2")]).unwrap();
    assert_eq!(once, "{\n  \"a\": [\n    1,\n    2\n  ]\n}\n");
}

#[test]
fn numbers_and_unmanaged_members_survive_byte_for_byte() {
    let out = merge(
        Json,
        "{\"n\":1.50,\"big\":12345678901234567890}",
        &[item("/x", "", "", "1")],
    )
    .unwrap();
    assert!(out.contains("\"n\": 1.50"), "{out}");
    assert!(out.contains("12345678901234567890"), "{out}");
}

#[test]
fn a_scalar_in_the_way_and_bad_indexes_conflict() {
    for items in [
        item("/zeta/inner", "", "", "1"),
        item("/mods/7", "", "", "1"),
        item("/mods/name", "", "", "1"),
    ] {
        let err = merge(Json, &fixture("json_existing.json"), &[items]).unwrap_err();
        assert!(matches!(err, FormatError::Conflict { .. }), "{err:?}");
    }
}

#[test]
fn a_null_in_the_way_becomes_an_object() {
    let out = merge(
        Json,
        &fixture("json_existing.json"),
        &[item("/alpha/x", "", "", "1")],
    )
    .unwrap();
    assert!(out.contains("\"alpha\": {\n    \"x\": 1\n  }"), "{out}");
}

#[test]
fn the_root_pointer_replaces_the_document() {
    let out = merge(Json, "{\"a\":1}", &[item("", "", "", "[1]")]).unwrap();
    assert_eq!(out, "[\n  1\n]\n");
}

#[test]
fn invalid_existing_files_and_values_are_refused() {
    assert!(matches!(
        merge(Json, "{\"a\": ", &[item("/x", "", "", "1")]).unwrap_err(),
        FormatError::Parse { .. }
    ));
    assert!(matches!(
        merge(Json, "{}", &[item("/x", "", "", "{broken")]).unwrap_err(),
        FormatError::Value { .. }
    ));
    for bad in ["x", "/a~2", "/a~"] {
        assert!(matches!(
            merge(Json, "{}", &[item(bad, "", "", "1")]).unwrap_err(),
            FormatError::Locator { .. }
        ));
    }
}

#[test]
fn deep_documents_are_refused_not_recursed() {
    let deep = format!("{}1{}", "[".repeat(5000), "]".repeat(5000));
    assert!(matches!(
        merge(Json, &deep, &[item("/x", "", "", "1")]).unwrap_err(),
        FormatError::Parse { .. }
    ));
}

#[test]
fn overwrite_and_empty_files_start_from_an_empty_object() {
    let out = formats::apply(
        Json,
        Some("{\"keep\":1}"),
        &[item("/a", "", "", "1")],
        Mode::Overwrite,
    )
    .unwrap();
    assert_eq!(out, "{\n  \"a\": 1\n}\n");
    assert_eq!(merge(Json, "  \n", &[]).unwrap(), "{}\n");
}

#[test]
fn a_result_deeper_than_the_reader_accepts_is_refused() {
    let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
    let fits = [item("/a", "", "", &nested(127))];
    let first = merge(Json, "", &fits).unwrap();
    assert_eq!(merge(Json, &first, &fits).unwrap(), first);
    assert!(matches!(
        merge(Json, "", &[item("/a", "", "", &nested(128))]),
        Err(FormatError::Value { .. })
    ));
}

#[test]
fn a_value_that_leaves_no_place_for_an_earlier_item_is_refused() {
    let scalar_last = [item("/a/b", "", "", "1"), item("/a", "", "", "5")];
    assert!(matches!(
        merge(Json, "", &scalar_last),
        Err(FormatError::Conflict { item, .. }) if item == "/a/b[]"
    ));
    // Every overwrite starts from an empty document, so the same set has one stable result.
    let written = formats::apply(Json, None, &scalar_last, Mode::Overwrite).unwrap();
    assert_eq!(written, "{\n  \"a\": 5\n}\n");

    for repeatable in [
        [item("/a", "", "", "{\"c\":2}"), item("/a/b", "", "", "1")],
        [item("/a/b", "", "", "1"), item("/a", "", "", "{\"c\":2}")],
        [item("/a/b", "", "", "1"), item("/a", "", "", "null")],
    ] {
        let first = merge(Json, "", &repeatable).unwrap();
        assert_eq!(merge(Json, &first, &repeatable).unwrap(), first);
    }
}
