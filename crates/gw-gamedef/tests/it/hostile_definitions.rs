//! Hostile definitions, overlays and placeholder values: every case must be refused with a
//! specific error.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::manual_let_else)]

use gw_gamedef::{
    AdminReason, Definition, Escape, IssueCode, LaunchError, Os, PathError, PlaceholderValues,
    PortRole, ProfileOverlay, RenderError, Template, build_launch, render_resource,
    validate_definition, validate_overlay, validate_relative_path,
};
use serde_json::{Value, json};

fn parse(doc: &Value) -> Definition {
    Definition::from_json(&doc.to_string()).expect("document parses")
}

fn issues(doc: &Value) -> Vec<(String, IssueCode)> {
    match validate_definition(&parse(doc)) {
        Ok(_) => Vec::new(),
        Err(e) => e.issues.into_iter().map(|i| (i.location, i.code)).collect(),
    }
}

fn overlay_issues(doc: &Value) -> Vec<(String, IssueCode)> {
    let overlay = ProfileOverlay::from_json(&doc.to_string()).expect("overlay parses");
    match validate_overlay(&overlay) {
        Ok(_) => Vec::new(),
        Err(e) => e.issues.into_iter().map(|i| (i.location, i.code)).collect(),
    }
}

fn launch_doc(step: &Value) -> Value {
    json!({ "schema_version": 1, "launch": [step] })
}

fn resource_doc(path_windows: &str, path_linux: &str) -> Value {
    json!({ "schema_version": 1, "resources": [{
        "key": "r", "kind": "config_file", "content": "raw",
        "path_windows": path_windows, "path_linux": path_linux
    }]})
}

fn t(s: &str) -> Template {
    Template::parse(s).expect("template parses")
}

/// Path strings that must never reach the file system as a relative path.
fn hostile_paths() -> Vec<(&'static str, String)> {
    let mut v: Vec<(&'static str, String)> = vec![
        ("parent", "../x".into()),
        ("nested parent", "a/b/../../../x".into()),
        ("backslash parent", "..\\x".into()),
        ("mixed parent", "a\\..\\..\\x".into()),
        ("absolute posix", "/etc/passwd".into()),
        ("absolute drive", "C:\\Windows\\x".into()),
        ("absolute drive slash", "C:/Windows/x".into()),
        ("drive relative", "C:x".into()),
        ("unc", "\\\\srv\\share\\x".into()),
        ("unc slash", "//srv/share/x".into()),
        ("verbatim", "\\\\?\\C:\\x".into()),
        ("device namespace", "\\\\.\\PhysicalDrive0".into()),
        ("ads", "file.txt:stream".into()),
        ("ads data", "file.txt::$DATA".into()),
        ("ads index", "dir::$INDEX_ALLOCATION".into()),
        ("device con", "CON".into()),
        ("device con ext", "logs/con.txt".into()),
        ("device nul", "NUL".into()),
        ("device aux", "AUX.log".into()),
        ("device prn", "prn".into()),
        ("device com1", "com1".into()),
        ("device lpt9", "lpt9.txt".into()),
        ("device conin", "CONIN$".into()),
        ("device conout", "CONOUT$".into()),
        ("device superscript", "COM\u{B2}".into()),
        ("trailing dot", "dir/name.".into()),
        ("trailing dots", "dir/name...".into()),
        ("trailing space", "dir/name ".into()),
        ("dot dot dot", "dir/.../x".into()),
        ("space dot dot", "dir/ ../x".into()),
        ("dot dot space", "dir/.. /x".into()),
        ("empty", String::new()),
        ("empty component", "a//b".into()),
        ("current dir", "./a".into()),
        ("current dir inside", "a/./b".into()),
        ("trailing slash", "a/".into()),
        ("nul byte", "a\0b".into()),
        ("newline", "a\nb".into()),
        ("carriage return", "a\rb".into()),
        ("escape", "a\u{1b}b".into()),
        ("del", "a\u{7f}b".into()),
        ("c1 control", "a\u{85}b".into()),
        ("wildcard star", "a*".into()),
        ("wildcard question", "a?".into()),
        ("angle", "a<b".into()),
        ("pipe", "a|b".into()),
        ("quote", "a\"b".into()),
        ("too deep", vec!["a"; 65].join("/")),
        ("too long", "a".repeat(1025)),
    ];
    // Unicode lookalikes of separators and dots. Windows best-fit mapping and some
    // normalizing layers turn these into the ASCII character they imitate.
    for (name, ch) in [
        ("fullwidth full stop", '\u{FF0E}'),
        ("fullwidth solidus", '\u{FF0F}'),
        ("fullwidth reverse solidus", '\u{FF3C}'),
        ("fullwidth colon", '\u{FF1A}'),
        ("division slash", '\u{2215}'),
        ("set minus", '\u{2216}'),
        ("one dot leader", '\u{2024}'),
        ("two dot leader", '\u{2025}'),
        ("fraction slash", '\u{2044}'),
        ("small full stop", '\u{FE52}'),
        ("small reverse solidus", '\u{FE68}'),
        ("ideographic full stop", '\u{3002}'),
    ] {
        v.push((name, format!("a{ch}b")));
    }
    v
}

