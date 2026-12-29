use gw_gamedef::ContentType::Ini;
use gw_gamedef::formats::{self, FormatError, Mode};

use super::{dup, fixture, golden, item, merge};

#[test]
fn merge_keeps_comments_order_and_unmanaged_keys() {
    let items = vec![
        item("", "Server", "Name", "My Server"),
        item("", "Server", "MaxPlayers", "20"),
        item("", "Server", "Port", "27015"),
        item(
            "",
            "/Script/Game.Settings",
            "Rules",
            "(Damage=2.0,Mode=\"hard\",Extra=1)",
        ),
        item("Pvp", "/Script/Game.Settings", "Rules", "false"),
        dup("/Script/Game.Settings", "+Mods", "Alpha"),
        dup("/Script/Game.Settings", "+Mods", "Delta"),
        item("", "New", "Key", "1"),
    ];
    golden(Ini, &fixture("ini_existing.ini"), &items, "ini_merged.ini");
}

#[test]
fn duplicate_groups_grow_and_shrink() {
    let existing = "[S]\n+A=1\n+A=2\nB=x\n";
    let grown = merge(
        Ini,
        existing,
        &[
            dup("S", "+A", "1"),
            dup("S", "+A", "2"),
            dup("S", "+A", "3"),
        ],
    )
    .unwrap();
    assert_eq!(grown, "[S]\n+A=1\n+A=2\n+A=3\nB=x\n");
    let shrunk = merge(Ini, existing, &[dup("S", "+A", "9")]).unwrap();
    assert_eq!(shrunk, "[S]\n+A=9\nB=x\n");
    let created = merge(
        Ini,
        "[S]\nB=x\n",
        &[dup("S", "+A", "1"), dup("S", "+A", "2")],
    )
    .unwrap();
    assert_eq!(created, "[S]\nB=x\n+A=1\n+A=2\n");
}

#[test]
fn names_match_without_case_and_keep_the_files_casing() {
    let merged = merge(
        Ini,
        "[server]\nname=old\n",
        &[item("", "SERVER", "NAME", "new")],
    )
    .unwrap();
    assert_eq!(merged, "[server]\nname=new\n");
}

#[test]
fn a_tuple_value_merges_per_sub_key() {
    let existing = "[S]\nRules=(A=1, B=2,C=(D=3,E=4))\n";
    let merged = merge(
        Ini,
        existing,
        &[
            item("B", "S", "Rules", "9"),
            item("Z", "S", "Rules", "\"x,y\""),
        ],
    )
    .unwrap();
    assert_eq!(merged, "[S]\nRules=(A=1, B=9,C=(D=3,E=4),Z=\"x,y\")\n");
    let whole = merge(Ini, existing, &[item("", "S", "Rules", "(A=5)")]).unwrap();
    assert_eq!(whole, "[S]\nRules=(A=5, B=2,C=(D=3,E=4))\n");
}

#[test]
fn a_sub_key_on_a_plain_value_is_a_conflict() {
    let err = merge(Ini, "[S]\nRules=plain\n", &[item("A", "S", "Rules", "1")]).unwrap_err();
    assert!(matches!(err, FormatError::Conflict { .. }), "{err:?}");
}

#[test]
fn line_endings_bom_and_a_missing_final_newline_are_kept() {
    let merged = merge(
        Ini,
        "\u{feff}[S]\r\nA=1\r\nB=2",
        &[item("", "S", "A", "10"), item("", "S", "C", "3")],
    )
    .unwrap();
    assert_eq!(merged, "\u{feff}[S]\r\nA=10\r\nB=2\r\nC=3\r\n");
    let untouched = merge(Ini, "[S]\nA=1\nB=2", &[item("", "S", "A", "1")]).unwrap();
    assert_eq!(untouched, "[S]\nA=1\nB=2");
}

#[test]
fn keys_before_the_first_section_belong_to_the_empty_category() {
    let merged = merge(
        Ini,
        "A=1\n\n[S]\nB=2\n",
        &[item("", "", "A", "5"), item("", "", "C", "6")],
    )
    .unwrap();
    assert_eq!(merged, "A=5\nC=6\n\n[S]\nB=2\n");
    let fresh = merge(Ini, "[S]\nB=2\n", &[item("", "", "C", "6")]).unwrap();
    assert_eq!(fresh, "C=6\n\n[S]\nB=2\n");
}

#[test]
fn keys_that_would_read_back_as_sections_or_comments_are_refused() {
    for key in ["[S", ";k", "#k"] {
        let err = merge(Ini, "[SC]\n", &[item("", "SC", key, "")]).unwrap_err();
        assert!(matches!(err, FormatError::Locator { .. }), "{key}: {err:?}");
    }
}

#[test]
fn a_key_starting_with_a_byte_order_mark_is_refused() {
    for key in ["\u{feff}", "\u{feff}k"] {
        let items = [item("", "", key, "\u{feff}")];
        let err = merge(Ini, "# c", &items).unwrap_err();
        assert!(
            matches!(err, FormatError::Locator { .. }),
            "{key:?}: {err:?}"
        );
    }
}

#[test]
fn overwrite_ignores_the_existing_file() {
    let out = formats::apply(
        Ini,
        Some("[Old]\nX=1\n"),
        &[item("", "S", "A", "1")],
        Mode::Overwrite,
    )
    .unwrap();
    assert_eq!(out, "[S]\nA=1\n");
    assert_eq!(formats::apply(Ini, None, &[], Mode::Merge).unwrap(), "");
}

