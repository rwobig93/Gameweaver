//! Values the user may choose: limits with a default and the variables of a definition.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use gw_gamedef::diff::overlay_between;
use gw_gamedef::placeholders::Template;
use gw_gamedef::resolve::WarningCode;
use gw_gamedef::variables::is_value;
use gw_gamedef::{
    Definition, Layer, Os, Placeholder, PlaceholderValues, ProfileOverlay, build_launch, resolve,
    validate_definition, validate_overlay,
};
use serde_json::{Value, json};

fn definition(change: impl FnOnce(&mut Value)) -> Definition {
    let mut json = json!({
        "schema_version": 1,
        "resources": [{
            "key": "settings", "kind": "config_file", "content": "json",
            "path_linux": "settings.json",
            "items": [{ "path": "/map", "value": "\"{{gw.var.map}}\"" }],
        }],
        "launch": [{
            "key": "run", "executable": "server",
            "args": ["{{gw.var.map}}?listen?MaxPlayers={{gw.max_players}}", "-name={{gw.var.session}}"],
        }],
        "values": { "max_players": { "default": 70 } },
        "variables": {
            "map": { "label": "Map", "default": "TheIsland", "choices": ["TheIsland", "Ragnarok"] },
            "session": { "default": "Home" },
        },
    });
    change(&mut json);
    Definition::from_json(&json.to_string()).expect("parses")
}

fn overlay(variables: &Value) -> ProfileOverlay {
    let json = json!({
        "schema_version": 2, "resources": [], "launch": [], "variables": variables,
    });
    ProfileOverlay::from_json(&json.to_string()).expect("parses")
}

fn args(definition: &Definition, values: &PlaceholderValues) -> Vec<String> {
    build_launch(definition, Os::Linux, values).expect("builds")[0]
        .args
        .clone()
}

#[test]
fn a_choice_becomes_plain_text_in_arguments_and_files() {
    let game = definition(|_| {});
    validate_definition(&game).expect("valid");
    let shared = overlay(&json!({ "map": "Ragnarok", "session": "Shared 1" }));
    let own = overlay(&json!({ "session": "Own_2" }));
    validate_overlay(&own).expect("valid");
    let resolved = resolve(&game, Some(&shared), &own);
    assert_eq!(resolved.warnings, Vec::new());
    assert_eq!(resolved.variables["map"].provenance, Layer::SharedProfile);
    assert_eq!(
        resolved.variables["session"].provenance,
        Layer::ServerOverride
    );
    let plain = resolved.to_definition();
    // What a host gets names no variable, so one that knows none takes it.
    let sent = serde_json::to_string(&plain).unwrap();
    assert!(!sent.contains("var"), "{sent}");
    validate_definition(&plain).expect("valid");
    assert_eq!(plain.resources[0].items[0].value.as_str(), "\"Ragnarok\"");
    assert_eq!(
        args(&plain, &PlaceholderValues::new()),
        ["Ragnarok?listen?MaxPlayers=70", "-name=Own_2"]
    );
    let eight = PlaceholderValues::new().with_max_players(8);
    let defaults = resolve(&game, None, &ProfileOverlay::default()).to_definition();
    assert_eq!(args(&defaults, &eight)[0], "TheIsland?listen?MaxPlayers=8");
}

#[test]
fn a_value_that_is_not_offered_changes_nothing() {
    let game = definition(|_| {});
    let resolved = resolve(
        &game,
        None,
        &overlay(&json!({ "map": "Moon", "mode": "x" })),
    );
    let codes: Vec<_> = resolved.warnings.iter().map(|w| w.code).collect();
    assert_eq!(
        codes,
        [WarningCode::ValueNotOffered, WarningCode::UnknownVariable]
    );
    assert_eq!(resolved.variables["map"].value, "TheIsland");
}