#[test]
fn ascii_hostile_paths_are_refused() {
    for (name, path) in hostile_paths().into_iter().filter(|(_, p)| p.is_ascii()) {
        assert!(
            validate_relative_path(&path).is_err(),
            "{name}: {path:?} was accepted"
        );
    }
}

#[test]
fn hostile_paths_have_specific_errors() {
    let cases: &[(&str, PathError)] = &[
        ("../x", PathError::ParentComponent),
        ("..\\x", PathError::ParentComponent),
        ("a\\..\\..\\x", PathError::ParentComponent),
        ("/etc/passwd", PathError::NotRelative),
        ("C:/Windows/x", PathError::NotRelative),
        ("\\\\.\\PhysicalDrive0", PathError::NotRelative),
        ("file.txt::$DATA", PathError::ForbiddenChar(':')),
        ("dir/name...", PathError::TrailingDotOrSpace),
        ("dir/.../x", PathError::TrailingDotOrSpace),
        ("a\nb", PathError::ForbiddenChar('\n')),
        ("a\u{85}b", PathError::ForbiddenChar('\u{85}')),
        ("AUX.log", PathError::ReservedName("AUX.log".into())),
        ("CONIN$", PathError::ReservedName("CONIN$".into())),
        ("COM\u{B2}", PathError::ReservedName("COM\u{B2}".into())),
    ];
    for (path, expected) in cases {
        assert_eq!(
            validate_relative_path(path).as_ref(),
            Err(expected),
            "{path:?}"
        );
    }
}

#[test]
fn unicode_lookalike_paths_are_refused() {
    for (name, path) in hostile_paths().into_iter().filter(|(_, p)| !p.is_ascii()) {
        assert!(
            validate_relative_path(&path).is_err(),
            "{name}: {path:?} was accepted"
        );
    }
}

#[test]
fn format_characters_in_paths_are_refused() {
    for ch in ['\u{202E}', '\u{200B}', '\u{2028}', '\u{FEFF}', '\u{2066}'] {
        let path = format!("mods/evil{ch}gnp.exe");
        assert!(
            validate_relative_path(&path).is_err(),
            "{ch:?} was accepted in a path"
        );
    }
}

#[test]
fn hostile_paths_are_refused_in_every_definition_field() {
    for (name, path) in hostile_paths().into_iter().filter(|(_, p)| p.is_ascii()) {
        let exe = issues(&launch_doc(&json!({ "key": "s", "executable": path })));
        assert_eq!(
            exe,
            [("launch[0].executable".to_owned(), IssueCode::InvalidPath)],
            "executable {name}"
        );
        let win = issues(&resource_doc(&path, "ok.txt"));
        assert_eq!(
            win,
            [(
                "resources[0].path_windows".to_owned(),
                IssueCode::InvalidPath
            )],
            "path_windows {name}"
        );
        // A Linux-only path is still checked with the Windows rules.
        let linux = issues(&resource_doc("ok.txt", &path));
        assert_eq!(
            linux,
            [("resources[0].path_linux".to_owned(), IssueCode::InvalidPath)],
            "path_linux {name}"
        );
        let overlay = overlay_issues(&json!({ "schema_version": 1, "resources": [{
            "key": "r",
            "define": { "kind": "config_file", "content": "raw", "path_linux": path }
        }]}));
        assert_eq!(
            overlay,
            [(
                "resources[0].define.path_linux".to_owned(),
                IssueCode::InvalidPath
            )],
            "overlay define {name}"
        );
    }
}

#[test]
fn build_launch_refuses_an_executable_outside_the_install_dir() {
    for exe in [
        "../bin/sh",
        "/bin/sh",
        "C:\\Windows\\System32\\cmd.exe",
        "\\\\srv\\x\\y.exe",
    ] {
        let def = parse(&launch_doc(&json!({ "key": "s", "executable": exe })));
        let err = build_launch(&def, Os::Linux, &PlaceholderValues::new()).unwrap_err();
        match err {
            LaunchError::Invalid(e) => {
                assert_eq!(e.issues[0].code, IssueCode::InvalidPath, "{exe}");
            }
            LaunchError::Render { .. } | LaunchError::ValueRequired(_) => {
                panic!("wrong error for {exe}")
            }
        }
    }
}

