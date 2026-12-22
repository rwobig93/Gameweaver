//! Property tests of hostile definitions and overlays: parsing, validation and layer
//! resolution never panic, a validated document only carries confined paths, and the layers
//! resolve to the highest one that sets a value.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use gw_gamedef::{
    Definition, Layer, Os, ProfileOverlay, Template, resolve, validate_definition,
    validate_overlay, validate_relative_path,
};
use proptest::prelude::*;
use serde_json::{Value, json};

fn sample() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minecraft-java.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn string_paths(value: &Value, path: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                path.push(key.clone());
                string_paths(child, path, out);
                path.pop();
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                path.push(i.to_string());
                string_paths(child, path, out);
                path.pop();
            }
        }
        Value::String(_) => out.push(path.clone()),
        _ => {}
    }
}

fn set(doc: &mut Value, path: &[String], new: Value) {
    let mut current = doc;
    for step in path {
        current = match current {
            Value::Array(items) => &mut items[step.parse::<usize>().unwrap()],
            other => other.get_mut(step).unwrap(),
        };
    }
    *current = new;
}

/// The sample with one string replaced by something hostile.
fn rewritten() -> impl Strategy<Value = Value> {
    let hostile = prop_oneof![
        "\\PC{0,40}",
        Just("../../etc/passwd".to_owned()),
        Just("/abs/path".to_owned()),
        Just("C:\\Windows\\x".to_owned()),
        Just("a/../../b".to_owned()),
        Just("CON".to_owned()),
        Just("a:stream".to_owned()),
        Just("{{gw.password}}".to_owned()),
        Just("{{gw.unknown}}".to_owned()),
        Just("{{".to_owned()),
        Just("}}{{gw.".to_owned()),
        Just("bin/x.sh".to_owned()),
        Just("cmd.exe".to_owned()),
    ];
    (any::<prop::sample::Index>(), hostile).prop_map(|(pick, text)| {
        let mut doc = sample();
        let mut paths = Vec::new();
        string_paths(&doc, &mut Vec::new(), &mut paths);
        let target = &paths[pick.index(paths.len())];
        set(&mut doc, target, Value::String(text));
        doc
    })
}

fn byte_mutated() -> impl Strategy<Value = String> {
    let base = serde_json::to_string(&sample()).unwrap();
    let len = base.len();
    proptest::collection::vec((0..len, any::<u8>()), 1..5).prop_map(move |edits| {
        let mut bytes = base.clone().into_bytes();
        for (at, byte) in edits {
            bytes[at] = byte;
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Every path a validated definition lets Woven touch is a confined relative path.
fn assert_confined(def: &Definition) -> Result<(), TestCaseError> {
    for resource in &def.resources {
        for os in [Os::Windows, Os::Linux] {
            if let Some(path) = resource.path_for(os) {
                prop_assert!(validate_relative_path(path).is_ok(), "{path:?}");
            }
        }
    }
    for step in &def.launch {
        prop_assert!(
            validate_relative_path(&step.executable).is_ok(),
            "{:?}",
            step.executable
        );
    }
    Ok(())
}

proptest! {
    #[test]
    fn rewritten_definitions_validate_to_confined_paths(doc in rewritten()) {
        let Ok(def) = Definition::from_json(&doc.to_string()) else { return Ok(()); };
        if validate_definition(&def).is_ok() {
            assert_confined(&def)?;
            // Resolving a validated definition with no overlays changes nothing about its paths.
            let resolved = resolve(&def, None, &ProfileOverlay::default()).to_definition();
            assert_confined(&resolved)?;
            prop_assert_eq!(resolved.resources.len(), def.resources.len());
        }
    }

    #[test]
    fn byte_mutated_documents_never_panic(text in byte_mutated(), overlay_text in "\\PC{0,200}") {
        if let Ok(def) = Definition::from_json(&text) {
            if validate_definition(&def).is_ok() {
                assert_confined(&def)?;
            }
            if let Ok(overlay) = ProfileOverlay::from_json(&overlay_text) {
                let _ = validate_overlay(&overlay);
                let _ = resolve(&def, Some(&overlay), &overlay);
            }
        }
    }

    #[test]
    fn arbitrary_text_never_panics_as_a_definition_or_a_template(text in "\\PC{0,300}") {
        let _ = Definition::from_json(&text);
        let _ = ProfileOverlay::from_json(&text);
        if let Ok(template) = Template::parse(text.clone()) {
            prop_assert_eq!(template.as_str(), text.as_str());
        }
    }

    #[test]
    fn the_highest_layer_that_sets_a_value_wins(
        shared in proptest::option::of("[a-z0-9]{1,8}"),
        server in proptest::option::of("[a-z0-9]{1,8}"),
        shared_removes in any::<bool>(),
        server_removes in any::<bool>(),
    ) {
        let default = Definition::from_json(&json!({
            "schema_version": 1,
            "resources": [{
                "key": "cfg", "kind": "config_file", "content": "ini",
                "path_windows": "a.ini", "path_linux": "a.ini",
                "items": [{ "category": "S", "key": "K", "value": "base" }]
            }]
        }).to_string()).unwrap();
        let overlay = |value: &Option<String>, remove: bool| {
            let mut item = json!({ "category": "S", "key": "K" });
            if remove {
                item["remove"] = json!(true);
            } else if let Some(value) = value {
                item["value"] = json!(value);
            } else {
                return ProfileOverlay::default();
            }
            ProfileOverlay::from_json(&json!({
                "schema_version": 1,
                "resources": [{ "key": "cfg", "items": [item] }]
            }).to_string()).unwrap()
        };
        let (shared_layer, server_layer) = (overlay(&shared, shared_removes), overlay(&server, server_removes));
        prop_assert!(validate_overlay(&shared_layer).is_ok() && validate_overlay(&server_layer).is_ok());
        let resolved = resolve(&default, Some(&shared_layer), &server_layer);
        let items: Vec<(String, Layer)> = resolved.resources[0]
            .items
            .iter()
            .filter(|i| i.item.key == "K")
            .map(|i| (i.item.value.as_str().to_owned(), i.provenance))
            .collect();
        let expected: Option<(String, Layer)> = if server_removes {
            None
        } else if let Some(v) = server.clone() {
            Some((v, Layer::ServerOverride))
        } else if shared_removes {
            None
        } else if let Some(v) = shared.clone() {
            Some((v, Layer::SharedProfile))
        } else {
            Some(("base".to_owned(), Layer::GameDefault))
        };
        prop_assert_eq!(items, expected.into_iter().collect::<Vec<_>>());
        // Applying the server layer as the shared layer too changes no effective value.
        let twice = resolve(&default, Some(&server_layer), &server_layer);
        let once = resolve(&default, None, &server_layer);
        let values = |r: &gw_gamedef::Resolved| -> Vec<String> {
            r.resources[0].items.iter().map(|i| i.item.value.as_str().to_owned()).collect()
        };
        prop_assert_eq!(values(&twice), values(&once));
    }
}
