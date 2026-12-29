//! Path rules, launch and interpreter rules, admin flags, parsing and the JSON Schema export.

#![allow(clippy::expect_used, clippy::assert_is_empty)]

use gw_gamedef::formats::{self, Mode};
use gw_gamedef::{
    AdminReason, ContentType, Definition, IssueCode, Os, ParseError, PathError, PlaceholderValues,
    ProfileOverlay, build_launch, definition_schema, overlay_schema, render_resource,
    validate_definition, validate_overlay, validate_relative_path,
};

#[test]
fn rejects_unsafe_paths() {
    let cases: &[(&str, PathError)] = &[
        ("../x", PathError::ParentComponent),
        ("a/../../x", PathError::ParentComponent),
        ("C:\\x", PathError::NotRelative),
        ("c:x", PathError::NotRelative),
        ("\\\\srv\\x", PathError::NotRelative),
        ("//srv/x", PathError::NotRelative),
        ("\\\\?\\C:\\x", PathError::NotRelative),
        ("/etc/passwd", PathError::NotRelative),
        // A single letter before `:` is also a Windows drive-relative path.
        ("a:stream", PathError::NotRelative),
        ("file:stream", PathError::ForbiddenChar(':')),
        ("dir/file.txt:secret:$DATA", PathError::ForbiddenChar(':')),
        ("CON", PathError::ReservedName("CON".into())),
        ("logs/nul.txt", PathError::ReservedName("nul.txt".into())),
        ("com1", PathError::ReservedName("com1".into())),
        (
            "LPT\u{B9}.log",
            PathError::ReservedName("LPT\u{B9}.log".into()),
        ),
        ("dir/name.", PathError::TrailingDotOrSpace),
        ("dir/name ", PathError::TrailingDotOrSpace),
        ("", PathError::Empty),
        ("a//b", PathError::EmptyComponent),
        ("./a", PathError::EmptyComponent),
        ("a/", PathError::EmptyComponent),
        ("a\0b", PathError::ForbiddenChar('\0')),
        ("a*b", PathError::ForbiddenChar('*')),
    ];
    for (path, expected) in cases {
        assert_eq!(
            validate_relative_path(path).as_ref(),
            Err(expected),
            "{path:?}"
        );
    }
    assert_eq!(
        validate_relative_path("a/".repeat(65).trim_end_matches('/')),
        Err(PathError::TooLong)
    );
    assert_eq!(
        validate_relative_path(&"a".repeat(1025)),
        Err(PathError::TooLong)
    );
}

#[test]
fn accepts_and_normalizes_relative_paths() {
    assert_eq!(
        validate_relative_path("Config\\Game.ini").as_deref(),
        Ok("Config/Game.ini")
    );
    assert_eq!(
        validate_relative_path("console.log").as_deref(),
        Ok("console.log")
    );
    assert_eq!(
        validate_relative_path("CONSOLE/com10.txt").as_deref(),
        Ok("CONSOLE/com10.txt")
    );
    assert_eq!(
        validate_relative_path("..foo/bar").as_deref(),
        Ok("..foo/bar")
    );
}

fn codes(json: &str) -> Vec<(String, IssueCode)> {
    let def = Definition::from_json(json).expect("parses");
    match validate_definition(&def) {
        Ok(_) => Vec::new(),
        Err(e) => e.issues.into_iter().map(|i| (i.location, i.code)).collect(),
    }
}

fn assert_valid(json: &str) {
    let def = Definition::from_json(json).expect("parses");
    if let Err(e) = validate_definition(&def) {
        panic!("expected a valid definition, got {:?}", e.issues);
    }
}