#[test]
fn a_value_has_no_meaning_of_its_own_anywhere() {
    for good in ["TheIsland", "7", "a b", "v1.2_x-y", &"x".repeat(64)] {
        assert!(is_value(good), "{good}");
    }
    let hostile = [
        "",
        "-x",
        "@file",
        "a\"b",
        "a'b",
        "a\\b",
        "a/b",
        "a?b",
        "a=b",
        "a,b",
        "a&b",
        "a|b",
        "a;b",
        "a%b%",
        "a$b",
        "a`b",
        "a<b",
        "a{b}",
        "{{gw.password}}",
        "a\nb",
        "a\0b",
        " a",
        "a ",
        "a  b",
        "..",
        "a..b",
        "ä",
        &"x".repeat(65),
    ];
    for bad in hostile {
        assert!(!is_value(bad), "{bad:?}");
        // Only the definition knows whether a value may be empty.
        let layer = validate_overlay(&overlay(&json!({ "session": bad })));
        assert_eq!(layer.is_ok(), bad.is_empty(), "{bad:?}");
        // Not even a caller that skips the validation gets it into a template.
        let mut template = Template::parse("-n={{gw.var.session}}").unwrap();
        template.fill(&BTreeMap::from([("session".to_owned(), bad.to_owned())]));
        assert_eq!(template.as_str(), "-n={{gw.var.session}}");
    }
}

#[test]
fn declarations_and_templates_have_to_match() {
    type Change = fn(&mut Value);
    let cases: [(&str, Change); 9] = [
        ("not declared", |d| d["variables"] = json!({})),
        ("choices", |d| {
            d["variables"]["map"]["default"] = json!("Moon");
        }),
        ("choices[1]", |d| {
            d["variables"]["map"]["choices"][1] = json!("a b\"");
        }),
        ("lower-case", |d| {
            d["variables"]["Map"] = json!({ "default": "x" });
        }),
        ("JSON string", |d| {
            d["resources"][0]["items"][0]["value"] = json!("{{gw.var.map}}");
        }),
        ("default", |d| {
            d["values"]["max_players"]["default"] = json!(0);
        }),
        ("never missing", |d| {
            d["values"]["max_players"]["required"] = json!(true);
        }),
        ("default", |d| {
            d["values"]["password"] = json!({ "default": 5 });
        }),
        ("memory_max", |d| {
            d["values"]["memory_min"] = json!({ "default": 2048 });
            d["values"]["memory_max"] = json!({ "default": 1024 });
        }),
    ];
    for (words, change) in cases {
        let issues = validate_definition(&definition(change))
            .expect_err(words)
            .issues;
        let text: Vec<String> = issues.iter().map(ToString::to_string).collect();
        assert!(text.join("\n").contains(words), "{words}: {text:?}");
    }
    assert!(Template::parse("{{gw.var.}}").is_err() && Template::parse("{{gw.var.A}}").is_err());
}

#[test]
fn a_required_value_has_no_default_and_keeps_the_game_from_starting() {
    let asked = |change: fn(&mut Value)| {
        definition(|d| {
            d["variables"]["session"] = json!({
                "label": "Address", "required": true, "url": "https://example.com/address",
            });
            change(d);
        })
    };
    let base = asked(|_| {});
    assert!(validate_definition(&base).is_ok());
    for (at, change) in [
        (
            "variables.session.default",
            (|d| d["variables"]["session"]["default"] = json!("x")) as fn(&mut Value),
        ),
        ("variables.session.default", |d| {
            d["variables"]["session"] = json!({});
        }),
        ("variables.session.url", |d| {
            d["variables"]["session"]["url"] = json!("http://example.com");
        }),
    ] {
        let issues = validate_definition(&asked(change)).unwrap_err().issues;
        assert_eq!(issues.len(), 1, "{at}: {issues:?}");
        assert_eq!(issues[0].location, at);
    }

    // Without a value the definition says so, and nothing can be started from it.
    let open = resolve(&base, None, &ProfileOverlay::default());
    assert_eq!(
        open.missing_variables().keys().collect::<Vec<_>>(),
        ["session"]
    );
    let unfinished = open.to_definition();
    assert!(validate_definition(&unfinished).is_ok());
    let os = Os::Linux;
    assert!(build_launch(&unfinished, os, &PlaceholderValues::default()).is_err());

    let chosen = resolve(&base, None, &overlay(&json!({ "session": "192.0.2.10" })));
    assert!(chosen.missing_variables().is_empty());
    assert!(chosen.to_definition().variables.is_empty());
    // A default that comes or goes with a new version of the game is named.
    let was = definition(|_| {});
    assert_eq!(
        overlay_between(&was, &base).lost[0].location,
        "variables.session"
    );
}