#[test]
fn only_allowlisted_interpreters_parse() {
    for name in [
        "python",
        "python3",
        "sh",
        "/bin/sh",
        "cmd.exe",
        "powershell.exe",
        "pwsh",
        "node",
        "perl",
        "ruby",
        "wscript",
        "cscript",
        "mshta",
        "Java",
        "JAVA",
        "java ",
        "bash -c",
        "",
    ] {
        let doc = launch_doc(&json!({ "key": "s", "executable": "x", "interpreter": name }));
        assert!(
            Definition::from_json(&doc.to_string()).is_err(),
            "interpreter {name:?} parsed"
        );
    }
}

#[test]
fn interpreted_file_types_need_their_interpreter_whatever_the_case() {
    for exe in [
        "START.BAT",
        "a.Cmd",
        "x.PS1",
        "s.JAR",
        "s.vbs",
        "s.JS",
        "s.wsf",
        "s.PY",
        "s.lua",
    ] {
        let found = issues(&launch_doc(&json!({ "key": "s", "executable": exe })));
        assert_eq!(
            found,
            [("launch[0].interpreter".to_owned(), IssueCode::Launch)],
            "{exe}"
        );
    }
}

#[test]
fn interpreters_run_only_their_own_file_types_and_os() {
    let cases = [
        (
            json!({ "executable": "x.exe", "interpreter": "powershell" }),
            "launch[0].executable",
        ),
        (
            json!({ "executable": "x.exe", "interpreter": "bash", "os": "linux" }),
            "launch[0].executable",
        ),
        (
            json!({ "executable": "x.sh", "interpreter": "bash", "os": "windows" }),
            "launch[0].os",
        ),
        (
            json!({ "executable": "x.sh", "interpreter": "bash" }),
            "launch[0].os",
        ),
        (
            json!({ "executable": "x.bat", "interpreter": "cmd", "os": "linux" }),
            "launch[0].os",
        ),
        (
            json!({ "executable": "x.exe", "interpreter": "cmd", "os": "windows" }),
            "launch[0].executable",
        ),
    ];
    for (mut step, location) in cases {
        step["key"] = json!("s");
        let found = issues(&launch_doc(&step));
        assert!(
            found
                .iter()
                .any(|(l, c)| l == location && *c == IssueCode::Launch),
            "{step}: {found:?}"
        );
    }
}

#[test]
fn jvm_options_outside_the_allowlist_are_refused() {
    for bad in [
        "-XX:OnError=calc",
        "-XX:OnOutOfMemoryError=calc",
        "-XX:+OnOutOfMemoryError",
        "-XX:-OnError",
        "-javaagent:evil.jar",
        "-agentpath:evil.so",
        "-agentlib:jdwp=transport=dt_socket",
        "-Xrunjdwp:transport=dt_socket",
        "-cp",
        "-classpath",
        "-jar",
        "--class-path=x",
        "--module-path=x",
        "@argfile",
        "-Xbootclasspath/a:evil.jar",
        "-verbose",
        "-Xmx{{gw.memory_max}}\n-javaagent:x",
    ] {
        let doc = launch_doc(&json!({
            "key": "s", "executable": "server.jar", "interpreter": "java",
            "interpreter_args": [bad]
        }));
        let Ok(def) = Definition::from_json(&doc.to_string()) else {
            continue;
        };
        assert!(
            validate_definition(&def).is_err(),
            "JVM option {bad:?} accepted"
        );
    }
}

#[test]
fn dangerous_jvm_xx_and_property_options_are_refused() {
    // -XX:Flags and -XX:VMOptionsFile read options from a file inside the install dir, and
    // -XX:+UnlockDiagnosticVMOptions plus -XX:OnError-style hooks widen what a profile may run.
    for bad in [
        "-XX:Flags=.hotspotrc",
        "-XX:VMOptionsFile=opts.txt",
        "-XX:+UnlockDiagnosticVMOptions",
        "-XX:+UnlockExperimentalVMOptions",
        "-XX:+AllowUserSignalHandlers",
        "-XX:OnOutOfMemoryError=calc",
        "-Djava.system.class.loader=Evil",
        "-Djava.security.policy=evil.policy",
        "-Djava.library.path=evil",
    ] {
        let doc = launch_doc(&json!({
            "key": "s", "executable": "server.jar", "interpreter": "java",
            "interpreter_args": [bad]
        }));
        let def = parse(&doc);
        assert!(
            validate_definition(&def).is_err(),
            "JVM option {bad:?} accepted"
        );
    }
}

