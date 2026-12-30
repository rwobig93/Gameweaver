//! Placeholder parsing, legacy conversion and per-format escaping.

#![allow(clippy::expect_used)]

use gw_gamedef::{
    Definition, Escape, Os, Placeholder, PlaceholderValues, PortRole, Program, RenderError,
    Template, TemplateError, build_launch, render_resource,
};
use proptest::prelude::*;

fn t(s: &str) -> Template {
    Template::parse(s).expect("template parses")
}

fn named(name: &str) -> PlaceholderValues {
    PlaceholderValues::new()
        .with_server_name(name)
        .with_port(PortRole::Game, 27015)
        .with_max_players(16)
}

#[test]
fn parses_placeholders_and_rejects_unknown_names() {
    let template = t("name={{gw.server_name}} port={{gw.game_port}}");
    assert_eq!(
        template.placeholders().collect::<Vec<_>>(),
        [Placeholder::ServerName, Placeholder::GamePort]
    );
    assert_eq!(
        Template::parse("{{gw.server_nam}}"),
        Err(TemplateError::UnknownPlaceholder("server_nam".into()))
    );
    assert_eq!(
        Template::parse("x {{gw.server_name"),
        Err(TemplateError::Unterminated(2))
    );
    assert!(t("{{ not a placeholder }}").is_literal());
    for p in Placeholder::ALL {
        assert_eq!(
            Template::parse(p.token())
                .expect("token parses")
                .placeholders()
                .next(),
            Some(p)
        );
    }
}

#[test]
fn converts_legacy_tokens() {
    let legacy =
        "-name %%%SERVER_NAME%%% -pw %%%PASSWORD_ADMIN%%% -port %%%GAME_PORT_PEER%%% 100%%% x %%%";
    let converted = Template::from_legacy(legacy).expect("converts");
    assert_eq!(
        converted.as_str(),
        "-name {{gw.server_name}} -pw {{gw.admin_password}} -port {{gw.peer_port}} 100%%% x %%%"
    );
    assert_eq!(
        Template::from_legacy("%%%NOT_A_THING%%%"),
        Err(TemplateError::UnknownLegacyToken("NOT_A_THING".into()))
    );
    assert_eq!(
        Template::from_legacy("%%%QUERY_PORT%%%")
            .expect("converts")
            .as_str(),
        "{{gw.query_port}}"
    );
}

#[test]
fn ini_rejects_a_newline_in_a_value() {
    let template = t("{{gw.server_name}}");
    let err = template
        .render(&named("good\n[Admin]\nPassword=x"), Escape::Ini)
        .unwrap_err();
    assert!(matches!(
        err,
        RenderError::ForbiddenValueChar {
            ch: '\n',
            placeholder: Placeholder::ServerName,
            ..
        }
    ));
    assert_eq!(
        template
            .render(&named("good name"), Escape::Ini)
            .expect("renders"),
        "good name"
    );
}

