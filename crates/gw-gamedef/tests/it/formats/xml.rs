use gw_gamedef::ContentType::Xml;
use gw_gamedef::formats::{self, FormatError, Mode};

use super::{fixture, golden, item, merge};

#[test]
fn merge_edits_attributes_and_text_and_keeps_everything_else() {
    let items = vec![
        item("Config/Server[@name]", "", "", "My &amp; Server"),
        item("Config/Server/@port", "", "", "27015"),
        item("Config/Server", "", "@mode", "pve"),
        item("Config/Server/Motd", "", "", "Hello &lt;you&gt;"),
        item("Config/Server/Flags", "", "", "on"),
        item("Config/Server/Limits/Max", "", "", "32"),
        item("Config/Mods/Mod[@id]", "", "", "1"),
        item("Config/Mods/Extra[@id]", "", "", "2"),
        item("Config/Version", "", "", "7"),
    ];
    golden(Xml, &fixture("xml_existing.xml"), &items, "xml_merged.xml");
}

/// The configuration of 7 Days to Die is one list of elements that differ in an attribute.
#[test]
fn an_element_is_selected_by_an_attribute_and_the_rest_stays_as_it_is() {
    let property = |name: &str, value: &str| {
        let path = format!("ServerSettings/property[@name='{name}']/@value");
        item(&path, "", "", value)
    };
    let items = vec![
        property("ServerName", "Tom &amp; &quot;Ann&quot;"),
        property("ServerPort", "27000"),
        property("ServerPassword", "x"),
        property("EACEnabled", "true"),
        property("UserDataFolder", "./data"),
    ];
    golden(
        Xml,
        &fixture("sdtd_existing.xml"),
        &items,
        "sdtd_merged.xml",
    );
}

#[test]
fn selectors_take_text_children_and_values_with_special_characters() {
    for (doc, path, key, want) in [
        (
            "<a><b k='1'>x</b><b k='2'>y</b></a>",
            "a/b[@k='2']",
            "",
            "<a><b k='1'>x</b><b k='2'>V</b></a>",
        ),
        (
            "<a><b k='1'/><b k='2'><c/></b></a>",
            "a/b[@k=\"2\"]",
            "c",
            "<a><b k='1'/><b k='2'><c>V</c></b></a>",
        ),
        // The value holds a separator, and the document writes it with entities.
        (
            "<a><b k=\"x/y &amp; &#122;\"/></a>",
            "a/b[@k='x/y & z']",
            "@v",
            "<a><b k=\"x/y &amp; &#122;\" v=\"V\"/></a>",
        ),
        (
            "<a><b/></a>",
            "a/b[@k='<\"&']/c[@l='1']",
            "@v",
            "<a><b/><b k=\"&lt;&quot;&amp;\"><c l=\"1\" v=\"V\"/></b></a>",
        ),
    ] {
        let set = [item(path, "", key, "V")];
        let out = merge(Xml, doc, &set).unwrap();
        assert_eq!(out, want, "{path}");
        assert_eq!(merge(Xml, &out, &set).unwrap(), want, "{path}");
    }
}

#[test]
fn an_ambiguous_selector_is_refused() {
    for doc in [
        "<a><b k='1'/><b k='1'/></a>",
        "<a><b k='1'/><b k='&#49;'/></a>",
        "<a><b k='1' k='2'/></a>",
    ] {
        let err = merge(Xml, doc, &[item("a/b[@k='1']/@v", "", "", "x")]).unwrap_err();
        assert!(
            matches!(err, FormatError::Conflict { .. }),
            "{doc}: {err:?}"
        );
    }
    // Only the siblings count, and only elements of that name.
    let doc = "<a><b k='1'/><c k='1'><b k='1'/></c></a>";
    assert!(merge(Xml, doc, &[item("a/b[@k='1']/@v", "", "", "x")]).is_ok());
}

#[test]
fn malformed_selectors_are_refused() {
    let long = format!("a/b[@k='{}']/@v", "x".repeat(201));
    for locator in [
        "a[@k='1']/b",
        "a/b[@k='1']/@k",
        "a/b[@k='1'][@v]",
        "a/b[@k='1'][@l='2']/@v",
        "a/b[k='1']/@v",
        "a/b[@k=1]/@v",
        "a/b[@k='']/@v",
        "a/b[@k='1\"]/@v",
        "a/b[@k='1'1']/@v",
        "a/b[@k='1']x/@v",
        "a/b[@k='1'/@v",
        "a/b[1]/@v",
        "a/b[@k='a\nb']/@v",
        long.as_str(),
    ] {
        let err = merge(Xml, "<a/>", &[item(locator, "", "", "1")]).unwrap_err();
        assert!(
            matches!(err, FormatError::Locator { .. }),
            "{locator}: {err:?}"
        );
    }
}

#[test]
fn items_that_change_what_another_one_selects_are_refused() {
    for writer in ["a/b/@k", "a/b[@l='1']/@k"] {
        let set = [
            item("a/b[@k='1']/@v", "", "", "x"),
            item(writer, "", "", "2"),
        ];
        let err = merge(Xml, "<a/>", &set).unwrap_err();
        assert!(
            matches!(err, FormatError::Conflict { .. }),
            "{writer}: {err:?}"
        );
    }
    let text = item("a/b[@k='1']", "", "", "x");
    let inner = |k: &str| item(&format!("a/b[@k='{k}']/c"), "", "", "x");
    assert!(merge(Xml, "<a/>", &[text.clone(), inner("1")]).is_err());
    assert!(merge(Xml, "<a/>", &[text, inner("2")]).is_ok());
}