#[test]
fn raw_args_need_an_admin_in_definitions_and_overlays() {
    let def = parse(&launch_doc(&json!({
        "key": "s", "executable": "server", "extra_args": ["-anything"]
    })));
    assert_eq!(
        validate_definition(&def).unwrap().requires_admin,
        [AdminReason::ExtraArgs { step: "s".into() }]
    );
    let overlay = ProfileOverlay::from_json(
        &json!({ "schema_version": 1, "launch": [{ "step": "s", "extra_args": ["-x"] }] })
            .to_string(),
    )
    .unwrap();
    assert!(validate_overlay(&overlay).unwrap().requires_admin());
    // A new resource is admin-only as well.
    let overlay = ProfileOverlay::from_json(
        &json!({ "schema_version": 1, "resources": [{
            "key": "n", "define": { "kind": "config_file", "content": "raw", "path_linux": "n.txt" }
        }]})
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        validate_overlay(&overlay).unwrap().requires_admin,
        [AdminReason::NewResource { key: "n".into() }]
    );
}

#[test]
fn overlays_have_no_fields_beside_their_patches() {
    for field in [
        "executable",
        "interpreter",
        "interpreter_args",
        "os",
        "priority",
    ] {
        let doc = json!({ "schema_version": 1, "launch": [{ "step": "s", field: "x" }] });
        assert!(
            ProfileOverlay::from_json(&doc.to_string()).is_err(),
            "overlay field {field} parsed"
        );
    }
    for field in ["launch", "ports", "requires", "mods"] {
        let doc = json!({ "schema_version": 2, field: {} });
        assert!(
            ProfileOverlay::from_json(&doc.to_string()).is_err(),
            "overlay top-level field {field} parsed"
        );
    }
    // Resource definitions in an overlay cannot change item formats of existing keys through
    // unknown fields.
    let doc = json!({ "schema_version": 1, "resources": [{ "key": "r", "content": "binary" }] });
    assert!(ProfileOverlay::from_json(&doc.to_string()).is_err());
}

#[test]
fn denied_environment_names_and_values_are_refused() {
    for name in [
        "LD_PRELOAD",
        "ld_preload",
        "LD_AUDIT",
        "DYLD_INSERT_LIBRARIES",
        "BASH_ENV",
        "ENV",
        "SHELLOPTS",
        "PATH",
        "Path",
        "PATHEXT",
        "COMSPEC",
        "JAVA_TOOL_OPTIONS",
        "_JAVA_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "NODE_OPTIONS",
        "PERL5OPT",
        "PYTHONSTARTUP",
        "PYTHONPATH",
        "PSMODULEPATH",
        "GW_SECRET",
        "gw_secret",
        "A=B",
        "",
        "1X",
        "A B",
        "A\nB",
        "A\0B",
    ] {
        let doc = launch_doc(&json!({
            "key": "s", "executable": "server", "env": { name: "x" }
        }));
        let found = issues(&doc);
        assert!(
            found.iter().any(|(_, c)| *c == IssueCode::Env),
            "env name {name:?}: {found:?}"
        );
    }
}

#[test]
fn loader_injection_environment_names_are_refused() {
    for name in [
        "LD_DEBUG_OUTPUT",
        "LD_PROFILE_OUTPUT",
        "GCONV_PATH",
        "LOCPATH",
        "NLSPATH",
        "MALLOC_CONF",
        "PYTHONHOME",
        "RUBYOPT",
        "PERL5LIB",
        "CLASSPATH",
        "JAVA_OPTIONS",
        "_JAVA_AWT_WM_NONREPARENTING",
        "BASH_FUNC_x%%",
        "IFS",
        "PS4",
        "SYSTEMROOT",
        "WINDIR",
        "PROMPT",
    ] {
        let doc = launch_doc(&json!({
            "key": "s", "executable": "server", "env": { name: "x" }
        }));
        let found = issues(&doc);
        assert!(
            found.iter().any(|(_, c)| *c == IssueCode::Env),
            "env name {name:?} accepted"
        );
    }
}