#[test]
fn an_option_is_left_out_while_its_optional_value_is_empty() {
    let base = |change: fn(&mut Value)| {
        definition(|d| {
            d["variables"]["collection"] = json!({ "label": "Collection", "optional": true });
            d["launch"][0]["options"] = json!([
                { "key": "workshop", "args": ["+collection", "{{gw.var.collection}}"],
                  "enabled": true, "omit_when_empty": true },
                { "key": "join", "args": ["+join", "{{gw.password}}"],
                  "enabled": true, "omit_when_empty": true },
            ]);
            change(d);
        })
    };
    let game = base(|_| {});
    assert!(
        validate_definition(&game).is_ok(),
        "{:?}",
        validate_definition(&game)
    );

    let options = |shared: Value, own: Value| {
        let resolved = resolve(&game, Some(&overlay(&shared)), &overlay(&own));
        assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);
        assert!(resolved.missing_variables().is_empty());
        let definition = resolved.to_definition();
        // Woven gets no variable, and nothing it would have to decide about one.
        assert!(definition.variables.is_empty());
        assert!(validate_definition(&definition).is_ok());
        let steps = definition.launch.into_iter().take(1);
        let options = steps.flat_map(|step| step.options);
        options
            .map(|o| (o.key, o.args.last().unwrap().to_string(), o.omit_when_empty))
            .collect::<Vec<_>>()
    };
    let join = ("join".to_owned(), "{{gw.password}}".to_owned(), true);
    assert_eq!(options(json!({}), json!({})), std::slice::from_ref(&join));
    let chosen = ("workshop".to_owned(), "123".to_owned(), false);
    assert_eq!(
        options(json!({ "collection": "123" }), json!({})),
        [chosen, join.clone()]
    );
    // A server can do without what its shared profile sets.
    assert_eq!(
        options(json!({ "collection": "123" }), json!({ "collection": "" })),
        [join]
    );

    for (why, change) in [
        (
            "works only in a launch option",
            (|d| {
                d["launch"][0]["args"] = json!(["{{gw.var.collection}}"]);
            }) as fn(&mut Value),
        ),
        ("works only in a launch option", |d| {
            d["launch"][0]["options"][0]["omit_when_empty"] = json!(false);
        }),
        ("cannot stay empty", |d| {
            d["variables"]["collection"]["required"] = json!(true);
        }),
        ("never missing or empty", |d| {
            d["variables"]["collection"]["default"] = json!("1");
        }),
    ] {
        let issues = validate_definition(&base(change)).unwrap_err().issues;
        assert!(
            issues.iter().any(|i| i.message.contains(why)),
            "{why}: {issues:?}"
        );
    }
    // A value with a default is never empty, so there is nothing to leave out.
    let fixed = base(|d| d["variables"]["collection"] = json!({ "default": "1" }));
    assert!(validate_definition(&fixed).is_err());
}

