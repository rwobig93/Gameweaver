//! Items and launch options that are left out while a value in them is unset or empty: what the
//! file and the command line look like then, and which definitions may ask for it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use gw_gamedef::formats::raw;
use gw_gamedef::formats::{self, FormatError, Mode};
use gw_gamedef::{
    ContentType, Definition, Os, PlaceholderValues, ProfileOverlay, build_launch, render_resource,
    resolve, validate_definition,
};
use serde_json::{Value, json};

fn definition(content: &str, items: &Value, option: &Value) -> Definition {
    let json = json!({
        "schema_version": 1,
        "resources": [{
            "key": "settings", "kind": "config_file", "content": content,
            "path_linux": "settings", "items": items,
        }],
        "launch": [{ "key": "run", "executable": "server", "args": ["-a"], "options": [option] }],
    });
    Definition::from_json(&json.to_string()).expect("parses")
}

fn option() -> Value {
    json!({
        "key": "join", "enabled": true, "omit_when_empty": true,
        "args": ["-password", "{{gw.password}}"],
    })
}

fn values(password: &str, admin: &str) -> PlaceholderValues {
    PlaceholderValues::new()
        .with_server_name("Home")
        .with_password(password)
        .with_admin_password(admin)
}

/// The file after an apply of the settings with `values` on `existing`, which a second apply
/// leaves alone.
fn written(definition: &Definition, existing: &str, values: &PlaceholderValues) -> String {
    let resource = &definition.resources[0];
    let items = render_resource(resource, values).expect("renders");
    let apply = |text: &str| formats::apply(resource.content, Some(text), &items, Mode::Merge);
    let once = apply(existing).expect("applies");
    assert_eq!(apply(&once).expect("applies again"), once);
    once
}

#[test]
fn an_ini_item_leaves_the_file_while_its_value_is_empty() {
    let definition = definition(
        "ini",
        &json!([
            { "category": "Server", "key": "Name", "value": "{{gw.server_name}}" },
            { "category": "Server", "key": "Join", "value": "{{gw.password}}", "omit_when_empty": true },
            { "category": "Server", "key": "Tuple", "path": "Admin", "value": "{{gw.admin_password}}",
              "omit_when_empty": true },
            { "category": "Server", "key": "Users", "value": "all", "duplicate_key": true },
            { "category": "Server", "key": "Users", "value": "admin:{{gw.admin_password}}",
              "duplicate_key": true, "omit_when_empty": true }
        ]),
        &option(),
    );
    let existing = "; mine\n[Server]\nTuple=(Pvp=True)\nUsers=old\nOther=1\n";
    let both = written(&definition, existing, &values("j", "a"));
    assert_eq!(
        both,
        "; mine\n[Server]\nTuple=(Pvp=True,Admin=a)\nUsers=all\nUsers=admin:a\nOther=1\nName=Home\n\
         Join=j\n"
    );
    assert_eq!(
        written(&definition, &both, &values("", "")),
        "; mine\n[Server]\nTuple=(Pvp=True)\nUsers=all\nOther=1\nName=Home\n"
    );
    // A value that was never set counts like an empty one, and the item comes back with it.
    let unset = PlaceholderValues::new().with_server_name("Home");
    let without = written(&definition, &both, &unset);
    assert!(!without.contains("Join"), "{without}");
    assert!(written(&definition, &without, &values("j", "a")).contains("Join=j\n"));
}