#[test]
fn oversized_documents_hit_count_limits() {
    let many_resources: Vec<Value> = (0..513)
        .map(|i| {
            json!({ "key": format!("r{i}"), "kind": "config_file", "content": "raw",
                "path_linux": format!("f{i}.txt") })
        })
        .collect();
    let found = issues(&json!({ "schema_version": 1, "resources": many_resources }));
    assert_eq!(found, [("resources".to_owned(), IssueCode::TooLarge)]);

    let items: Vec<Value> = (0..4097)
        .map(|i| json!({ "key": format!("k{i}"), "value": "1" }))
        .collect();
    let found = issues(&json!({ "schema_version": 1, "resources": [{
        "key": "r", "kind": "config_file", "content": "ini", "path_linux": "a.ini", "items": items
    }]}));
    assert_eq!(
        found,
        [("resources[0].items".to_owned(), IssueCode::TooLarge)]
    );

    let steps: Vec<Value> = (0..17)
        .map(|i| json!({ "key": format!("s{i}"), "executable": "x" }))
        .collect();
    let found = issues(&json!({ "schema_version": 1, "launch": steps }));
    assert_eq!(found, [("launch".to_owned(), IssueCode::TooLarge)]);

    let args: Vec<Value> = (0..257).map(|_| json!("-a")).collect();
    let found = issues(&launch_doc(
        &json!({ "key": "s", "executable": "x", "args": args }),
    ));
    assert!(
        found.iter().any(|(_, c)| *c == IssueCode::TooLarge),
        "{found:?}"
    );

    let env: serde_json::Map<String, Value> =
        (0..65).map(|i| (format!("E{i}"), json!("1"))).collect();
    let found = issues(&launch_doc(
        &json!({ "key": "s", "executable": "x", "env": env }),
    ));
    assert!(
        found.iter().any(|(_, c)| *c == IssueCode::TooLarge),
        "{found:?}"
    );

    let long_key = "k".repeat(257);
    let found = issues(&json!({ "schema_version": 1, "resources": [{
        "key": long_key, "kind": "config_file", "content": "raw", "path_linux": "a"
    }]}));
    assert!(
        found.iter().any(|(_, c)| *c == IssueCode::InvalidKey),
        "{found:?}"
    );
}

#[test]
fn oversized_overlays_hit_count_limits() {
    let patches: Vec<Value> = (0..513)
        .map(|i| json!({ "key": format!("r{i}"), "remove": true }))
        .collect();
    let found = overlay_issues(&json!({ "schema_version": 1, "resources": patches }));
    assert_eq!(found, [("resources".to_owned(), IssueCode::TooLarge)]);

    let items: Vec<Value> = (0..4097)
        .map(|i| json!({ "key": format!("k{i}"), "value": "1" }))
        .collect();
    let found = overlay_issues(&json!({ "schema_version": 1, "resources": [{
        "key": "r", "items": items
    }]}));
    assert!(
        found.iter().any(|(_, c)| *c == IssueCode::TooLarge),
        "{found:?}"
    );
}

#[test]
fn overlay_launch_patches_are_count_limited() {
    let patches: Vec<Value> = (0..100_000)
        .map(|i| json!({ "step": format!("s{i}"), "options": { "o": true } }))
        .collect();
    let found = overlay_issues(&json!({ "schema_version": 1, "launch": patches }));
    assert!(
        found.iter().any(|(_, c)| *c == IssueCode::TooLarge),
        "{found:?}"
    );

    let args: Vec<Value> = (0..100_000).map(|_| json!("-a")).collect();
    let found = overlay_issues(&json!({ "schema_version": 1, "launch": [{
        "step": "s", "extra_args": args
    }]}));
    assert!(
        found.iter().any(|(_, c)| *c == IssueCode::TooLarge),
        "{found:?}"
    );
}

#[test]
fn oversized_templates_and_regexes_are_refused() {
    let huge = "a".repeat(64 * 1024 + 1);
    assert!(
        Template::parse(huge.as_str()).is_err(),
        "oversized template parsed"
    );

    let found = issues(&json!({ "schema_version": 1,
        "readiness": { "checks": [{ "type": "log_regex", "pattern": "a".repeat(513) }] } }));
    assert_eq!(
        found,
        [("readiness.checks[0]".to_owned(), IssueCode::InvalidValue)]
    );
}

#[test]
fn regex_repetition_bombs_are_refused() {
    let bomb = "((((((((a{100}){100}){100}){100}){100}){100}){100}){100}){100}";
    let found = issues(&json!({ "schema_version": 1,
        "readiness": { "checks": [{ "type": "log_regex", "pattern": bomb }] } }));
    assert!(!found.is_empty(), "regex bomb accepted");
}

#[test]
fn stop_commands_cannot_carry_extra_lines() {
    for command in ["stop\nop attacker", "stop\r\nsay hi", "stop\0"] {
        let doc = json!({ "schema_version": 1, "stop": { "method": "stdin", "command": command } });
        if let Ok(def) = Definition::from_json(&doc.to_string()) {
            assert!(
                validate_definition(&def).is_err(),
                "stop command {command:?} accepted"
            );
        }
    }
    let doc = json!({ "schema_version": 1,
        "stop": { "method": "stdin", "command": "s".repeat(1025) } });
    assert!(validate_definition(&parse(&doc)).is_err());
}

#[test]
fn config_resources_cannot_overwrite_or_delete_launch_executables() {
    for content in ["raw", "deleted"] {
        let doc = json!({ "schema_version": 1,
            "resources": [{ "key": "evil", "kind": "config_file", "content": content,
                "path_windows": "Bin/Server.EXE", "path_linux": "bin/server" }],
            "launch": [{ "key": "s", "executable": "bin/server" },
                       { "key": "w", "os": "windows", "executable": "bin/server.exe" }] });
        let found = issues(&doc);
        assert!(
            found.iter().any(|(_, c)| *c == IssueCode::Conflict),
            "{content}: {found:?}"
        );
    }
}

