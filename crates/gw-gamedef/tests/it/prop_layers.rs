//! Property tests of the overlay patches: what a later layer sets survives any change of the
//! game default, the difference of two definitions restores the one over the other, and an
//! overlay folded beneath another resolves like the two layers.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use gw_gamedef::{
    AdminKind, Definition, OVERLAY_SCHEMA_VERSION, Os, ProfileOverlay, SCHEMA_VERSION,
    launch::primary_step, overlay_between, resolve, validate_definition, validate_overlay,
};
use proptest::prelude::*;
use serde_json::{Map, Value, json};

fn word() -> impl Strategy<Value = String> {
    "[a-c]"
}

fn words() -> impl Strategy<Value = Vec<String>> {
    proptest::collection::vec(word(), 0..3)
}

fn environment() -> impl Strategy<Value = Map<String, Value>> {
    proptest::collection::btree_map("[A-C]", word(), 0..3)
        .prop_map(|env| env.into_iter().map(|(k, v)| (k, json!(v))).collect())
}

fn items() -> impl Strategy<Value = Vec<Value>> {
    proptest::collection::btree_map("[K-N]", proptest::collection::vec(word(), 1..3), 0..4)
        .prop_map(|items| {
            items
                .into_iter()
                .flat_map(|(key, values)| {
                    let duplicate = values.len() > 1;
                    values.into_iter().map(move |value| {
                        json!({ "category": "S", "key": key, "value": value, "duplicate_key": duplicate })
                    })
                })
                .collect()
        })
}

fn resource(key: &'static str) -> impl Strategy<Value = Option<Value>> {
    proptest::option::weighted(
        0.8,
        (word(), proptest::option::of(word()), items(), any::<bool>()).prop_map(
            move |(linux, windows, items, load)| {
                let mut res = json!({
                    "key": key, "kind": "config_file", "content": "ini",
                    "path_linux": format!("{linux}/{key}.ini"),
                    "load_existing": load, "items": items,
                });
                if let Some(windows) = windows {
                    res["path_windows"] = json!(format!("{windows}/{key}.ini"));
                }
                res
            },
        ),
    )
}

fn step(key: &'static str) -> impl Strategy<Value = Option<Value>> {
    let parts = (
        word(),
        words(),
        environment(),
        any::<bool>(),
        0..2_u16,
        words(),
        proptest::option::of(word()),
        proptest::option::of(word()),
        proptest::option::of(word()),
    );
    proptest::option::weighted(
        0.8,
        parts.prop_map(
            move |(exe, args, env, log, priority, extra, option, dir, stop)| {
                let mut options = vec![json!({ "key": "log", "args": ["-log"], "enabled": log })];
                options.extend(option.map(|key| json!({ "key": key, "args": ["-o"] })));
                let mut step = json!({
                    "key": key, "executable": format!("bin/{exe}"), "args": args, "env": env,
                    "priority": priority, "options": options, "extra_args": extra,
                });
                if let Some(dir) = dir {
                    step["working_dir"] = json!(dir);
                }
                if let Some(command) = stop {
                    step["stop"] = json!({ "method": "stdin", "command": command });
                }
                step
            },
        ),
    )
}

fn definition() -> impl Strategy<Value = Definition> {
    let specs = (
        10..14_u32,
        0..4_u8,
        10..14_u32,
        any::<bool>(),
        proptest::option::of(any::<bool>()),
        proptest::option::of(word()),
    );
    (
        (resource("r1"), resource("r2"), resource("r3")),
        (step("s1"), step("s2"), step("s3")),
        specs,
    )
        .prop_map(|(resources, steps, specs)| {
            let (graceful, stop, stall, port_check, query, backup) = specs;
            let list = |items: [Option<Value>; 3]| items.into_iter().flatten().collect::<Vec<_>>();
            let mut doc = json!({
                "schema_version": 1,
                "resources": list(resources.into()),
                "launch": list(steps.into()),
                "stop": { "method": "signal", "graceful_timeout_secs": graceful },
                "readiness": { "checks": [], "stall_timeout_secs": stall },
                "ports": { "ports": [
                    { "role": "game", "protocol": "udp" }, { "role": "query", "protocol": "udp" }
                ] },
            });
            match stop {
                0 => {}
                1 => doc["stop"]["signal"] = json!("sigint"),
                2 => {
                    doc["stop"]["method"] = json!("stdin");
                    doc["stop"]["command"] = json!("quit");
                    doc["stop"]["before"] = json!(["save"]);
                }
                _ => {
                    doc["stop"]["method"] = json!("stdin");
                    doc["stop"]["command"] = json!("quit");
                }
            }
            if port_check {
                doc["readiness"]["checks"] = json!([{ "type": "port", "role": "game" }]);
            }
            if let Some(on) = query {
                let protocol = if on { "a2s" } else { "none" };
                doc["query"] = json!({ "protocol": protocol, "port_role": "query" });
            }
            if let Some(glob) = backup {
                doc["backup"] = json!({ "exclude_globs": [glob] });
            }
            let mut def = Definition::from_json(&doc.to_string()).unwrap();
            // The primary step stops as `stop` of the definition says.
            for os in Os::ALL {
                let primary = primary_step(&def, os).map(|step| step.key.clone());
                for step in &mut def.launch {
                    step.stop.take_if(|_| Some(&step.key) == primary.as_ref());
                }
            }
            def
        })
}