#[test]
fn a_text_rule_says_what_the_game_takes_and_never_stops_a_start() {
    let ruled = |value: &str, rule: Value| {
        let mut values = serde_json::Map::new();
        values.insert(value.to_owned(), json!({ "rule": rule }));
        let values = Value::Object(values);
        definition(move |d| {
            d["values"] = values;
            d["launch"][0]["args"] = json!(["-n={{gw.server_name}}", "-p={{gw.password}}"]);
        })
    };
    let name = ruled(
        "server_name",
        json!({ "max_length": 5, "letters_digits_and": " _" }),
    );
    assert!(
        validate_definition(&name).is_ok(),
        "{:?}",
        validate_definition(&name)
    );
    let rule = name.rule_of(Placeholder::ServerName).unwrap();
    for (text, taken) in [
        ("a_ 1", true),
        ("abcde", true),
        ("abcdef", false),
        ("a-b", false),
        ("ä", false),
    ] {
        assert_eq!(rule.allows(text), taken, "{text}");
    }
    assert_eq!(
        rule.to_string(),
        "at most 5 characters, only letters A to Z, digits and space _"
    );
    let password = ruled("password", json!({ "without": "-+;" }));
    let rule = password.rule_of(Placeholder::Password).unwrap();
    assert!(rule.allows("ä b") && !rule.allows("a;b"));
    assert_eq!(rule.to_string(), "none of - + ;");
    // A game whose templates do not use the value has nothing to say about it.
    let unused = definition(|d| {
        d["values"] = json!({ "admin_password": { "rule": { "max_length": 9 } } });
    });
    assert_eq!(unused.rule_of(Placeholder::AdminPassword), None);
    // The host starts the game with a name from before the rule.
    let values = PlaceholderValues::default()
        .with_server_name("longer; than")
        .with_password("x");
    assert!(build_launch(&name, Os::Linux, &values).is_ok());

    for (value, rule) in [
        ("game_token", json!({ "max_length": 9 })),
        ("max_players", json!({ "max_length": 9 })),
        ("server_name", json!({})),
        ("server_name", json!({ "max_length": 0 })),
        ("server_name", json!({ "max_length": 129 })),
        ("password", json!({ "max_length": 7 })),
        ("password", json!({ "without": "a" })),
        ("password", json!({ "without": "" })),
        (
            "password",
            json!({ "without": ";", "letters_digits_and": "_" }),
        ),
        ("password", json!({ "without": ";".repeat(33) })),
    ] {
        assert!(
            validate_definition(&ruled(value, rule.clone())).is_err(),
            "{value} {rule}"
        );
    }
    let named = definition(|d| d["values"] = json!({ "server_name": { "required": true } }));
    assert!(validate_definition(&named).is_err());
}

#[test]
fn a_memory_default_gives_way_to_the_bound_that_is_set() {
    let game = definition(|d| {
        d["launch"][0]["args"] = json!(["{{gw.memory_min}}", "{{gw.memory_max}}"]);
        d["resources"] = json!([]);
        d["variables"] = json!({});
        d["values"] = json!({
            "memory_min": { "default": 1024 }, "memory_max": { "default": 4096 },
        });
    });
    assert!(!game.needs(Placeholder::MemoryMax));
    let none = PlaceholderValues::new;
    assert_eq!(args(&game, &none()), ["1024M", "4096M"]);
    assert_eq!(
        args(&game, &none().with_memory_max("512M")),
        ["512M", "512M"]
    );
    assert_eq!(
        args(&game, &none().with_memory_min("8192M")),
        ["8192M", "8192M"]
    );
}

#[test]
fn a_new_default_keeps_what_the_old_one_chose() {
    let old = definition(|_| {});
    let new = definition(|d| {
        d["variables"]["map"]["default"] = json!("Ragnarok");
        d["variables"]["session"] = json!({ "default": "Other", "choices": ["Other"] });
    });
    let kept = overlay_between(&new, &old);
    assert_eq!(kept.overlay.variables["map"], "TheIsland");
    assert_eq!(kept.lost.len(), 1, "{:?}", kept.lost);
    assert_eq!(kept.lost[0].location, "variables.session");
    let before = resolve(&old, None, &ProfileOverlay::default()).to_definition();
    let after = resolve(&new, None, &kept.overlay).to_definition();
    assert_eq!(after.launch, before.launch);
    assert_eq!(after.resources, before.resources);
}
