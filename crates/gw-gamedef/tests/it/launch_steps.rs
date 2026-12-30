//! Several launch steps per server: per-OS step and primary limits, start order and the
//! primary pick.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::assert_is_empty)]

use gw_gamedef::{
    Definition, IssueCode, Os, PlaceholderValues, ProfileOverlay, SCHEMA_VERSION, build_launch,
    launch_order, primary_index, primary_step, resolve, secondary_steps, validate_definition,
};
use serde_json::{Value, json};

#[allow(clippy::needless_pass_by_value)]
fn definition(launch: Value) -> Definition {
    serde_json::from_value(json!({"schema_version": SCHEMA_VERSION, "launch": launch}))
        .expect("definition")
}

fn step(key: &str, priority: u16) -> Value {
    json!({"key": key, "executable": format!("bin/{key}"), "priority": priority})
}

fn codes(def: &Definition) -> Vec<IssueCode> {
    validate_definition(def)
        .err()
        .map_or_else(Vec::new, |e| e.issues.into_iter().map(|i| i.code).collect())
}

#[test]
fn at_most_four_steps_apply_to_one_os() {
    let four = definition(json!([
        step("a", 1),
        step("b", 2),
        step("c", 3),
        step("d", 4)
    ]));
    assert!(codes(&four).is_empty());

    let five = definition(json!([
        step("a", 1),
        step("b", 2),
        step("c", 3),
        step("d", 4),
        step("e", 5)
    ]));
    // A step without `os` counts for both operating systems.
    assert_eq!(
        codes(&five),
        [IssueCode::TooManySteps, IssueCode::TooManySteps]
    );

    // Five steps in total, but at most four per OS.
    let mut split = vec![step("a", 1), step("b", 2), step("c", 3)];
    split.push(json!({"key": "l", "executable": "bin/l", "os": "linux"}));
    split.push(json!({"key": "w", "executable": "bin/w.exe", "os": "windows"}));
    assert!(codes(&definition(Value::Array(split))).is_empty());
}

#[test]
fn at_most_one_primary_per_os() {
    let two = definition(json!([
        {"key": "a", "executable": "bin/a", "primary": true},
        {"key": "b", "executable": "bin/b", "primary": true},
    ]));
    assert_eq!(
        codes(&two),
        [IssueCode::MultiplePrimary, IssueCode::MultiplePrimary]
    );
    let per_os = definition(json!([
        {"key": "a", "executable": "bin/a", "primary": true, "os": "linux"},
        {"key": "b", "executable": "bin/b.exe", "primary": true, "os": "windows"},
    ]));
    assert!(codes(&per_os).is_empty());
    let serialized = serde_json::to_value(IssueCode::MultiplePrimary).unwrap();
    assert_eq!(serialized, "launch.multiple_primary");
    let serialized = serde_json::to_value(IssueCode::TooManySteps).unwrap();
    assert_eq!(serialized, "launch.too_many_steps");
}

#[test]
fn no_applicable_step_is_not_a_validation_error() {
    let def = definition(json!([{"key": "w", "executable": "bin/w.exe", "os": "windows"}]));
    assert!(codes(&def).is_empty());
    assert!(primary_step(&def, Os::Linux).is_none());
    assert!(launch_order(&def, Os::Linux).is_empty());
}

#[test]
fn the_primary_is_the_last_step_unless_one_is_marked() {
    let def = definition(json!([step("game", 9), step("db", 1), step("proxy", 1)]));
    let order: Vec<&str> = launch_order(&def, Os::Linux)
        .iter()
        .map(|s| s.key.as_str())
        .collect();
    assert_eq!(order, ["db", "proxy", "game"]);
    assert_eq!(primary_step(&def, Os::Linux).unwrap().key, "game");
    let commands = build_launch(&def, Os::Linux, &PlaceholderValues::default()).unwrap();
    assert_eq!(primary_index(&commands), Some(2));

    let marked = definition(json!([
        step("helper", 5),
        {"key": "game", "executable": "bin/game", "priority": 1, "primary": true},
    ]));
    assert_eq!(primary_step(&marked, Os::Linux).unwrap().key, "game");
    let commands = build_launch(&marked, Os::Linux, &PlaceholderValues::default()).unwrap();
    assert_eq!(primary_index(&commands), Some(0));

    let single = definition(json!([step("server", 0)]));
    let commands = build_launch(&single, Os::Linux, &PlaceholderValues::default()).unwrap();
    assert_eq!(primary_index(&commands), Some(0));
    assert_eq!(primary_index(&[]), None);
}