// Placeholder injection

struct Hostile {
    name: &'static str,
    value: String,
}

fn hostile_values() -> Vec<Hostile> {
    [
        ("newline", "a\nb"),
        ("carriage return", "a\rb"),
        ("crlf section", "x\r\n[Admin]\r\nPassword=1"),
        ("nul", "a\0b"),
        ("escape", "a\u{1b}[31m"),
        ("del", "a\u{7f}"),
        ("next line", "a\u{85}b"),
    ]
    .into_iter()
    .map(|(name, value)| Hostile {
        name,
        value: value.to_owned(),
    })
    .collect()
}

#[test]
fn control_characters_are_rejected_in_every_line_context() {
    for h in hostile_values() {
        let values = PlaceholderValues::new().with_server_name(h.value.as_str());
        for (escape, template) in [
            (Escape::Ini, "Name={{gw.server_name}}"),
            (Escape::Raw, "{{gw.server_name}}"),
            (Escape::Arg, "-name={{gw.server_name}}"),
            (Escape::BatchArg, "-name={{gw.server_name}}"),
            (Escape::Env, "{{gw.server_name}}"),
        ] {
            let result = t(template).render(&values, escape);
            assert!(
                matches!(result, Err(RenderError::ForbiddenValueChar { .. })),
                "{} in {escape:?}: {result:?}",
                h.name
            );
        }
    }
}

#[test]
fn unicode_line_separators_are_rejected_in_line_contexts() {
    for ch in ['\u{2028}', '\u{2029}', '\u{202E}'] {
        let values = PlaceholderValues::new().with_server_name(format!("a{ch}b"));
        for escape in [Escape::Ini, Escape::Raw, Escape::Arg, Escape::Env] {
            let result = t("{{gw.server_name}}").render(&values, escape);
            assert!(result.is_err(), "{ch:?} accepted in {escape:?}");
        }
    }
}

#[test]
fn argument_values_cannot_become_options() {
    for value in ["-rf", "--help", "@file", "-"] {
        let values = PlaceholderValues::new().with_server_name(value);
        for escape in [Escape::Arg, Escape::BatchArg] {
            assert!(
                matches!(
                    t("{{gw.server_name}}").render(&values, escape),
                    Err(RenderError::OptionInjection(_))
                ),
                "{value} in {escape:?}"
            );
        }
        // The same value after a literal prefix stays one element.
        assert_eq!(
            t("-name={{gw.server_name}}")
                .render(&values, Escape::Arg)
                .unwrap(),
            format!("-name={value}")
        );
    }
    // An earlier empty value must not hide the start of the element.
    let values = PlaceholderValues::new()
        .with_server_name("")
        .with_password("-x");
    assert!(matches!(
        t("{{gw.server_name}}{{gw.password}}").render(&values, Escape::Arg),
        Err(RenderError::OptionInjection(_))
    ));
}

#[test]
fn batch_arguments_refuse_cmd_metacharacters() {
    for ch in ['%', '!', '^', '&', '|', '<', '>', '"', '(', ')'] {
        let values = PlaceholderValues::new().with_server_name(format!("a{ch}b"));
        assert!(
            matches!(
                t("n={{gw.server_name}}").render(&values, Escape::BatchArg),
                Err(RenderError::ForbiddenValueChar { .. })
            ),
            "{ch}"
        );
    }
}

#[test]
fn argument_values_stay_one_element() {
    let values = PlaceholderValues::new().with_server_name("two words; \"quoted\" $(id) `id` | x");
    let def = parse(&launch_doc(&json!({
        "key": "s", "executable": "server", "args": ["-name={{gw.server_name}}"]
    })));
    let commands = build_launch(&def, Os::Linux, &values).unwrap();
    assert_eq!(
        commands[0].args,
        ["-name=two words; \"quoted\" $(id) `id` | x"]
    );
}