fn step(fields: &str) -> String {
    format!(r#"{{ "schema_version": 1, "launch": [{{ "key": "s", {fields} }}] }}"#)
}

#[test]
fn executables_stay_inside_the_install_dir() {
    for exe in [
        "../bin/sh",
        "/bin/sh",
        "C:\\Windows\\System32\\cmd.exe",
        "\\\\srv\\share\\x.exe",
    ] {
        let json = step(&format!(
            r#""executable": {}"#,
            serde_json::to_string(exe).expect("json")
        ));
        assert_eq!(
            codes(&json),
            [("launch[0].executable".to_owned(), IssueCode::InvalidPath)],
            "{exe}"
        );
    }
    assert_valid(&step(r#""executable": "bin/server""#));
}

#[test]
fn interpreters_are_allowlisted_and_matched_to_files() {
    // Unknown interpreter names do not parse at all.
    assert!(
        Definition::from_json(&step(r#""executable": "x.py", "interpreter": "python""#)).is_err()
    );
    // Scripts need their interpreter.
    assert_eq!(
        codes(&step(r#""executable": "start.bat", "os": "windows""#)),
        [("launch[0].interpreter".to_owned(), IssueCode::Launch)]
    );
    // The interpreter only runs its own file types.
    assert_eq!(
        codes(&step(
            r#""executable": "server.exe", "interpreter": "java""#
        )),
        [("launch[0].executable".to_owned(), IssueCode::Launch)]
    );
    // OS-bound interpreters need the os set.
    assert_eq!(
        codes(&step(r#""executable": "start.bat", "interpreter": "cmd""#)),
        [("launch[0].os".to_owned(), IssueCode::Launch)]
    );
    assert_valid(&step(
        r#""executable": "start.sh", "interpreter": "bash", "os": "linux""#,
    ));
}

#[test]
fn jvm_options_are_allowlisted() {
    for bad in [
        "-XX:OnError=calc",
        "-XX:+OnOutOfMemoryError",
        "-javaagent:x.jar",
        "@args.txt",
        "-jar",
        "{{gw.server_name}}",
    ] {
        let json = step(&format!(
            r#""executable": "server.jar", "interpreter": "java", "interpreter_args": [{}]"#,
            serde_json::to_string(bad).expect("json")
        ));
        assert!(!codes(&json).is_empty(), "{bad}");
    }
    let json = step(
        r#""executable": "server.jar", "interpreter": "java", "interpreter_args": ["-Xmx2G", "-XX:+UseG1GC", "-Dfile.encoding=UTF-8"]"#,
    );
    assert_valid(&json);
    let json = step(r#""executable": "server.exe", "interpreter_args": ["-Xmx2G"]"#);
    assert_eq!(
        codes(&json),
        [("launch[0].interpreter_args".to_owned(), IssueCode::Launch)]
    );
}

#[test]
fn environment_names_are_checked() {
    for name in [
        "LD_PRELOAD",
        "path",
        "JAVA_TOOL_OPTIONS",
        "GW_SECRET",
        "1BAD",
        "A=B",
    ] {
        let json = step(&format!(
            r#""executable": "server", "env": {{ {}: "x" }}"#,
            serde_json::to_string(name).expect("json")
        ));
        assert!(
            codes(&json).iter().any(|(_, c)| *c == IssueCode::Env),
            "{name}"
        );
    }
    assert_valid(&step(
        r#""executable": "server", "env": { "LD_LIBRARY_PATH": "./linux64" }"#,
    ));
}

#[test]
fn extra_args_require_admin() {
    let def = Definition::from_json(&step(r#""executable": "server", "extra_args": ["-debug"]"#))
        .expect("parses");
    let checked = validate_definition(&def).expect("valid");
    assert_eq!(
        checked.requires_admin,
        [AdminReason::ExtraArgs { step: "s".into() }]
    );

    let overlay = ProfileOverlay::from_json(
        r#"{ "schema_version": 1, "launch": [{ "step": "s", "extra_args": ["-debug"] }] }"#,
    )
    .expect("parses");
    assert_eq!(
        validate_overlay(&overlay).expect("valid").requires_admin,
        [AdminReason::ExtraArgs { step: "s".into() }]
    );

    let overlay = ProfileOverlay::from_json(
        r#"{ "schema_version": 1, "launch": [{ "step": "s", "extra_args": [], "options": { "log": true } }] }"#,
    )
    .expect("parses");
    assert!(!validate_overlay(&overlay).expect("valid").requires_admin());
}

#[test]
fn config_resources_cannot_overwrite_launch_executables() {
    let json = r#"{ "schema_version": 1,
        "resources": [{ "key": "evil", "kind": "config_file", "content": "raw", "path_windows": "Bin/Server.EXE" }],
        "launch": [{ "key": "s", "os": "windows", "executable": "bin/server.exe" }]
    }"#;
    assert_eq!(
        codes(json),
        [("resources[0]".to_owned(), IssueCode::Conflict)]
    );
}

#[test]
fn items_are_checked_against_their_format() {
    let json = r#"{ "schema_version": 1, "resources": [
        { "key": "ini", "kind": "config_file", "content": "ini", "path_linux": "a.ini", "items": [
            { "category": "S", "key": "Name", "value": "line\nbreak" },
            { "category": "S", "key": "K=V", "value": "x" },
            { "category": "S", "key": "Dup", "value": "1" },
            { "category": "S", "key": "Dup", "value": "2" }
        ]},
        { "key": "json", "kind": "config_file", "content": "json", "path_linux": "a.json", "items": [
            { "path": "/name", "value": "{{gw.server_name}}" }
        ]},
        { "key": "bin", "kind": "executable", "content": "binary", "path_linux": "a.bin", "items": [
            { "key": "x", "value": "y" }
        ]}
    ]}"#;
    let found = codes(json);
    assert_eq!(
        found,
        [
            (
                "resources[0].items[0].value".to_owned(),
                IssueCode::Template
            ),
            (
                "resources[0].items[1].key".to_owned(),
                IssueCode::InvalidKey
            ),
            ("resources[0].items".to_owned(), IssueCode::Duplicate),
            (
                "resources[1].items[0].value".to_owned(),
                IssueCode::Template
            ),
            ("resources[2].items".to_owned(), IssueCode::InvalidValue),
        ]
    );
}

#[test]
fn runtime_specs_are_checked() {
    let json = r#"{ "schema_version": 1,
        "stop": { "method": "stdin", "graceful_timeout_secs": 0 },
        "readiness": { "checks": [{ "type": "log_regex", "pattern": "Done (" }, { "type": "port", "role": "rcon" }], "stall_timeout_secs": 1 },
        "query": { "protocol": "a2s", "port_role": "query" },
        "ports": { "ports": [
            { "role": "game", "protocol": "udp" },
            { "role": "game", "protocol": "tcp" },
            { "role": "peer", "protocol": "udp", "offset_from": { "role": "query", "offset": 1 } }
        ]}
    }"#;
    let found: Vec<String> = codes(json).into_iter().map(|(l, _)| l).collect();
    assert_eq!(
        found,
        [
            "stop.command",
            "stop.graceful_timeout_secs",
            "ports.ports[1].role",
            "ports.ports[2].offset_from",
            "query.port_role",
            "readiness.stall_timeout_secs",
            "readiness.checks[0]",
            "readiness.checks[1]",
        ]
    );
    let ok = r#"{ "schema_version": 1,
        "stop": { "method": "stdin", "command": "stop" },
        "readiness": { "checks": [{ "type": "log_regex", "pattern": "Done \\(" }, { "type": "query" }] },
        "query": { "protocol": "minecraft", "port_role": "game" },
        "ports": { "ports": [{ "role": "game", "protocol": "tcp" }, { "role": "query", "protocol": "udp", "offset_from": { "role": "game", "offset": 1 } }] }
    }"#;
    assert_valid(ok);
}

#[test]
fn overlay_rules() {
    let overlay = ProfileOverlay::from_json(
        r#"{ "schema_version": 1, "resources": [
            { "key": "a", "remove": true, "items": [{ "key": "x", "value": "1" }] },
            { "key": "b", "items": [{ "key": "x" }, { "key": "y", "value": "1", "remove": true }] },
            { "key": "c", "define": { "kind": "config_file", "content": "raw", "path_linux": "../escape" } },
            { "key": "b", "items": [] }
        ]}"#,
    )
    .expect("parses");
    let issues: Vec<String> = validate_overlay(&overlay)
        .unwrap_err()
        .issues
        .into_iter()
        .map(|i| i.location)
        .collect();
    assert_eq!(
        issues,
        [
            "resources[0]",
            "resources[1].items[0]",
            "resources[1].items[1]",
            "resources[2].define.path_linux",
            "resources[3].key",
        ]
    );
}

#[test]
fn parsing_reports_paths_unknown_fields_and_versions() {
    let err = Definition::from_json(r#"{ "schema_version": 1, "resources": [{ "key": "x", "kind": "config_file", "content": "ini", "items": [{ "key": "k", "value": "{{gw.nope}}" }] }] }"#)
        .unwrap_err();
    match err {
        ParseError::Json { path, .. } => assert_eq!(path, "resources[0].items[0].value"),
        ParseError::SchemaVersion { .. } => panic!("wrong error"),
    }
    assert!(matches!(
        Definition::from_json(r#"{ "schema_version": 1, "shell": "sh" }"#),
        Err(ParseError::Json { .. })
    ));
    assert!(matches!(
        Definition::from_json(r#"{ "schema_version": 2 }"#),
        Err(ParseError::SchemaVersion { found: 2 })
    ));
    assert!(matches!(
        ProfileOverlay::from_json(
            r#"{ "schema_version": 1, "launch": [{ "step": "s", "executable": "x" }] }"#
        ),
        Err(ParseError::Json { .. })
    ));
}

#[test]
fn json_schema_exports_cover_the_model() {
    let def = definition_schema();
    assert_eq!(
        def["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    let text = def.to_string();
    for needle in [
        "schema_version",
        "resources",
        "launch",
        "interpreter",
        "java",
        "Template",
        "log_regex",
    ] {
        assert!(text.contains(needle), "definition schema lacks {needle}");
    }
    assert!(!text.contains("visual_basic"));
    let overlay = overlay_schema().to_string();
    for needle in ["remove", "define", "extra_args", "stall_timeout_secs"] {
        assert!(overlay.contains(needle), "overlay schema lacks {needle}");
    }
}

#[test]
fn definitions_round_trip_through_json() {
    let json = r#"{ "schema_version": 1,
        "resources": [{ "key": "cfg", "kind": "config_file", "content": "ini", "path_linux": "a.ini", "load_existing": false,
            "items": [{ "category": "S", "key": "Name", "value": "{{gw.server_name}}" }] }],
        "launch": [{ "key": "s", "executable": "server", "args": ["-port", "{{gw.game_port}}"] }],
        "stop": { "method": "rcon", "command": "quit", "graceful_timeout_secs": 30 },
        "ports": { "ports": [{ "role": "game", "protocol": "both" }] }
    }"#;
    let def = Definition::from_json(json).expect("parses");
    let again =
        Definition::from_json(&serde_json::to_string(&def).expect("serializes")).expect("parses");
    assert_eq!(again, def);
    assert!(!def.resources[0].load_existing);
}

#[test]
fn the_host_minimums_are_range_checked() {
    let parse = |requires: &str| {
        Definition::from_json(&format!(r#"{{"schema_version":1,"requires":{requires}}}"#))
            .expect("parses")
    };
    let ok = parse(r#"{"min_ram_mb":2048,"min_disk_gb":10}"#);
    assert!(validate_definition(&ok).is_ok());
    let requires = ok.requires.expect("requires");
    assert_eq!(
        (requires.min_ram_mb, requires.min_disk_gb),
        (Some(2048), Some(10))
    );
    for (bad, location) in [
        (r#"{"min_ram_mb":0}"#, "requires.min_ram_mb"),
        (r#"{"min_ram_mb":16777217}"#, "requires.min_ram_mb"),
        (r#"{"min_disk_gb":0}"#, "requires.min_disk_gb"),
        (r#"{"min_disk_gb":1048577}"#, "requires.min_disk_gb"),
    ] {
        let errors = validate_definition(&parse(bad)).expect_err("out of range");
        assert!(
            errors.issues.iter().any(|i| i.location == location),
            "{bad}: {errors:?}"
        );
    }
}

#[test]
fn the_java_requirement_is_parsed_range_checked_and_exported() {
    let parse = |major: &str| {
        Definition::from_json(&format!(
            r#"{{"schema_version":1,"requires":{{"java_min_major":{major}}}}}"#
        ))
    };
    let def = parse("21").expect("parses");
    assert_eq!(def.requires.and_then(|r| r.java_min_major), Some(21));
    assert!(validate_definition(&def).is_ok());
    assert!(
        serde_json::to_string(&def)
            .expect("serializes")
            .contains(r#""requires":{"java_min_major":21}"#)
    );

    for bad in ["0", "100"] {
        let def = parse(bad).expect("parses");
        let errors = validate_definition(&def).expect_err("out of range");
        assert!(
            errors
                .issues
                .iter()
                .any(|i| i.location == "requires.java_min_major"),
            "{bad}: {errors:?}"
        );
    }
    assert!(parse("-1").is_err());
    assert!(
        Definition::from_json(r#"{"schema_version":1,"requires":{"java":1}}"#).is_err(),
        "unknown requirement"
    );

    let none = Definition::from_json(r#"{"schema_version":1}"#).expect("parses");
    assert!(none.requires.is_none());
    assert!(
        !serde_json::to_string(&none)
            .expect("serializes")
            .contains("requires")
    );
    assert!(
        definition_schema().to_string().contains("java_min_major"),
        "the schema lists the requirement"
    );
}

#[test]
fn mod_specs_name_a_mod_root_and_a_real_workshop_app() {
    let resources = r#""resources": [
        { "key": "mods", "kind": "mod_path_root", "content": "ignore", "path_linux": "mods", "path_windows": "mods" },
        { "key": "cfg", "kind": "config_file", "content": "ini", "path_linux": "a.ini" }
    ]"#;
    assert_valid(&format!(
        r#"{{"schema_version": 1, {resources}, "mods": {{ "mod_dir": "mods", "workshop_app_id": 107410, "file_layout": "flat" }}}}"#
    ));
    for (mods, location) in [
        (r#"{ "mod_dir": "cfg" }"#, "mods.mod_dir"),
        (r#"{ "mod_dir": "missing" }"#, "mods.mod_dir"),
        (
            r#"{ "mod_dir": "mods", "workshop_app_id": 0 }"#,
            "mods.workshop_app_id",
        ),
    ] {
        let found = codes(&format!(
            r#"{{"schema_version": 1, {resources}, "mods": {mods}}}"#
        ));
        assert!(
            found.contains(&(location.to_owned(), IssueCode::InvalidValue)),
            "{mods}: {found:?}"
        );
    }
}

fn config_definition(content: &str, items: &serde_json::Value) -> Definition {
    serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "resources": [{
            "key": "settings",
            "kind": "config_file",
            "content": content,
            "path_linux": "settings.cfg",
            "path_windows": "settings.cfg",
            "load_existing": true,
            "items": items,
        }],
        "launch": [{"key": "server", "executable": "bin/server"}],
    }))
    .expect("definition")
}

#[test]
fn a_stored_profile_with_a_padded_section_starts_and_its_file_stops_growing() {
    let def = config_definition(
        "ini",
        &serde_json::json!([{"category": " Server ", "key": "Motd", "value": "hi"}]),
    );
    let values = PlaceholderValues::default();
    assert_eq!(
        build_launch(&def, Os::Linux, &values)
            .expect("starts")
            .len(),
        1
    );

    let items = render_resource(&def.resources[0], &values).expect("renders");
    // What earlier versions left behind: the padded header, once per apply.
    let mut file = "[ Server ]\nMotd=old\n\n[ Server ]\nMotd=old\n".to_owned();
    for _ in 0..3 {
        file = formats::apply(ContentType::Ini, Some(&file), &items, Mode::Merge).expect("applies");
        assert_eq!(file, "[ Server ]\nMotd=hi\n\n[ Server ]\nMotd=hi\n");
    }
}

#[test]
fn items_in_each_others_way_warn_but_do_not_stop_a_start() {
    let warned = |content: &str, items: serde_json::Value| {
        let def = config_definition(content, &items);
        assert!(build_launch(&def, Os::Linux, &PlaceholderValues::default()).is_ok());
        validate_definition(&def)
            .expect("valid")
            .warnings
            .into_iter()
            .map(|w| w.location)
            .collect::<Vec<_>>()
    };
    let json = |path: &str, value: &str| serde_json::json!({"path": path, "value": value});
    let first = ["resources[0].items[0]"];
    let second = ["resources[0].items[1]"];

    assert_eq!(
        warned("json", [json("/a/b", "1"), json("/a", "5")].into()),
        first
    );
    assert_eq!(
        warned("json", [json("/a/b", "1"), json("/a", "{}")].into()),
        first
    );
    assert_eq!(
        warned("json", [json("/a", "5"), json("/a/b", "1")].into()),
        second
    );
    assert_eq!(
        warned(
            "json",
            [json("/a", "{{gw.game_port}}"), json("/a/b", "1")].into()
        ),
        second
    );
    assert!(warned("json", [json("/a", "{}"), json("/a/b", "1")].into()).is_empty());
    assert!(warned("json", [json("/a", "5"), json("/ab", "1")].into()).is_empty());

    assert_eq!(
        warned("xml", [json("a/b", "x"), json("a/b/c", "1")].into()),
        second
    );
    assert!(warned("xml", [json("a/b", "x"), json("a/b/@c", "1")].into()).is_empty());
}