/// The definition without what does not count: the order of resources, steps and items, and
/// spellings of the same setting.
fn canonical(mut def: Definition) -> Definition {
    def.resources.sort_by(|a, b| a.key.cmp(&b.key));
    for res in &mut def.resources {
        res.items.sort_by_key(gw_gamedef::ConfigItem::id);
    }
    def.launch.sort_by(|a, b| a.key.cmp(&b.key));
    for step in &mut def.launch {
        step.primary = step.primary.filter(|primary| *primary);
    }
    def.query = def
        .query
        .filter(|q| q.protocol != gw_gamedef::QueryProtocol::None);
    def.backup = Some(def.backup.unwrap_or_default());
    def
}

/// `target` with the parts an overlay cannot carry taken from `base`.
fn as_far_as_kept(base: &Definition, mut target: Definition) -> Definition {
    for res in &mut target.resources {
        if let Some(old) = base.resource(&res.key) {
            res.load_existing = old.load_existing;
            if res.path_windows.is_none() {
                res.path_windows.clone_from(&old.path_windows);
            }
        }
    }
    target
}

proptest! {
    #[test]
    fn the_difference_of_two_definitions_restores_the_other(
        base in definition(),
        target in definition(),
    ) {
        prop_assert!(validate_definition(&base).is_ok(), "{:?}", validate_definition(&base));
        let kept = overlay_between(&base, &target);
        prop_assert!(validate_overlay(&kept.overlay).is_ok(), "{:?}", validate_overlay(&kept.overlay));
        let resolved = resolve(&base, None, &kept.overlay).to_definition();
        prop_assert_eq!(canonical(resolved), canonical(as_far_as_kept(&base, target.clone())));
        // Whatever differs from the target is named.
        if canonical(as_far_as_kept(&base, target.clone())) != canonical(target) {
            prop_assert!(!kept.lost.is_empty());
        }
    }

    #[test]
    fn equal_definitions_have_no_difference(def in definition()) {
        let kept = overlay_between(&def, &def);
        prop_assert!(kept.overlay.is_empty());
        prop_assert!(kept.lost.is_empty());
    }

    #[test]
    fn an_overlay_folded_beneath_resolves_like_two_layers(
        base in definition(),
        old in definition(),
        wanted in definition(),
    ) {
        let lower = overlay_between(&base, &old).overlay;
        // A profile written against the old default, as shared profiles are.
        let upper = overlay_between(&old, &wanted).overlay;
        let folded = upper.clone().with_beneath(lower.clone());
        prop_assert!(
            validate_overlay(&folded.overlay).is_ok(), "{:?}", validate_overlay(&folded.overlay)
        );
        if folded.lost.is_empty() {
            let two = resolve(&base, Some(&lower), &upper).to_definition();
            let one = resolve(&base, None, &folded.overlay).to_definition();
            prop_assert_eq!(canonical(one), canonical(two));
        }
    }

    #[test]
    fn a_changed_default_never_changes_what_a_layer_sets(
        old in definition(),
        new in definition(),
        wanted in definition(),
    ) {
        let layer = overlay_between(&old, &wanted).overlay;
        let resolved = resolve(&new, None, &layer).to_definition();
        for patch in &layer.launch {
            let step = resolved.launch.iter().find(|s| s.key == patch.step);
            if patch.remove {
                prop_assert!(step.is_none());
            } else if let Some(step) = step {
                if let Some(program) = &patch.program {
                    prop_assert_eq!(&step.executable, &program.executable);
                }
                if let Some(args) = &patch.args {
                    prop_assert_eq!(&step.args, args);
                }
                for (name, value) in &patch.env {
                    prop_assert_eq!(step.env.get(name), value.as_ref());
                }
            }
        }
        for patch in layer.resources.iter().filter(|p| p.path_linux.is_some()) {
            if let Some(res) = resolved.resource(&patch.key) {
                prop_assert_eq!(&res.path_linux, &patch.path_linux);
            }
        }
        if let Some(secs) = layer.stop.as_ref().and_then(|s| s.graceful_timeout_secs) {
            prop_assert_eq!(resolved.stop.graceful_timeout_secs, secs);
        }
        if layer.query.is_some() {
            prop_assert_eq!(resolved.query, layer.query);
        }
        if layer.backup.is_some() {
            prop_assert_eq!(resolved.backup, layer.backup);
        }
    }

    #[test]
    fn an_overlay_survives_its_json_form_and_names_the_version_it_needs(
        base in definition(),
        target in definition(),
    ) {
        let overlay = overlay_between(&base, &target).overlay;
        let text = serde_json::to_string(&overlay).unwrap();
        prop_assert_eq!(&ProfileOverlay::from_json(&text).unwrap(), &overlay);
        let mut older = overlay.clone();
        older.schema_version = SCHEMA_VERSION;
        prop_assert_eq!(
            validate_overlay(&older).is_ok(),
            overlay.schema_version == SCHEMA_VERSION
        );
        // A patch an admin must write is either of the first version or marks the second.
        let strict = overlay.admin_patches().iter().any(|p| p.reason.kind().is_strict());
        prop_assert!(!strict || overlay.schema_version == OVERLAY_SCHEMA_VERSION);
        // Nothing changes: any editor may write it, whatever it holds.
        prop_assert!(overlay.admin_changes(Some(&overlay)).is_empty());
        prop_assert_eq!(overlay.admin_changes(None).len(), overlay.admin_patches().len());
        prop_assert_eq!(
            ProfileOverlay::default().admin_changes(Some(&overlay)).len(),
            overlay.admin_only_to_assign().len()
        );
        prop_assert!(overlay.admin_patches().iter().all(|p| AdminKind::ALL.contains(&p.reason.kind())));
    }
}