#[test]
fn a_json_item_leaves_the_file_while_its_value_is_empty() {
    let group =
        |name: &str, value: &str| json!(format!(r#"{{"name":"{name}","password":"{value}"}}"#));
    let definition = definition(
        "json",
        &json!([
            { "path": "/join", "value": "\"{{gw.password}}\"", "omit_when_empty": true },
            { "path": "/groups", "value": format!("[{}]", group("Friend", "").as_str().unwrap()) },
            { "path": "/groups/1", "value": group("Admin", "{{gw.admin_password}}"), "omit_when_empty": true }
        ]),
        &option(),
    );
    assert_eq!(
        validate_definition(&definition).expect("valid").warnings,
        []
    );
    let both = written(&definition, r#"{"keep":1.0}"#, &values("j", "a"));
    let parsed: Value = serde_json::from_str(&both).unwrap();
    assert_eq!(parsed["join"], "j");
    assert_eq!(parsed["groups"][1]["password"], "a");
    // No admin password means no admin group, not one that everybody may join.
    assert_eq!(
        written(&definition, &both, &values("", "")),
        "{\n  \"keep\": 1.0,\n  \"groups\": [\n    {\n      \"name\": \"Friend\",\n      \
         \"password\": \"\"\n    }\n  ]\n}\n"
    );
}

#[test]
fn an_element_of_an_array_that_stays_is_never_taken_out() {
    let items =
        json!([{ "path": "/list/0", "value": "\"{{gw.password}}\"", "omit_when_empty": true }]);
    let loose = definition("json", &items, &option());
    let error = validate_definition(&loose)
        .expect_err("refused")
        .to_string();
    assert!(error.contains("array element"), "{error}");

    let rendered = render_resource(&loose.resources[0], &values("", "")).unwrap();
    let apply = |text: &str| formats::apply(ContentType::Json, Some(text), &rendered, Mode::Merge);
    assert!(matches!(
        apply(r#"{"list":["a","b"]}"#),
        Err(FormatError::Conflict { .. })
    ));
    // The same locator below an object is a member like any other.
    assert_eq!(
        apply(r#"{"list":{"0":1}}"#).unwrap(),
        "{\n  \"list\": {}\n}\n"
    );
}

#[test]
fn an_option_is_left_out_while_its_value_is_empty() {
    let definition = definition("ini", &json!([]), &option());
    let args = |values: &PlaceholderValues| {
        build_launch(&definition, Os::Linux, values).unwrap()[0]
            .args
            .clone()
    };
    assert_eq!(args(&values("", "")), ["-a"]);
    assert_eq!(args(&PlaceholderValues::new()), ["-a"]);
    assert_eq!(args(&values("j", "")), ["-a", "-password", "j"]);
}

#[test]
fn a_mark_without_a_meaning_is_refused() {
    let refused = |content: &str, item: Value, option: &Value| {
        let mut item = item;
        item["omit_when_empty"] = json!(true);
        let definition = definition(content, &json!([item]), option);
        let issues = validate_definition(&definition)
            .expect_err("refused")
            .issues;
        let lines = issues
            .iter()
            .map(|i| format!("{}: {}", i.location, i.message));
        lines.collect::<Vec<_>>().join("\n")
    };
    let xml = refused(
        "xml",
        json!({ "path": "a/b", "value": "{{gw.password}}" }),
        &option(),
    );
    assert!(xml.contains("INI, JSON or raw"), "{xml}");
    let raw = refused(
        "raw",
        json!({ "path": "line:1", "value": "{{gw.password}}" }),
        &option(),
    );
    assert!(raw.contains("written whole"), "{raw}");
    // A name and a port are always there, so the mark would say nothing.
    let mut fixed = option();
    fixed["args"] = json!(["-port", "{{gw.game_port}}"]);
    let both = refused(
        "ini",
        json!({ "key": "a", "value": "{{gw.server_name}}" }),
        &fixed,
    );
    assert!(both.contains("items[0].omit_when_empty"), "{both}");
    assert!(both.contains("options[0].omit_when_empty"), "{both}");
}

#[test]
fn a_line_can_be_left_out_of_a_raw_file_that_is_written_whole() {
    let whole = |locator: &str| {
        let item =
            json!({ "path": locator, "value": "GSLT {{gw.game_token}}", "omit_when_empty": true });
        let mut definition = definition("raw", &json!([item]), &option());
        definition.resources[0].load_existing = false;
        validate_definition(&definition)
    };
    assert!(whole("line:7").is_ok());
    for locator in ["insert:7", "delete:7", "content"] {
        let issues = whole(locator).unwrap_err().issues;
        assert!(
            issues[0].message.contains("only a `line:N` item"),
            "{issues:?}"
        );
    }
    for (locator, moved) in [
        ("line:1", "line:1"),
        ("line:3", "line:2"),
        ("line:9", "line:7"),
        ("insert:4", "insert:3"),
        ("content", "content"),
    ] {
        assert_eq!(raw::moved_up(locator, &[2, 6]), moved);
    }
}

#[test]
fn a_profile_that_changes_the_value_keeps_the_mark() {
    let game = definition(
        "ini",
        &json!([{ "key": "Join", "value": "{{gw.password}}", "omit_when_empty": true }]),
        &option(),
    );
    let overlay = json!({
        "schema_version": 1,
        "resources": [{ "key": "settings", "items": [{ "key": "Join", "value": "x{{gw.password}}" }] }],
    });
    let overlay = ProfileOverlay::from_json(&overlay.to_string()).unwrap();
    let resolved = resolve(&game, None, &overlay).to_definition();
    let item = &resolved.resources[0].items[0];
    assert_eq!(item.value.as_str(), "x{{gw.password}}");
    assert!(item.omit_when_empty);
}

#[test]
fn a_fixed_value_of_a_profile_is_always_written() {
    let game = definition(
        "json",
        &json!([{ "path": "/join", "value": "\"{{gw.password}}\"", "omit_when_empty": true }]),
        &option(),
    );
    let overlay = |value: &str| {
        let overlay = json!({
            "schema_version": 1,
            "resources": [{ "key": "settings", "items": [{ "path": "/join", "value": value }] }],
        });
        ProfileOverlay::from_json(&overlay.to_string()).unwrap()
    };
    let (fixed, own) = (overlay("\"open\""), overlay("\"{{gw.password}}!\""));
    let marked = |shared: Option<&ProfileOverlay>, server: &ProfileOverlay| {
        let resolved = resolve(&game, shared, server).to_definition();
        validate_definition(&resolved).expect("a definition Woven accepts");
        resolved.resources[0].items[0].omit_when_empty
    };
    assert!(!marked(None, &fixed));
    assert!(!marked(Some(&own), &fixed));
    // A later layer that goes back to the password can leave it empty again.
    assert!(marked(Some(&fixed), &own));
}