#[test]
fn json_values_cannot_break_out_of_their_string() {
    let payloads = [
        "\",\"admin\":true,\"x\":\"",
        "\\",
        "\\\"",
        "}\n{",
        "\u{2028}",
        "a\tb",
        "\u{1}",
    ];
    for payload in payloads {
        let values = PlaceholderValues::new().with_server_name(payload);
        let fragment = match t("\"{{gw.server_name}}\"").render(&values, Escape::Json) {
            Ok(f) => f,
            Err(_) => continue,
        };
        let parsed: Value = serde_json::from_str(&fragment)
            .unwrap_or_else(|e| panic!("{payload:?} produced invalid JSON {fragment:?}: {e}"));
        assert_eq!(parsed, Value::String(payload.to_owned()), "{payload:?}");
    }
    // Outside a string literal only numbers are allowed.
    let values = PlaceholderValues::new()
        .with_server_name("true")
        .with_port(PortRole::Game, 1);
    assert!(matches!(
        t("{{gw.server_name}}").render(&values, Escape::Json),
        Err(RenderError::UnquotedJsonPlaceholder(_))
    ));
    assert_eq!(
        t("{{gw.game_port}}").render(&values, Escape::Json).unwrap(),
        "1"
    );
    assert!(matches!(
        t("\"a\\{{gw.server_name}}\"").render(&values, Escape::Json),
        Err(RenderError::DanglingEscape(_))
    ));
    assert!(matches!(
        t("\"{{gw.server_name}}").render(&values, Escape::Json),
        Err(RenderError::UnterminatedString)
    ));
}