#[test]
fn ini_tuples_reject_delimiters_inside_values() {
    let template = t("(Name={{gw.server_name}},Admin=False)");
    assert!(
        template
            .render(&named("x,Admin=True"), Escape::Ini)
            .is_err()
    );
    assert_eq!(
        template
            .render(&named("plain"), Escape::Ini)
            .expect("renders"),
        "(Name=plain,Admin=False)"
    );
    let quoted = t("(Name=\"{{gw.server_name}}\",Admin=False)");
    assert_eq!(
        quoted
            .render(&named("a, b = c"), Escape::Ini)
            .expect("renders"),
        "(Name=\"a, b = c\",Admin=False)"
    );
    assert!(
        quoted
            .render(&named("a\",Admin=True,X=\""), Escape::Ini)
            .is_err()
    );
    // A backslash at the end would take the closing quote.
    assert!(quoted.render(&named("a\\"), Escape::Ini).is_err());
    let after_escape = t(r#"(Motd="a \"b {{gw.server_name}}",Admin=False)"#);
    assert!(after_escape.render(&named("x"), Escape::Ini).is_ok());
    for value in ["x\",Admin=True", "x\\"] {
        let rendered = after_escape.render(&named(value), Escape::Ini);
        assert!(rendered.is_err(), "{value}");
    }
}

#[test]
fn json_escapes_a_quote_and_keeps_structure() {
    let template = t(r#"{"name": "{{gw.server_name}}", "port": {{gw.game_port}}}"#);
    let hostile = r#"evil", "admin": true, "x": ""#;
    let rendered = template
        .render(&named(hostile), Escape::Json)
        .expect("renders");
    assert!(rendered.contains(r#"evil\", \"admin\""#));
    let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("still valid JSON");
    assert_eq!(parsed["name"], hostile);
    assert_eq!(parsed["port"], 27015);
    assert!(parsed.get("admin").is_none());
}

#[test]
fn json_rejects_text_outside_strings_and_dangling_escapes() {
    assert_eq!(
        t("{{gw.server_name}}").check(Escape::Json),
        Err(RenderError::UnquotedJsonPlaceholder(
            Placeholder::ServerName
        ))
    );
    assert_eq!(
        t(r#""\{{gw.server_name}}""#).check(Escape::Json),
        Err(RenderError::DanglingEscape(Placeholder::ServerName))
    );
    assert_eq!(
        t(r#""open {{gw.server_name}}"#).check(Escape::Json),
        Err(RenderError::UnterminatedString)
    );
    assert_eq!(t("{{gw.game_port}}").check(Escape::Json), Ok(()));
    assert_eq!(t(r#""a\\{{gw.server_name}}""#).check(Escape::Json), Ok(()));
}

#[test]
fn xml_escapes_entities() {
    let rendered = t("{{gw.server_name}}")
        .render(&named(r#"<a href="x">&'"#), Escape::Xml)
        .expect("renders");
    assert_eq!(rendered, "&lt;a href=&quot;x&quot;&gt;&amp;&apos;");
    assert!(
        t("{{gw.server_name}}")
            .render(&named("bell\u{7}"), Escape::Xml)
            .is_err()
    );
}

#[test]
fn missing_values_fail() {
    assert_eq!(
        t("{{gw.password}}").render(&PlaceholderValues::new(), Escape::Raw),
        Err(RenderError::MissingValue(Placeholder::Password))
    );
}

#[test]
fn secrets_are_masked_in_debug_output() {
    let values = PlaceholderValues::new()
        .with_password("hunter-two")
        .with_server_name("visible");
    let debug = format!("{values:?}");
    assert!(!debug.contains("hunter-two"));
    assert!(debug.contains("visible"));
}

fn launch_def(args: &str, interpreter: &str) -> Definition {
    Definition::from_json(&format!(
        r#"{{ "schema_version": 1, "launch": [{{ "key": "main", "os": "windows", {interpreter} "args": {args} }}] }}"#
    ))
    .expect("parses")
}

#[test]
fn an_arg_with_spaces_stays_one_element() {
    let def = launch_def(
        r#"["-name", "{{gw.server_name}}", "-port={{gw.game_port}}"]"#,
        r#""executable": "Server/game.exe","#,
    );
    let commands =
        build_launch(&def, Os::Windows, &named("My Great Server; rm -rf /")).expect("builds");
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].program,
        Program::InstallDir("Server/game.exe".into())
    );
    assert_eq!(
        commands[0].args,
        ["-name", "My Great Server; rm -rf /", "-port=27015"]
    );
    assert_eq!(
        build_launch(&def, Os::Linux, &named("x"))
            .expect("builds")
            .len(),
        0,
        "windows-only step"
    );
}

#[test]
fn a_value_cannot_become_an_option() {
    let def = launch_def(
        r#"["-name", "{{gw.server_name}}"]"#,
        r#""executable": "game.exe","#,
    );
    let err = build_launch(&def, Os::Windows, &named("-XX:OnError=calc")).unwrap_err();
    assert!(err.to_string().contains("starts an argument"), "{err}");
    let err = build_launch(&def, Os::Windows, &named("@argfile")).unwrap_err();
    assert!(err.to_string().contains("starts an argument"), "{err}");
    // An empty value before it does not hide the leading dash.
    let empty_first = t("{{gw.password}}{{gw.server_name}}");
    assert_eq!(
        empty_first.render(&named("-x").with_password(""), Escape::Arg),
        Err(RenderError::OptionInjection(Placeholder::ServerName))
    );
    // A literal prefix makes a leading dash harmless.
    let def = launch_def(
        r#"["-name={{gw.server_name}}"]"#,
        r#""executable": "game.exe","#,
    );
    let commands = build_launch(&def, Os::Windows, &named("-dash")).expect("builds");
    assert_eq!(commands[0].args, ["-name=-dash"]);
}

#[test]
fn batch_arguments_reject_cmd_metacharacters() {
    let def = launch_def(
        r#"["{{gw.server_name}}"]"#,
        r#""executable": "start.bat", "interpreter": "cmd","#,
    );
    for bad in ["a & calc", "100%", "a|b", "x\"y", "a^b"] {
        assert!(
            build_launch(&def, Os::Windows, &named(bad)).is_err(),
            "{bad}"
        );
    }
    let commands = build_launch(&def, Os::Windows, &named("plain name")).expect("builds");
    assert_eq!(commands[0].program, Program::InstallDir("start.bat".into()));
    assert_eq!(commands[0].args, ["plain name"]);
}

#[test]
fn interpreters_get_a_fixed_prefix() {
    let def = Definition::from_json(
        r#"{ "schema_version": 1, "launch": [
            { "key": "mc", "executable": "server.jar", "interpreter": "java",
              "interpreter_args": ["-Xmx2G"], "args": ["--nogui"], "priority": 5 },
            { "key": "pre", "os": "linux", "executable": "scripts/pre.sh", "interpreter": "bash", "args": ["{{gw.server_name}}"] }
        ]}"#,
    )
    .expect("parses");
    let commands = build_launch(&def, Os::Linux, &named("x y")).expect("builds");
    let keys: Vec<_> = commands.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, ["pre", "mc"], "priority order");
    assert_eq!(
        commands[0].args,
        ["--noprofile", "--norc", "--", "./scripts/pre.sh", "x y"]
    );
    assert_eq!(
        commands[1].args,
        ["-Xmx2G", "-jar", "./server.jar", "--nogui"]
    );
}

#[test]
fn launch_debug_output_hides_arguments() {
    let def = launch_def(
        r#"["-pw", "{{gw.password}}"]"#,
        r#""executable": "game.exe","#,
    );
    let values = named("x").with_password("hunter-two");
    let commands = build_launch(&def, Os::Windows, &values).expect("builds");
    assert!(!format!("{commands:?}").contains("hunter-two"));
}

#[test]
fn render_resource_uses_the_content_format() {
    let def = Definition::from_json(
        r#"{ "schema_version": 1, "resources": [{
            "key": "cfg", "kind": "config_file", "content": "json", "path_linux": "cfg.json",
            "items": [{ "path": "/name", "value": "\"{{gw.server_name}}\"" }]
        }]}"#,
    )
    .expect("parses");
    let items = render_resource(&def.resources[0], &named("a\"b")).expect("renders");
    assert_eq!(items[0].value, r#""a\"b""#);
}

proptest! {
    #[test]
    fn json_strings_round_trip_any_value(value in any::<String>()) {
        let rendered = t(r#"{"v": "{{gw.server_name}}"}"#).render(&named(&value), Escape::Json).expect("renders");
        let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("valid JSON");
        prop_assert_eq!(parsed["v"].as_str(), Some(value.as_str()));
        prop_assert_eq!(parsed.as_object().map(serde_json::Map::len), Some(1));
    }

    #[test]
    fn ini_and_raw_never_emit_a_line_break(value in any::<String>()) {
        for escape in [Escape::Ini, Escape::Raw] {
            if let Ok(out) = t("k={{gw.server_name}}").render(&named(&value), escape) {
                prop_assert!(!out.contains(['\n', '\r']));
            }
        }
    }

    #[test]
    fn xml_output_has_no_raw_markup(value in any::<String>()) {
        if let Ok(out) = t("{{gw.server_name}}").render(&named(&value), Escape::Xml) {
            prop_assert!(!out.contains(['<', '>', '"', '\'']));
            // Every ampersand starts an entity this escaper writes.
            let ok = out.match_indices('&').all(|(i, _)| {
                ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;", "&#10;", "&#13;", "&#9;"]
                    .iter()
                    .any(|e| out[i..].starts_with(e))
            });
            prop_assert!(ok);
        }
    }

    #[test]
    fn args_render_to_exactly_one_element_each(value in any::<String>()) {
        let def = launch_def(r#"["-a", "x{{gw.server_name}}", "{{gw.game_port}}"]"#, r#""executable": "game.exe","#);
        if let Ok(commands) = build_launch(&def, Os::Windows, &named(&value)) {
            prop_assert_eq!(commands[0].args.len(), 3);
            prop_assert_eq!(&commands[0].args[1], &format!("x{value}"));
        } else {
            prop_assert!(value.chars().any(|c| (c.is_control() && c != '\t')
                || gw_common::text::is_unicode_line_break(c)
                || gw_common::text::is_format_char(c)));
        }
    }
}
