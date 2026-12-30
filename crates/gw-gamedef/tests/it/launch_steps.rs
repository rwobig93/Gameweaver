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
fn a_step_before_the_first_start_is_no_part_of_the_server() {
    let first = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut json = serde_json::json!({
            "schema_version": 1,
            "launch": [
                { "key": "game", "executable": "bin/game", "args": ["-n={{gw.server_name}}"] },
                { "key": "create", "executable": "bin/game", "priority": 9,
                  "args": ["--create", "saves/world.zip", "-n={{gw.server_name}}"],
                  "first_start": { "creates": "saves/world.zip" } },
            ],
        });
        change(&mut json);
        gw_gamedef::Definition::from_json(&json.to_string()).unwrap()
    };
    let def = first(&|_| {});
    let os = gw_gamedef::Os::Linux;
    gw_gamedef::validate_definition(&def).unwrap();
    let values = gw_gamedef::PlaceholderValues::default().with_server_name("one");
    let commands = gw_gamedef::build_launch(&def, os, &values).unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(gw_gamedef::primary_step(&def, os).unwrap().key, "game");
    assert!(gw_gamedef::secondary_steps(&def, os).is_empty());
    let create = gw_gamedef::build_first_start(&def, os, &values)
        .unwrap()
        .unwrap();
    assert_eq!(create.args, ["--create", "saves/world.zip", "-n=one"]);
    assert_eq!(
        def.launch[1].first_start.as_ref().unwrap().timeout_secs,
        300
    );

    for (path, value) in [
        (
            "/launch/1/first_start/creates",
            serde_json::json!("../world.zip"),
        ),
        (
            "/launch/1/first_start/creates",
            serde_json::json!("/srv/world.zip"),
        ),
        (
            "/launch/1/first_start/creates",
            serde_json::json!(".gameweaver/world.zip"),
        ),
        (
            "/launch/1/first_start",
            serde_json::json!({ "creates": "a", "timeout_secs": 0 }),
        ),
        (
            "/launch/1/first_start",
            serde_json::json!({ "creates": "a", "timeout_secs": 1801 }),
        ),
        (
            "/backup",
            serde_json::json!({ "quiesce": { "before": ["save"], "wait_secs": 1, "steps": ["create"] } }),
        ),
    ] {
        let def = first(&|json| {
            if path == "/backup" {
                json["backup"] = value.clone();
            } else {
                *json.pointer_mut(path).unwrap() = value.clone();
            }
        });
        assert!(
            gw_gamedef::validate_definition(&def).is_err(),
            "{path} {value}"
        );
    }
    let marked = |field: &str, value: serde_json::Value| {
        first(&move |json| json["launch"][1][field] = value.clone())
    };
    for def in [
        marked("primary", true.into()),
        marked("stop", serde_json::json!({ "method": "signal" })),
        first(&|json| json["launch"][0]["first_start"] = serde_json::json!({ "creates": "b" })),
    ] {
        assert!(gw_gamedef::validate_definition(&def).is_err());
    }
}

#[test]
fn unless_names_files_of_one_folder() {
    let with = |unless: &Value| {
        definition(json!([{ "key": "create", "executable": "bin/game",
            "first_start": { "creates": "saves/world.zip", "unless": unless } }]))
    };
    let good = [
        "saves/*.zip",
        "saves/*",
        "saves/a b/world-?.zip",
        "Saves/one.zip",
        "saves/world.*",
    ];
    for unless in good {
        let def = with(&json!(unless));
        assert!(codes(&def).is_empty(), "{unless}");
        let first = def.launch[0].first_start.as_ref().unwrap();
        assert_eq!(
            serde_json::to_value(first).unwrap()["unless"].as_str(),
            Some(unless)
        );
    }
    for unless in [
        "",
        "*.zip",
        "/*.zip",
        "saves/",
        "saves\\*.zip",
        "saves/a\\*.zip",
        "/srv/*.zip",
        "C:/saves/*.zip",
        "../*.zip",
        "saves/../*.zip",
        "saves//*.zip",
        "sa*/*.zip",
        "*/world.zip",
        "**/*.zip",
        "saves/**",
        "saves/[a].zip\n",
        ".gameweaver/*.zip",
        ".GameWeaver/kept/*",
    ] {
        let def = with(&json!(unless));
        let errors = validate_definition(&def).unwrap_err();
        assert!(
            errors
                .issues
                .iter()
                .all(|i| i.location == "launch[0].first_start.unless"),
            "{unless:?}: {errors}"
        );
    }
    // A definition without it looks as before, and so does its hash.
    let plain = with(&Value::Null);
    let written = serde_json::to_value(&plain).unwrap();
    assert!(written["launch"][0]["first_start"].get("unless").is_none());
}