#[test]
fn rendered_values_are_not_escaped_twice() {
    let out = merge(
        Xml,
        "<a><b/></a>",
        &[
            item("a/b", "", "", "x &amp; y &#10;"),
            item("a/b[@t]", "", "", "&quot;q&quot;"),
        ],
    )
    .unwrap();
    assert_eq!(out, "<a><b t=\"&quot;q&quot;\">x &amp; y &#10;</b></a>");
}

#[test]
fn an_empty_document_gets_a_declaration_and_a_root() {
    let out = formats::apply(
        Xml,
        None,
        &[item("a/b/c", "", "", "1"), item("a/b[@x]", "", "", "2")],
        Mode::Merge,
    )
    .unwrap();
    assert_eq!(
        out,
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<a>\n  <b x=\"2\">\n    <c>1</c>\n  </b>\n</a>\n"
    );
}

#[test]
fn doctype_and_entity_declarations_are_refused() {
    let bomb = "<?xml version=\"1.0\"?>\n<!DOCTYPE l [<!ENTITY a \"aaaaaaaaaa\"><!ENTITY b \"&a;&a;&a;&a;&a;&a;&a;&a;\">]>\n<l>&b;</l>";
    for existing in [bomb, "<!DOCTYPE a SYSTEM \"file:///etc/passwd\"><a/>"] {
        let err = merge(Xml, existing, &[item("l/x", "", "", "1")]).unwrap_err();
        assert!(matches!(err, FormatError::Parse { .. }), "{err:?}");
    }
}

#[test]
fn structural_conflicts_are_reported_not_overwritten() {
    let doc = "<a><b><c/></b></a>";
    for bad in [item("a/b", "", "", "text"), item("other/b", "", "", "1")] {
        let err = merge(Xml, doc, &[bad]).unwrap_err();
        assert!(matches!(err, FormatError::Conflict { .. }), "{err:?}");
    }
}

#[test]
fn bad_documents_locators_and_values_are_refused() {
    assert!(matches!(
        merge(Xml, "<a><b></a>", &[item("a/b", "", "", "1")]).unwrap_err(),
        FormatError::Parse { .. }
    ));
    assert!(matches!(
        merge(Xml, "<a/><b/>", &[item("a/b", "", "", "1")]).unwrap_err(),
        FormatError::Parse { .. }
    ));
    for locator in ["", "a//b", "a/b[@]", "a/1b", "a/b c", "a/b[@x"] {
        assert!(
            matches!(
                merge(Xml, "<a/>", &[item(locator, "", "", "1")]).unwrap_err(),
                FormatError::Locator { .. }
            ),
            "{locator}"
        );
    }
    for value in ["<x/>", "a & b", "&bogus;", "&#xZZ;", "\u{1}"] {
        assert!(
            matches!(
                merge(Xml, "<a/>", &[item("a/b", "", "", value)]).unwrap_err(),
                FormatError::Value { .. }
            ),
            "{value:?}"
        );
    }
    assert!(matches!(
        merge(Xml, "<a/>", &[item("a[@x]", "", "", "\"")]).unwrap_err(),
        FormatError::Value { .. }
    ));
}

#[test]
fn depth_and_size_are_limited() {
    let deep = format!("{}{}", "<a>".repeat(500), "</a>".repeat(500));
    assert!(matches!(
        merge(Xml, &deep, &[item("a/x", "", "", "1")]).unwrap_err(),
        FormatError::Parse { .. }
    ));
    let huge = "x".repeat(formats::MAX_DOCUMENT_BYTES + 1);
    assert!(matches!(
        merge(Xml, &huge, &[]).unwrap_err(),
        FormatError::TooLarge { .. }
    ));
}

#[test]
fn bom_and_crlf_documents_keep_their_bytes() {
    let doc = "\u{feff}<a>\r\n  <b>1</b>\r\n</a>\r\n";
    let out = merge(Xml, doc, &[item("a/b", "", "", "2")]).unwrap();
    assert_eq!(out, "\u{feff}<a>\r\n  <b>2</b>\r\n</a>\r\n");
}

#[test]
fn a_second_byte_order_mark_is_refused() {
    let set = [item("a/b", "", "", "1")];
    let two = "\u{feff}\u{feff}<a><b>0</b></a>";
    assert!(matches!(
        merge(Xml, two, &set),
        Err(FormatError::Parse { .. })
    ));
    assert!(matches!(
        merge(Xml, two, &[]),
        Err(FormatError::Parse { .. })
    ));
    assert_eq!(
        merge(Xml, "\u{feff}<a><b>0</b></a>", &set).unwrap(),
        "\u{feff}<a><b>1</b></a>"
    );
}

#[test]
fn text_and_an_element_in_the_same_element_are_refused() {
    for inner in ["a/b/c", "a/b/c[@x]", "a/b/c/d"] {
        let set = [item("a/b", "", "", "x"), item(inner, "", "", "1")];
        for existing in ["", "<a/>", "<a><b>y</b></a>"] {
            assert!(
                matches!(
                    merge(Xml, existing, &set),
                    Err(FormatError::Conflict { .. })
                ),
                "{inner} in {existing:?}"
            );
        }
        // Every overwrite starts from an empty document and never meets its own result.
        assert!(formats::apply(Xml, None, &set, Mode::Overwrite).is_ok());
    }
    let attribute = [item("a/b", "", "", "x"), item("a/b[@y]", "", "", "1")];
    assert_eq!(
        merge(Xml, "<a><b/></a>", &attribute).unwrap(),
        "<a><b y=\"1\">x</b></a>"
    );
}
