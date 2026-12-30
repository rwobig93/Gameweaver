use gw_gamedef::ContentType::Raw;
use gw_gamedef::formats::{self, FormatError, Mode};
use gw_gamedef::{PlaceholderValues, PortRole, Resource, render_resource};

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

#[test]
fn numbered_lines_append_without_a_gap() {
    let line = |n: usize| item(&format!("line:{n}"), "", "", &format!("l{n}"));
    let many: Vec<_> = (1..=12).rev().map(line).collect();
    let text = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nl11\nl12\n";
    assert_eq!(apply_twice("", &many), text);
    assert_eq!(apply_twice("a", &[line(2), line(3)]), "a\nl2\nl3\n");
    let mixed = [line(3), item("insert:2", "", "", "y"), line(2)];
    assert_eq!(apply_twice("a\n", &mixed), "a\ny\nl2\nl3\n");
    for items in [vec![line(2)], vec![line(1), line(3)]] {
        assert!(merge(Raw, "", &items).is_err());
    }
}

/// A resource whose lines are the whole file, one item per line.
fn written_lines(lines: &[&str]) -> Resource {
    let items: Vec<_> = lines
        .iter()
        .enumerate()
        .map(|(at, line)| serde_json::json!({"path": format!("line:{}", at + 1), "value": line}))
        .collect();
    serde_json::from_value(serde_json::json!({
        "key": "settings", "kind": "config_file", "content": "raw", "load_existing": false,
        "path_linux": "server.cfg", "items": items,
    }))
    .expect("resource")
}

fn values() -> PlaceholderValues {
    PlaceholderValues::new()
        .with_server_name("Bob's; server")
        .with_password("pw")
        .with_port(PortRole::Game, 27015)
        .with_port(PortRole::Query, 27016)
        .with_max_players(8)
}

#[test]
fn space_separated_files_are_written_line_by_line() {
    // The Forest, Unturned, Holdfast and a Source game.
    for (lines, expected) in [
        (
            &[
                "serverSteamPort 8766",
                "serverGamePort {{gw.game_port}}",
                "serverQueryPort {{gw.query_port}}",
                "serverName {{gw.server_name}}",
                "serverPlayers {{gw.max_players}}",
                "enableVAC off",
                "serverPassword {{gw.password}}",
                "serverPasswordAdmin ",
                "serverSteamAccount ",
                "serverAutoSaveInterval 30",
                "difficulty Normal",
                "initType Continue",
            ][..],
            "serverSteamPort 8766\nserverGamePort 27015\nserverQueryPort 27016\n\
             serverName Bob's; server\nserverPlayers 8\nenableVAC off\nserverPassword pw\n\
             serverPasswordAdmin \nserverSteamAccount \nserverAutoSaveInterval 30\n\
             difficulty Normal\ninitType Continue\n",
        ),
        (
            &[
                "Name {{gw.server_name}}",
                "Port {{gw.game_port}}",
                "MaxPlayers {{gw.max_players}}",
                "Map PEI",
                "PvE",
            ],
            "Name Bob's; server\nPort 27015\nMaxPlayers 8\nMap PEI\nPvE\n",
        ),
        (
            &[
                "server_name {{gw.server_name}}",
                "server_port {{gw.game_port}}",
                "",
                "!map_rotation start",
                "map_name AncientPlains",
                "!map_rotation end",
            ],
            "server_name Bob's; server\nserver_port 27015\n\n!map_rotation start\n\
             map_name AncientPlains\n!map_rotation end\n",
        ),
        (
            &[
                "hostname \"{{gw.server_name}}\"",
                "sv_password \"{{gw.password}}\"",
                "exec banned_user.cfg",
            ],
            "hostname \"Bob's; server\"\nsv_password \"pw\"\nexec banned_user.cfg\n",
        ),
    ] {
        let resource = written_lines(lines);
        let items = render_resource(&resource, &values()).expect("renders");
        for existing in [None, Some("old\nlines\n"), Some(expected)] {
            let written = formats::apply(Raw, existing, &items, Mode::Overwrite).expect("applies");
            assert_eq!(written, expected);
        }
    }
}

#[test]
fn a_value_cannot_end_the_quotes_of_a_console_command() {
    let resource = written_lines(&["hostname \"{{gw.server_name}}\""]);
    let values = PlaceholderValues::new().with_server_name("x\"; rcon_password \"open");
    assert!(render_resource(&resource, &values).is_err());
    // Outside of quotes the game reads the character as it is.
    let resource = written_lines(&["Name {{gw.server_name}}"]);
    let values = PlaceholderValues::new().with_server_name("The \"best\" one");
    assert!(render_resource(&resource, &values).is_ok());
}

#[test]
fn quotes_are_followed_in_every_way_a_game_may_read_them() {
    let render = |line: &str, name: &str| {
        let values = PlaceholderValues::new().with_server_name(name);
        render_resource(&written_lines(&[line]), &values)
    };
    // A backslash at the end would take the closing quote.
    assert!(render(r#"hostname "{{gw.server_name}}""#, r"Bob\").is_err());
    assert!(render(r#"hostname "{{gw.server_name}}""#, r"Bob\s").is_ok());
    assert!(render("Name {{gw.server_name}}", r"Bob\").is_ok());
    // A protected quote in the text of the line does not end the quotes.
    let line = r#"say "the \"best\ {{gw.server_name}}""#;
    assert!(render(line, r#"x"; quit"#).is_err());
    assert!(render(line, "server").is_ok());
    // Single quotes protect a value as well; an apostrophe does not open them.
    assert!(render("hostname '{{gw.server_name}}'", "x'; quit").is_err());
    assert!(render("hostname '{{gw.server_name}}'", r"Bob\").is_err());
    assert!(render(r#"hostname "{{gw.server_name}}""#, "Bob's").is_ok());
    assert!(render("say don't {{gw.server_name}}", "Bob's").is_ok());
}