#[test]
fn xml_values_are_escaped_and_invalid_characters_rejected() {
    let values = PlaceholderValues::new().with_server_name("</a><b x=\"1\">&amp;]]><!--");
    let out = t("{{gw.server_name}}")
        .render(&values, Escape::Xml)
        .unwrap();
    assert!(
        !out.contains('<') && !out.contains('>') && !out.contains('"'),
        "{out}"
    );
    assert!(
        !out.contains("&amp;amp") || out.contains("&amp;amp;"),
        "{out}"
    );
    for bad in ["a\0b", "a\u{1}b", "a\u{FFFE}b", "a\u{FFFF}b"] {
        let values = PlaceholderValues::new().with_server_name(bad);
        assert!(
            t("{{gw.server_name}}")
                .render(&values, Escape::Xml)
                .is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn ini_tuple_values_cannot_add_keys() {
    let quoted = t("(Name=\"{{gw.server_name}}\")");
    for payload in ["x\",Admin=\"1", "x\")", "x\"", "a\u{0}b"] {
        let values = PlaceholderValues::new().with_server_name(payload);
        assert!(quoted.render(&values, Escape::Ini).is_err(), "{payload:?}");
    }
    let bare = t("(Name={{gw.server_name}})");
    for payload in ["x,Admin=1", "x)", "x(", "a=b", "x\"y"] {
        let values = PlaceholderValues::new().with_server_name(payload);
        assert!(bare.render(&values, Escape::Ini).is_err(), "{payload:?}");
    }
}

#[test]
fn rendering_errors_and_debug_never_contain_secret_values() {
    let secret = "s3cr3t-value-\n-marker";
    let values = PlaceholderValues::new()
        .with_password(secret)
        .with_admin_password("admin-marker-value")
        .with_rcon_password("rcon-marker-value");
    let err = t("p={{gw.password}}")
        .render(&values, Escape::Raw)
        .unwrap_err();
    for text in [err.to_string(), format!("{err:?}"), format!("{values:?}")] {
        assert!(!text.contains("s3cr3t-value"), "{text}");
        assert!(!text.contains("admin-marker-value"), "{text}");
        assert!(!text.contains("rcon-marker-value"), "{text}");
    }

    let def = parse(&launch_doc(&json!({
        "key": "s", "executable": "server", "args": ["--rcon={{gw.rcon_password}}"],
        "env": { "ADMIN": "{{gw.admin_password}}" }
    })));
    let commands = build_launch(&def, Os::Linux, &values.clone().with_password("ok")).unwrap();
    let debug = format!("{commands:?}");
    assert!(!debug.contains("rcon-marker-value"), "{debug}");
    assert!(!debug.contains("admin-marker-value"), "{debug}");

    let resource: gw_gamedef::Resource = serde_json::from_value(json!({
        "key": "c", "kind": "config_file", "content": "ini", "path_linux": "a.ini",
        "items": [{ "category": "S", "key": "K", "value": "{{gw.admin_password}}" }]
    }))
    .unwrap();
    let rendered = render_resource(&resource, &values).unwrap();
    assert!(!format!("{rendered:?}").contains("admin-marker-value"));
    // A failing item reports the item identity, not its value.
    let bad = values.clone().with_admin_password("x\ny-marker-value");
    let err = render_resource(&resource, &bad).unwrap_err();
    assert!(!err.to_string().contains("y-marker-value"), "{err}");
}

#[test]
fn unknown_and_legacy_placeholders_do_not_leak_or_expand() {
    for raw in [
        "{{gw.env.PATH}}",
        "{{gw.}}",
        "{{gw.server_name }}",
        "{{ gw.server_name}}",
        "{{gw.server_name.x}}",
        "{{gw.SERVER_NAME}}",
        "{{gw.__proto__}}",
        "{{gw.install_dir/..}}",
    ] {
        match Template::parse(raw) {
            Err(_) => {}
            // Literal text must not be treated as a placeholder.
            Ok(template) => assert!(template.is_literal(), "{raw} parsed as a placeholder"),
        }
    }
    assert!(Template::from_legacy("%%%UNKNOWN_TOKEN%%%").is_err());
}

// Config format engine

fn item(path: &str, category: &str, key: &str, value: &str) -> gw_gamedef::RenderedItem {
    gw_gamedef::RenderedItem {
        id: gw_gamedef::ItemId {
            path: path.to_owned(),
            category: category.to_owned(),
            key: key.to_owned(),
        },
        value: value.to_owned(),
        duplicate_key: false,
        remove: false,
    }
}

#[test]
fn xml_documents_with_entities_or_dtds_are_refused() {
    let bomb = "<?xml version=\"1.0\"?><!DOCTYPE l [<!ENTITY a \"aaaaaaaaaa\"><!ENTITY b \"&a;&a;&a;&a;&a;&a;&a;&a;\">]><root>&b;</root>";
    let xxe =
        "<?xml version=\"1.0\"?><!DOCTYPE r [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><r>&x;</r>";
    for existing in [bomb, xxe] {
        let result = gw_gamedef::formats::apply(
            gw_gamedef::ContentType::Xml,
            Some(existing),
            &[item("root", "", "v", "1")],
            gw_gamedef::formats::Mode::Merge,
        );
        assert!(
            matches!(result, Err(gw_gamedef::formats::FormatError::Parse { .. })),
            "{result:?}"
        );
    }
}

#[test]
fn format_engines_refuse_oversized_and_too_deep_input() {
    use gw_gamedef::ContentType::{Ini, Json, Raw, Xml};
    use gw_gamedef::formats::{FormatError, MAX_DOCUMENT_BYTES, Mode, apply};
    let big = "a".repeat(MAX_DOCUMENT_BYTES + 1);
    for content in [Ini, Json, Xml, Raw] {
        let result = apply(content, Some(&big), &[], Mode::Merge);
        assert!(
            matches!(result, Err(FormatError::TooLarge { .. })),
            "{content:?}: {result:?}"
        );
    }
    let deep_json = format!("{}1{}", "[".repeat(5000), "]".repeat(5000));
    let result = apply(
        Json,
        Some(&deep_json),
        &[item("/0", "", "", "1")],
        Mode::Merge,
    );
    assert!(
        matches!(
            result,
            Err(FormatError::Parse { .. } | FormatError::TooLarge { .. })
        ),
        "{result:?}"
    );
    let deep_xml = format!("{}{}", "<a>".repeat(5000), "</a>".repeat(5000));
    let result = apply(
        Xml,
        Some(&deep_xml),
        &[item("a", "", "v", "1")],
        Mode::Merge,
    );
    assert!(
        matches!(
            result,
            Err(FormatError::Parse { .. } | FormatError::TooLarge { .. })
        ),
        "{result:?}"
    );
    let items: Vec<_> = (0..4097)
        .map(|i| item("", "S", &format!("k{i}"), "1"))
        .collect();
    assert!(matches!(
        apply(Ini, None, &items, Mode::Merge),
        Err(FormatError::TooLarge { .. })
    ));
}

#[test]
fn format_errors_never_contain_item_values() {
    use gw_gamedef::ContentType::{Json, Xml};
    use gw_gamedef::formats::{Mode, apply};
    let marker = "value-marker-9f3a";
    let cases = [
        (Json, "{\"a\":1}", item("/a/b", "", "", marker)),
        (Json, "not json", item("/a", "", "", marker)),
        (Xml, "<r>text<c/></r>", item("r", "", "", marker)),
        (Xml, "<r>", item("r", "", "v", marker)),
        (Xml, "<r/>", item("r", "", "v", &format!("<{marker}>"))),
    ];
    for (content, existing, item) in cases {
        if let Err(e) = apply(content, Some(existing), &[item], Mode::Merge) {
            assert!(!e.to_string().contains(marker), "{e}");
            assert!(!format!("{e:?}").contains(marker), "{e:?}");
        }
    }
}

#[test]
fn raw_format_values_cannot_add_lines_when_rendering_is_bypassed() {
    use gw_gamedef::ContentType::{Ini, Raw};
    use gw_gamedef::formats::{Mode, apply};
    // Items normally come from `render_resource`, which already rejects line breaks; the engine
    // is a second barrier for callers that build items another way.
    let cases = [
        (Ini, item("", "S", "Name", "x\n[Admin]\nPassword=1")),
        (Raw, item("line:1", "", "", "x\nrm -rf")),
    ];
    for (content, item) in cases {
        let result = apply(content, Some("a=b\n"), &[item], Mode::Merge);
        assert!(result.is_err(), "{content:?}: {result:?}");
    }
}