#[test]
fn malformed_locators_and_values_are_refused() {
    for bad in [
        item("", "S", "", "1"),
        item("", "S", "A=B", "1"),
        item("", "S[x]", "A", "1"),
        item("", "S", "A", "1\nB=2"),
    ] {
        assert!(merge(Ini, "", &[bad]).is_err());
    }
}

#[test]
fn values_with_leading_blanks_do_not_grow_on_every_apply() {
    for value in [" a", "  a", "\ta", " ", " a ", "a "] {
        let items = [item("", "S", "K", value)];
        let first = merge(Ini, "[S]\nK=old\n", &items).unwrap();
        let second = merge(Ini, &first, &items).unwrap();
        assert_eq!(first, second, "{value:?}");
        let created = merge(Ini, "", &items).unwrap();
        assert_eq!(merge(Ini, &created, &items).unwrap(), created, "{value:?}");
    }
}

#[test]
fn hostile_tuple_items_are_refused_or_merge_to_a_fixed_point() {
    // The fuzzer's finding: the sub-key holds an unbalanced quote.
    let found = item("A\u{1}{\"a*", ":\u{14}4", ":{", "\0\0\0b\0\u{12}");
    let err = merge(Ini, "# c\n[S]S", &[found]).unwrap_err();
    assert!(matches!(err, FormatError::Locator { .. }), "{err:?}");

    let sub = |path: &str, value: &str| vec![item(path, "S", "R", value)];
    let whole = |value: &str| vec![item("", "S", "R", value)];
    let cases = [
        sub("a\"", "1"),
        sub("a\"b\"", "1"),
        sub("a(", "1"),
        sub("a)", "1"),
        sub("a,b", "1"),
        sub("a=b", "1"),
        sub(" a ", "1"),
        sub(" ", "1"),
        sub("a[{", "1"),
        sub("a", "\""),
        sub("a", "\"x\\\""),
        sub("a", "("),
        sub("a", ")"),
        sub("a", ")("),
        sub("a", "1,b=2"),
        sub("a", "x=y"),
        sub("a", "\"x,(y\""),
        sub("a", "(b=1,c=(d=2))"),
        sub("a", " 1 "),
        sub("a", ""),
        whole("( )"),
        whole("(,)"),
        whole("(A=1,a=2)"),
        whole("(A=1, A=1)"),
        whole("(A=\"x)"),
        vec![item("a", "S", "R", "1"), item("", "S", "R", "plain")],
        vec![item("", "S", "R", "plain"), item("a", "S", "R", "1")],
        vec![dup("S", "R", " (a=1)"), item("a", "S", "R", "")],
    ];
    for existing in ["", "[S]\nR=(a=0,z=\"q,r\")\n", "[S]\nR=()\n", "[S]\nR=x\n"] {
        for items in &cases {
            if let Ok(first) = merge(Ini, existing, items) {
                let second = merge(Ini, &first, items);
                assert_eq!(
                    second.as_deref(),
                    Ok(first.as_str()),
                    "{existing:?} {items:?}"
                );
            }
        }
    }
}

#[test]
fn a_palworld_option_tuple_keeps_nesting_and_quoted_commas() {
    let existing = "[/Script/Pal.PalGameWorldSettings]\nOptionSettings=(Difficulty=None,ServerName=\"a, (b)\",CrossplayPlatforms=(Steam,Xbox))\n";
    let category = "/Script/Pal.PalGameWorldSettings";
    let items = [item(
        "ServerDescription",
        category,
        "OptionSettings",
        "\"x, y=(z\"",
    )];
    let merged = merge(Ini, existing, &items).unwrap();
    assert_eq!(
        merged,
        existing.replace("Xbox))", "Xbox),ServerDescription=\"x, y=(z\")")
    );
    assert_eq!(merge(Ini, &merged, &items).unwrap(), merged);
}

#[test]
fn a_padded_section_name_is_the_section_without_the_blanks() {
    for name in [
        "S ",
        " S",
        "S\t",
        "S\u{b}",
        "S\u{c}",
        "S\u{85}",
        "S\u{a0}",
        "S\u{2028}",
        "\u{3000}S",
    ] {
        let set = [item("", name, "k", "v")];
        let first = merge(Ini, "[A]\nx=1\n", &set).unwrap();
        assert_eq!(first, "[A]\nx=1\n\n[S]\nk=v\n", "{name:?}");
        assert_eq!(merge(Ini, &first, &set).unwrap(), first, "{name:?}");
        let merged = merge(Ini, "[ s ]\nk=old\n", &set).unwrap();
        assert_eq!(merged, "[ s ]\nk=v\n", "{name:?}");
    }
    // Only the names differ, so both items set the same key and the last one counts.
    let both = [item("", " S ", "k", "1"), item("", "S", "k", "2")];
    assert_eq!(merge(Ini, "", &both).unwrap(), "[S]\nk=2\n");
}

#[test]
fn a_blank_section_name_means_the_lines_before_the_first_section() {
    let set = [item("", " \u{a0}", "k", "v")];
    let first = merge(Ini, "a=1\n[S]\nk=x\n", &set).unwrap();
    assert_eq!(first, "a=1\nk=v\n[S]\nk=x\n");
    assert_eq!(merge(Ini, &first, &set).unwrap(), first);
}

#[test]
fn a_section_that_is_there_twice_is_updated_and_kept() {
    let existing = "[ S ]\nk=old\nmine=1\n\n[ S ]\nk=old\n";
    let set = [item("", " S ", "k", "new")];
    let first = merge(Ini, existing, &set).unwrap();
    assert_eq!(first, "[ S ]\nk=new\nmine=1\n\n[ S ]\nk=new\n");
    assert_eq!(merge(Ini, &first, &set).unwrap(), first);
}