#[test]
fn an_overlay_moves_the_primary_flag_per_step_key() {
    let def = definition(json!([step("helper", 1), step("game", 2)]));
    let overlay: ProfileOverlay = serde_json::from_value(json!({
        "schema_version": SCHEMA_VERSION,
        "launch": [{"step": "helper", "primary": true}],
    }))
    .unwrap();
    let resolved = resolve(&def, None, &overlay).to_definition();
    assert_eq!(primary_step(&resolved, Os::Linux).unwrap().key, "helper");
    // The flag does not leak into a single-step definition's serialized form.
    let plain = serde_json::to_value(&def).unwrap();
    assert!(plain["launch"][0].get("primary").is_none());
}

#[test]
fn secondary_steps_are_numbered_in_start_order_around_the_primary() {
    let keys = |def: &Definition| -> Vec<(String, u8)> {
        secondary_steps(def, Os::Linux)
            .into_iter()
            .map(|(s, i)| (s.key.clone(), i))
            .collect()
    };
    let def = definition(json!([step("game", 9), step("db", 1), step("proxy", 1)]));
    assert_eq!(keys(&def), [("db".to_owned(), 1), ("proxy".to_owned(), 2)]);

    let marked = definition(json!([
        step("helper", 5),
        {"key": "game", "executable": "bin/game", "priority": 1, "primary": true},
        step("tail", 7),
    ]));
    assert_eq!(
        keys(&marked),
        [("helper".to_owned(), 1), ("tail".to_owned(), 2)]
    );
    assert!(keys(&definition(json!([step("server", 0)]))).is_empty());
}

#[test]
fn a_launch_needs_the_required_values_that_are_used() {
    let definition = |values: serde_json::Value, args: &[&str]| {
        let json = serde_json::json!({
            "schema_version": 1,
            "resources": [{
                "key": "ini", "kind": "config_file", "content": "ini", "path_linux": "s.ini",
                "items": [{ "key": "Join", "value": "{{gw.password}}" }]
            }],
            "launch": [{ "key": "run", "executable": "server", "args": args }],
            "values": values,
        });
        Definition::from_json(&json.to_string()).expect("parses")
    };
    let build = |definition: &Definition, values: &PlaceholderValues| {
        build_launch(definition, Os::Linux, values).map_err(|e| e.to_string())
    };
    let both = serde_json::json!({
        "admin_password": { "required": true }, "password": { "required": true }
    });
    let uses = definition(both.clone(), &["-admin", "{{gw.admin_password}}"]);
    let empty = PlaceholderValues::new()
        .with_password("")
        .with_admin_password("");
    let error =
        build(&uses, &empty.clone().with_password("b")).expect_err("an empty password is none");
    assert!(error.contains("admin_password"), "{error}");
    // The host does not write the file, but it knows the value the file needs.
    let error = build(&uses, &empty.clone().with_admin_password("a")).expect_err("no password");
    assert!(error.contains("`password`"), "{error}");
    let set = empty.clone().with_admin_password("a").with_password("b");
    assert!(build(&uses, &set).is_ok());

    // What no template uses is not needed, and without the mark an empty value is fine.
    let unused = definition(both, &[]);
    assert!(build(&unused, &empty.clone().with_password("b")).is_ok());
    let unmarked = definition(serde_json::json!({}), &["-admin", "{{gw.admin_password}}"]);
    assert!(build(&unmarked, &empty).is_ok());
}