#[test]
fn only_an_admin_changes_the_step_before_the_first_start() {
    let with = |creates: &str| {
        let json = serde_json::json!({
            "schema_version": 1,
            "launch": [{ "key": "create", "executable": "bin/game",
                "first_start": { "creates": creates } }],
        });
        gw_gamedef::Definition::from_json(&json.to_string()).unwrap()
    };
    let (old, new) = (with("a.zip"), with("b.zip"));
    let overlay = gw_gamedef::overlay_between(&old, &new).overlay;
    assert_eq!(
        gw_gamedef::resolve(&old, None, &overlay).to_definition(),
        new
    );
    let reasons: Vec<String> = overlay
        .admin_patches()
        .iter()
        .map(|patch| patch.reason.to_string())
        .collect();
    assert_eq!(reasons, ["new launch step `create`"]);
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

/// Program and arguments of a step with `parts`, and the folder it starts in.
fn started(parts: &Value) -> (gw_gamedef::Program, Vec<String>, Option<String>) {
    let mut step = json!({ "key": "server" });
    step.as_object_mut()
        .unwrap()
        .extend(parts.as_object().unwrap().clone());
    let def = definition(json!([step]));
    let mut commands = build_launch(&def, Os::Linux, &PlaceholderValues::default()).unwrap();
    let command = commands.remove(0);
    (command.program, command.args, command.working_dir)
}

#[test]
fn a_step_starts_in_its_folder_and_an_interpreter_still_finds_the_file() {
    use gw_gamedef::Program;

    let (program, _, dir) = started(&json!({ "executable": "bin64/server" }));
    assert_eq!(program, Program::InstallDir("bin64/server".to_owned()));
    assert_eq!(dir, None);
    // The program itself is always named from the install dir.
    let (program, _, dir) = started(&json!({
        "executable": "bin64/server", "working_dir": "bin64\\lib"
    }));
    assert_eq!(program, Program::InstallDir("bin64/server".to_owned()));
    assert_eq!(dir.as_deref(), Some("bin64/lib"));

    for (executable, working_dir, script) in [
        ("bin/a/server.jar", "bin", "./a/server.jar"),
        ("bin/server.jar", "bin", "./server.jar"),
        ("server.jar", "bin/x64", "../../server.jar"),
        // A name that only begins the same is another folder.
        ("bin64/server.jar", "bin", "../bin64/server.jar"),
        ("a/server.jar", "a/b", "../../a/server.jar"),
    ] {
        let (_, args, dir) = started(&json!({
            "executable": executable, "working_dir": working_dir, "interpreter": "java"
        }));
        assert_eq!(args, ["-jar", script]);
        assert_eq!(dir.as_deref(), Some(working_dir));
    }
}

#[test]
fn a_working_folder_stays_inside_the_install_dir() {
    for dir in [
        "",
        ".",
        "..",
        "bin/../..",
        "/bin",
        "C:/bin",
        "//host/share",
        "bin\n",
        ".gameweaver",
        ".GameWeaver/tmp",
    ] {
        let step = json!([{ "key": "s", "executable": "bin/s", "working_dir": dir }]);
        assert_eq!(
            codes(&definition(step)),
            [IssueCode::InvalidPath],
            "{dir:?}"
        );
    }
}

#[test]
fn a_profile_changes_the_working_folder_with_the_program_only() {
    let base = definition(json!([
        { "key": "server", "executable": "bin/s", "working_dir": "bin" }
    ]));
    let folder = |program: Value| {
        let overlay =
            json!({ "schema_version": 2, "launch": [{ "step": "server", "program": program }] });
        let overlay = ProfileOverlay::from_json(&overlay.to_string()).unwrap();
        let checked = gw_gamedef::validate_overlay(&overlay).unwrap();
        assert!(checked.requires_admin());
        let resolved = resolve(&base, None, &overlay);
        resolved.launch[0].step.working_dir.clone()
    };
    let moved = json!({ "executable": "bin/s", "working_dir": "data" });
    assert_eq!(folder(moved).as_deref(), Some("data"));
    assert_eq!(folder(json!({ "executable": "bin/s" })), None);
    let alone =
        json!({ "schema_version": 2, "launch": [{ "step": "server", "working_dir": "x" }] });
    assert!(ProfileOverlay::from_json(&alone.to_string()).is_err());
}

/// A shard game: the caves are a helper of the surface.
fn shards(caves: &Value, stop: &Value, backup: &Value) -> Definition {
    let mut caves_step = json!({ "key": "caves", "executable": "bin/s", "priority": 1 });
    if !caves.is_null() {
        caves_step["stop"] = caves.clone();
    }
    let document = json!({
        "schema_version": 1,
        "launch": [caves_step, { "key": "surface", "executable": "bin/s", "priority": 2 }],
        "stop": stop, "backup": backup,
    });
    Definition::from_json(&document.to_string()).unwrap()
}

#[test]
fn a_step_and_a_server_have_their_own_stop_with_commands_before_it() {
    let own = json!({ "method": "stdin", "command": "c_shutdown()" });
    let server = json!({
        "method": "stdin", "command": "/stop", "before": ["/save"], "wait_secs": 5,
        "graceful_timeout_secs": 60,
    });
    let saves = json!({ "quiesce": { "before": ["c_save()"], "steps": ["caves", "surface"] } });
    let good = shards(&own, &server, &saves);
    assert!(validate_definition(&good).is_ok());
    let quiesce = good.backup.as_ref().unwrap().quiesce.as_ref().unwrap();
    assert_eq!(quiesce.steps_on(&good, Os::Linux), ["caves", "surface"]);

    let nothing = Value::Null;
    let plain = json!({});
    let with = |field: &str, value: Value| {
        let mut stop = server.clone();
        stop[field] = value;
        stop
    };
    let step = |stop: Value| shards(&stop, &plain, &plain);
    let bad = [
        (
            step(json!({ "method": "rcon", "command": "x" })),
            "launch[0].stop.method",
        ),
        (step(json!({ "method": "stdin" })), "launch[0].stop.command"),
        (
            step(json!({ "method": "stdin", "command": "a\nb" })),
            "launch[0].stop.command",
        ),
        (step(json!({ "before": ["x"] })), "launch[0].stop.before"),
        (
            step(json!({ "method": "stdin", "command": "x", "before": ["y"], "wait_secs": 200 })),
            "launch[0].stop.wait_secs",
        ),
        (
            shards(&nothing, &with("before", json!([])), &plain),
            "stop.wait_secs",
        ),
        (
            shards(
                &nothing,
                &with("before", json!(["a", "b", "c", "d", "e"])),
                &plain,
            ),
            "stop.before",
        ),
        (
            shards(&nothing, &with("before", json!(["a\nb"])), &plain),
            "stop.before[0]",
        ),
        (
            shards(&nothing, &with("before", json!([" "])), &plain),
            "stop.before[0]",
        ),
        (
            shards(&nothing, &with("wait_secs", json!(60)), &plain),
            "stop.wait_secs",
        ),
    ];
    for (definition, at) in bad {
        let errors = validate_definition(&definition).unwrap_err();
        assert!(
            errors.issues.iter().any(|i| i.location == at),
            "{at}: {errors}"
        );
    }
    for steps in [json!(["other"]), json!(["caves", "caves"])] {
        let quiesce = json!({ "quiesce": { "before": ["s"], "steps": steps } });
        assert!(validate_definition(&shards(&nothing, &plain, &quiesce)).is_err());
    }
    let rcon = json!({ "quiesce": { "before": ["s"], "via": "rcon", "steps": ["caves"] } });
    assert!(validate_definition(&shards(&nothing, &plain, &rcon)).is_err());

    // The primary step has the stop of the server.
    let mut primary = good.clone();
    primary.launch[0].primary = Some(true);
    let errors = validate_definition(&primary).unwrap_err();
    assert_eq!(errors.issues[0].location, "launch[0].stop");
}

#[test]
fn a_layer_replaces_the_stop_of_a_step_and_needs_an_admin() {
    let base = shards(&Value::Null, &json!({}), &json!({}));
    let overlay = |patch: Value| {
        let document = json!({ "schema_version": 2, "launch": [patch] });
        ProfileOverlay::from_json(&document.to_string()).unwrap()
    };
    let stop = json!({ "method": "stdin", "command": "c_shutdown()" });
    let own = overlay(json!({ "step": "caves", "stop": stop }));
    let checked = gw_gamedef::validate_overlay(&own).unwrap();
    assert!(checked.requires_admin());
    assert_eq!(own.required_version(), 2);
    let resolved = resolve(&base, None, &own);
    let command = resolved.launch[0]
        .step
        .stop
        .as_ref()
        .unwrap()
        .command
        .clone();
    assert_eq!(command.as_deref(), Some("c_shutdown()"));
    assert_eq!(
        resolved.launch[0].stop_provenance,
        gw_gamedef::Layer::ServerOverride
    );

    // The default stop takes it away again.
    let back = overlay(json!({ "step": "caves", "stop": {} }));
    let resolved = resolve(&base, Some(&own), &back);
    assert_eq!(resolved.launch[0].step.stop, None);

    let more = json!({ "schema_version": 2, "stop": { "before": ["save"] } });
    let more = ProfileOverlay::from_json(&more.to_string()).unwrap();
    assert!(
        gw_gamedef::validate_overlay(&more).is_err(),
        "it needs its method"
    );
}
