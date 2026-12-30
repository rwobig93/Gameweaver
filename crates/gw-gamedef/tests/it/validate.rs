//! Path rules, launch and interpreter rules, admin flags, parsing and the JSON Schema export.

#![allow(clippy::expect_used, clippy::assert_is_empty)]

use gw_gamedef::formats::{self, Mode};
use gw_gamedef::{
    AdminKind, AdminReason, ContentType, Definition, IssueCode, Os, ParseError, PathError,
    PlaceholderValues, ProfileOverlay, build_launch, definition_schema, overlay_schema,
    render_resource, validate_definition, validate_overlay, validate_relative_path,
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

/// A `dotnet` step with further fields.
fn dotnet(rest: &str) -> String {
    step(&format!(
        r#""executable": "tModLoader.dll", "interpreter": "dotnet"{rest}"#
    ))
}

#[test]
fn dotnet_takes_version_choices_and_nothing_that_loads_code() {
    assert_valid(&dotnet(""));
    assert_valid(&dotnet(
        r#", "interpreter_args": ["--roll-forward", "LatestMinor", "--fx-version", "8.0.11"], "args": ["-server", "-config", "serverconfig.txt"]"#,
    ));
    for bad in [
        &["--additionalprobingpath", "mods"][..],
        &["--additional-deps", "x.deps.json"],
        &["--depsfile", "x.deps.json"],
        &["--runtimeconfig", "x.runtimeconfig.json"],
        &["--roll-forward-on-no-candidate-fx", "2"],
        &["--roll-forward"],
        &["--roll-forward", "--depsfile"],
        &["--roll-forward=Major"],
        &["--roll-forward", "{{gw.server_name}}"],
        &["--fx-version", "../8"],
        &["--fx-version", "8.0.1", "other.dll"],
        &["exec"],
        &["@response"],
        &["-Xmx2G"],
    ] {
        let args = serde_json::to_string(bad).expect("json");
        let json = dotnet(&format!(r#", "interpreter_args": {args}"#));
        assert!(
            codes(&json).iter().any(|(_, c)| *c == IssueCode::Launch),
            "{bad:?}"
        );
    }
    for json in [
        step(r#""executable": "server.exe", "interpreter": "dotnet""#),
        step(r#""executable": "server.dll""#),
        step(r#""executable": "../a.dll", "interpreter": "dotnet""#),
    ] {
        assert!(!codes(&json).is_empty(), "{json}");
    }
}

#[test]
fn dotnet_settings_that_load_code_are_refused() {
    let env = |interpreter: &str, name: &str| {
        let found = codes(&step(&format!(
            r#""executable": "{interpreter}, "env": {{ "{name}": "1" }}"#
        )));
        found.iter().any(|(_, c)| *c == IssueCode::Env)
    };
    let with_dotnet = r#"app.dll", "interpreter": "dotnet""#;
    // A program built for .NET reads the same settings when it runs by itself.
    for name in [
        "DOTNET_STARTUP_HOOKS",
        "DOTNET_ADDITIONAL_DEPS",
        "DOTNET_SHARED_STORE",
        "DOTNET_ROOT",
        "DOTNET_ROOT_X64",
        "DOTNET_GCName",
        "COMPlus_GCPath",
        "CORECLR_ENABLE_PROFILING",
        "CORECLR_PROFILER_PATH",
        "COR_PROFILER",
    ] {
        assert!(env(with_dotnet, name), "{name}");
        assert!(env(r#"server""#, name), "{name}");
    }
    for name in [
        "DOTNET_DiagnosticPorts",
        "DOTNET_BUNDLE_EXTRACT_BASE_DIR",
        "DOTNET_HOST_TRACEFILE",
        "COREHOST_TRACEFILE",
        "COMPlus_DbgMiniDumpName",
        "DOTNET_AnythingNew",
    ] {
        assert!(env(with_dotnet, name), "{name}");
        assert!(!env(r#"server""#, name), "{name}");
    }
    for name in ["DOTNET_gcServer", "DOTNET_TieredPGO", "TMODLOADER_X"] {
        assert!(!env(with_dotnet, name), "{name}");
    }
}

#[test]
fn a_resource_cannot_write_the_host_files_of_a_dotnet_program() {
    let json = |path: &str| {
        format!(
            r#"{{ "schema_version": 1,
                "resources": [{{ "key": "r", "kind": "config_file", "content": "json",
                                 "path_linux": "{path}" }}],
                "launch": [{{ "key": "s", "executable": "bin/App.Server.dll",
                              "interpreter": "dotnet" }}] }}"#
        )
    };
    for path in [
        "bin/App.Server.dll",
        "bin/App.Server.runtimeconfig.json",
        "bin/App.Server.runtimeconfig.dev.json",
        "bin/App.Server.deps.json",
    ] {
        assert_eq!(
            codes(&json(path)),
            [("resources[0]".to_owned(), IssueCode::Conflict)],
            "{path}"
        );
    }
    assert_valid(&json("bin/App.Server.json"));
    assert_valid(&json("App.Server.runtimeconfig.json"));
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
fn a_stop_signal_is_sigterm_or_sigint_and_not_for_a_console_command() {
    let stop = |stop: &str| format!(r#"{{ "schema_version": 1, "stop": {{ {stop} }} }}"#);
    for signal in ["sigterm", "sigint"] {
        assert_valid(&stop(&format!(
            r#""method": "signal", "signal": "{signal}""#
        )));
    }
    for signal in ["sigkill", "sigstop", "SIGINT", "2", ""] {
        let json = stop(&format!(r#""method": "signal", "signal": "{signal}""#));
        assert!(Definition::from_json(&json).is_err(), "{signal}");
    }
    let console = stop(r#""method": "stdin", "command": "stop", "signal": "sigint""#);
    let found: Vec<String> = codes(&console).into_iter().map(|(l, _)| l).collect();
    assert_eq!(found, ["stop.signal"]);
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
        ParseError::SchemaVersion { .. } | ParseError::OverlaySchemaVersion { .. } => {
            panic!("wrong error")
        }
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

fn overlay_result(json: &str) -> Result<gw_gamedef::Validated, Vec<IssueCode>> {
    let overlay = ProfileOverlay::from_json(json).expect("overlay parses");
    validate_overlay(&overlay).map_err(|e| e.issues.into_iter().map(|i| i.code).collect())
}

/// One overlay for each kind of patch that needs an admin. The match makes a new kind fail to
/// compile until it has a sample here.
fn admin_sample(kind: AdminKind) -> (u16, &'static str) {
    match kind {
        AdminKind::ExtraArgs => (1, r#""launch": [{ "step": "s", "extra_args": ["-x"] }]"#),
        AdminKind::NewResource => (
            1,
            r#""resources": [{ "key": "n", "define": { "kind": "config_file", "content": "raw", "path_linux": "n" } }]"#,
        ),
        AdminKind::ResourcePath => (2, r#""resources": [{ "key": "n", "path_linux": "n" }]"#),
        AdminKind::NewStep => (
            2,
            r#""launch": [{ "step": "s", "define": { "executable": "x" } }]"#,
        ),
        AdminKind::RemovedStep => (2, r#""launch": [{ "step": "s", "remove": true }]"#),
        AdminKind::Program => (
            2,
            r#""launch": [{ "step": "s", "program": { "executable": "x" } }]"#,
        ),
        AdminKind::Arguments => (2, r#""launch": [{ "step": "s", "args": [] }]"#),
        AdminKind::Environment => (2, r#""launch": [{ "step": "s", "env": { "A": null } }]"#),
        AdminKind::StepStop => (2, r#""launch": [{ "step": "s", "stop": {} }]"#),
        AdminKind::Stop => (2, r#""stop": { "method": "signal" }"#),
        AdminKind::Backup => (2, r#""backup": {}"#),
    }
}

#[test]
fn every_admin_patch_is_reported_and_marks_its_schema_version() {
    for kind in AdminKind::ALL {
        let (version, body) = admin_sample(kind);
        let json = format!(r#"{{ "schema_version": {version}, {body} }}"#);
        let kinds: Vec<_> = overlay_result(&json)
            .unwrap_or_else(|e| panic!("{kind:?}: {e:?}"))
            .requires_admin
            .iter()
            .map(gw_gamedef::AdminReason::kind)
            .collect();
        assert_eq!(kinds, [kind]);
        assert_eq!(kind.is_strict(), version == 2, "{kind:?}");
        if version == 2 {
            let older = format!(r#"{{ "schema_version": 1, {body} }}"#);
            assert_eq!(
                overlay_result(&older).expect_err("too old"),
                [IssueCode::SchemaVersion],
                "{kind:?}"
            );
        }
    }
}

#[test]
fn query_checks_and_timeouts_are_open_to_every_editor() {
    for body in [
        r#""query": { "protocol": "none", "port_role": "game" }"#,
        r#""readiness": { "checks": [{ "type": "log_regex", "pattern": "ready" }] }"#,
        r#""stop": { "graceful_timeout_secs": 60 }"#,
    ] {
        let json = format!(r#"{{ "schema_version": 2, {body} }}"#);
        assert!(
            !overlay_result(&json).expect("valid").requires_admin(),
            "{body}"
        );
    }
}

#[test]
fn hostile_process_patches_are_refused() {
    for (body, code) in [
        (
            r#""resources": [{ "key": "n", "path_linux": "../x" }]"#,
            IssueCode::InvalidPath,
        ),
        (
            r#""resources": [{ "key": "n", "path_windows": "C:/x" }]"#,
            IssueCode::InvalidPath,
        ),
        (
            r#""resources": [{ "key": "n", "remove": true, "path_linux": "x" }]"#,
            IssueCode::Conflict,
        ),
        (
            r#""launch": [{ "step": "s", "program": { "executable": "/bin/sh" } }]"#,
            IssueCode::InvalidPath,
        ),
        (
            r#""launch": [{ "step": "s", "program": { "executable": "run.sh", "interpreter": "java" } }]"#,
            IssueCode::Launch,
        ),
        (
            r#""launch": [{ "step": "s", "program": { "executable": "a.jar", "interpreter": "java", "interpreter_args": ["-javaagent:x"] } }]"#,
            IssueCode::Launch,
        ),
        (
            r#""launch": [{ "step": "s", "define": { "executable": "a/../../b" } }]"#,
            IssueCode::InvalidPath,
        ),
        (
            r#""launch": [{ "step": "s", "define": { "executable": "b" }, "args": ["x"] }]"#,
            IssueCode::Conflict,
        ),
        (
            r#""launch": [{ "step": "s", "remove": true, "options": { "log": true } }]"#,
            IssueCode::Conflict,
        ),
        (
            r#""launch": [{ "step": "s", "env": { "LD_PRELOAD": "x" } }]"#,
            IssueCode::Env,
        ),
        (
            r#""launch": [{ "step": "s", "env": { "GW_TOKEN": null } }]"#,
            IssueCode::Env,
        ),
        (r#""stop": { "command": "quit" }"#, IssueCode::InvalidValue),
        (r#""stop": { "method": "stdin" }"#, IssueCode::InvalidValue),
        (r#""stop": { "signal": "sigint" }"#, IssueCode::InvalidValue),
        (
            r#""stop": { "method": "stdin", "command": "quit", "signal": "sigint" }"#,
            IssueCode::InvalidValue,
        ),
        (
            r#""stop": { "method": "stdin", "command": "a\nb" }"#,
            IssueCode::InvalidValue,
        ),
        (
            r#""stop": { "graceful_timeout_secs": 0 }"#,
            IssueCode::InvalidValue,
        ),
        (
            r#""readiness": { "checks": [{ "type": "log_regex", "pattern": "(" }] }"#,
            IssueCode::InvalidValue,
        ),
        (
            r#""backup": { "exclude_globs": ["/etc"] }"#,
            IssueCode::InvalidValue,
        ),
    ] {
        let json = format!(r#"{{ "schema_version": 2, {body} }}"#);
        let codes = overlay_result(&json).expect_err(body);
        assert!(codes.contains(&code), "{body}: {codes:?}");
    }
}

#[test]
fn an_admin_patch_may_stay_but_not_change_or_vanish() {
    for kind in AdminKind::ALL {
        let (version, body) = admin_sample(kind);
        let stored =
            ProfileOverlay::from_json(&format!(r#"{{ "schema_version": {version}, {body} }}"#))
                .expect("parses");
        let mut edited = stored.clone();
        edited.readiness = Some(gw_gamedef::ReadinessPatch {
            stall_timeout_secs: Some(600),
            checks: None,
        });
        assert_eq!(edited.admin_changes(Some(&stored)), [], "{kind:?}");
        assert_eq!(edited.admin_changes(None).len(), 1, "{kind:?}");
        let gone = ProfileOverlay::default().admin_changes(Some(&stored));
        assert_eq!(!gone.is_empty(), kind.is_strict(), "{kind:?}");
    }
}

#[test]
fn an_archive_folder_is_a_plain_path_with_wildcard_parts() {
    let json = |linux: &str| {
        serde_json::json!({ "schema_version": 1, "archive_folder": { "linux": linux } }).to_string()
    };
    for good in ["*/Linux", "*", "factorio", "a/*/b"] {
        assert_valid(&json(good));
    }
    for bad in [
        "", "/", "*/", "../x", "*/../x", "a*", "**", "a\\b", "C:/x", "a//b",
    ] {
        assert_eq!(
            codes(&json(bad)),
            [("archive_folder.linux".to_owned(), IssueCode::InvalidPath)],
            "{bad}"
        );
    }
    // No layer can change it, and the host receives it.
    let definition = Definition::from_json(&json("*/Linux")).expect("parses");
    let overlay = ProfileOverlay::from_json(r#"{ "schema_version": 1 }"#).expect("parses");
    let resolved = gw_gamedef::resolve(&definition, None, &overlay).to_definition();
    assert_eq!(resolved, definition);
    let patch = r#"{ "schema_version": 1, "archive_folder": { "linux": "x" } }"#;
    assert!(ProfileOverlay::from_json(patch).is_err());
}

#[test]
fn a_profile_folder_stays_in_the_install_dir_and_owns_its_variables() {
    let doc = |linux: &str, step: serde_json::Value| {
        serde_json::json!({
            "schema_version": 1, "launch": [step],
            "profile_folder": { "linux": linux, "windows": "profile" }
        })
        .to_string()
    };
    let step =
        |env: serde_json::Value| serde_json::json!({ "key": "s", "executable": "s", "env": env });
    let plain = || step(serde_json::json!({ "MODE": "x" }));
    for good in ["profile", "data/user profile"] {
        assert_valid(&doc(good, plain()));
    }
    for bad in [
        "",
        ".",
        "../x",
        "/home/x",
        "~/x/..",
        "C:/Users/x",
        "a\\b",
        ".gameweaver",
        ".gameweaver/p",
    ] {
        assert_eq!(
            codes(&doc(bad, plain())),
            [("profile_folder.linux".to_owned(), IssueCode::InvalidPath)],
            "{bad}"
        );
    }
    // A step cannot point a part of the profile at another place.
    let conflict = |name: &str| {
        let found = codes(&doc(
            "profile",
            step(serde_json::json!({ name: "/somewhere" })),
        ));
        assert_eq!(
            found,
            [(format!("launch.s.env.{name}"), IssueCode::Conflict)]
        );
    };
    for name in ["HOME", "USERPROFILE", "LocalAppData", "TEMP"] {
        conflict(name);
    }
    let mut linux = step(serde_json::json!({ "APPDATA": "x" }));
    linux["os"] = serde_json::json!("linux");
    assert_valid(&doc("profile", linux));

    let definition = Definition::from_json(&doc("profile", plain())).expect("parses");
    let overlay = ProfileOverlay::from_json(r#"{ "schema_version": 1 }"#).expect("parses");
    let resolved = gw_gamedef::resolve(&definition, None, &overlay).to_definition();
    assert_eq!(resolved, definition);
    let patch = r#"{ "schema_version": 1, "profile_folder": { "linux": "x" } }"#;
    assert!(ProfileOverlay::from_json(patch).is_err());
}

#[test]
fn a_steam_branch_is_one_plain_word_and_stays_on_the_server() {
    let json = |branch: &str| {
        serde_json::json!({ "schema_version": 1, "steam_branch": { "linux": branch } }).to_string()
    };
    for good in ["evrima", "linux_test", "v1.4-beta", "public"] {
        assert_valid(&json(good));
    }
    let long = "b".repeat(65);
    for bad in [
        "",
        "a b",
        "a\nquit",
        "-betapassword",
        "a\"b",
        "a;b",
        "+quit",
        ".x",
        "\u{e9}",
        &long,
    ] {
        assert_eq!(
            codes(&json(bad)),
            [("steam_branch.linux".to_owned(), IssueCode::InvalidValue)],
            "{bad:?}"
        );
    }
    let definition = Definition::from_json(&json("evrima")).expect("parses");
    let overlay = ProfileOverlay::from_json(r#"{ "schema_version": 1 }"#).expect("parses");
    let resolved = gw_gamedef::resolve(&definition, None, &overlay);
    assert_eq!(resolved.steam_branch, definition.steam_branch);
    // A host of any version takes the definition: it never sees the branch in it.
    assert_eq!(resolved.to_definition().steam_branch, None);
    let patch = r#"{ "schema_version": 1, "steam_branch": { "linux": "x" } }"#;
    assert!(ProfileOverlay::from_json(patch).is_err());
}

#[test]
fn a_token_comes_with_a_help_text_and_an_official_page() {
    let check = |spec: serde_json::Value| {
        let json = serde_json::json!({
            "schema_version": 1, "resources": [], "launch": [],
            "values": { "game_token": spec },
        });
        validate_definition(&Definition::from_json(&json.to_string()).expect("parses"))
    };
    let page = |url: &str| serde_json::json!({ "help": "Create one per server", "url": url });
    assert!(check(page("https://dev.example.com/tokens?app=1#new")).is_ok());
    for bad in [
        "http://example.com/",
        "https://",
        "https://localhost/",
        "https://user@example.com/",
        "https://example.com:8443/",
        "https://example.com\\@evil.example/",
        "https://example.com/a b",
        "https://example.com/\"onclick",
        "javascript:alert(1)",
        "//example.com/",
        "https://exämple.com/",
    ] {
        assert!(check(page(bad)).is_err(), "{bad}");
    }
    assert!(check(serde_json::json!({ "required": true, "generate": true })).is_err());
    assert!(check(serde_json::json!({ "help": "line\nbreak" })).is_err());
    assert!(check(serde_json::json!({ "help": "x".repeat(501) })).is_err());
}

#[test]
fn values_name_what_a_user_sets_and_only_passwords_are_generated() {
    let json = |values: serde_json::Value| {
        serde_json::json!({ "schema_version": 1, "values": values }).to_string()
    };
    let needed = serde_json::json!({ "required": true });
    for name in [
        "password",
        "admin_password",
        "rcon_password",
        "max_players",
        "memory_min",
        "memory_max",
    ] {
        assert_valid(&json(serde_json::json!({ name: needed })));
    }
    assert_valid(&json(
        serde_json::json!({ "password": { "required": true, "generate": true } }),
    ));
    let found = |location: &str| [(location.to_owned(), IssueCode::InvalidValue)];
    for name in ["server_name", "game_port", "install_dir", "eula_accepted"] {
        assert_eq!(
            codes(&json(serde_json::json!({ name: needed }))),
            found(&format!("values.{name}"))
        );
    }
    assert_eq!(
        codes(&json(
            serde_json::json!({ "max_players": { "required": true, "generate": true } })
        )),
        found("values.max_players.generate")
    );
    assert_eq!(
        codes(&json(serde_json::json!({ "password": {} }))),
        found("values.password")
    );
    for bad in [
        serde_json::json!({ "token": needed }),
        serde_json::json!({ "password": { "value": "x" } }),
    ] {
        assert!(Definition::from_json(&json(bad)).is_err());
    }
    let patch = json(serde_json::json!({ "password": needed }));
    assert!(
        ProfileOverlay::from_json(&patch).is_err(),
        "no layer says it"
    );
}

#[test]
fn a_config_item_cannot_name_the_install_dir_which_only_the_host_knows() {
    let item = serde_json::json!([{ "path": "line:1", "value": "home={{gw.install_dir}}/data" }]);
    let definition = config_definition("raw", &item);
    // A profile that was stored before still starts, but nobody is left to find out alone.
    let known = validate_definition(&definition).expect("still valid");
    assert_eq!(known.warnings.len(), 1, "{:?}", known.warnings);
    assert!(known.warnings[0].message.contains("install_dir"));
    let refused = gw_gamedef::validate::unfilled_items(&definition);
    assert_eq!(refused[0].location, "resources[0].items[0].value");

    let overlay = ProfileOverlay::from_json(
        &serde_json::json!({ "schema_version": 1, "resources": [{ "key": "cfg", "items": [
            { "path": "line:1", "value": "a={{gw.game_port}}" },
            { "path": "line:2", "value": "{{gw.install_dir}}" }
        ] }] })
        .to_string(),
    )
    .expect("overlay");
    let refused = gw_gamedef::validate::unfilled_patches(&overlay);
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].location, "resources[0].items[1].value");
}
