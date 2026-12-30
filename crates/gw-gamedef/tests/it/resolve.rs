//! Layered resolution: overrides, delete markers, provenance and skipped patches.

#![allow(clippy::expect_used)]

use gw_gamedef::resolve::WarningCode;
use gw_gamedef::{
    Definition, ItemId, Layer, ProfileOverlay, Resolved, StopSignal, resolve, validate_definition,
    validate_overlay,
};

fn game_default() -> Definition {
    Definition::from_json(
        r#"{
            "schema_version": 1,
            "resources": [
                {
                    "key": "game-ini",
                    "kind": "config_file",
                    "content": "ini",
                    "path_windows": "Config/Game.ini",
                    "path_linux": "Config/Game.ini",
                    "items": [
                        { "category": "Server", "key": "Name", "value": "{{gw.server_name}}", "friendly_name": "Server name" },
                        { "category": "Server", "key": "MaxPlayers", "value": "{{gw.max_players}}" },
                        { "category": "Server", "key": "Motd", "value": "Welcome" },
                        { "category": "Admins", "key": "Admin", "value": "alice", "duplicate_key": true },
                        { "category": "Admins", "key": "Admin", "value": "bob", "duplicate_key": true },
                        { "category": "Server", "key": "Pvp", "value": "true" }
                    ]
                },
                {
                    "key": "banlist",
                    "kind": "config_file",
                    "content": "raw",
                    "path_linux": "banlist.txt"
                }
            ],
            "launch": [
                {
                    "key": "server",
                    "executable": "bin/server",
                    "args": ["-port", "{{gw.game_port}}"],
                    "options": [
                        { "key": "log", "args": ["-log"], "enabled": true },
                        { "key": "pve", "args": ["-pve"] }
                    ]
                }
            ],
            "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
        }"#,
    )
    .expect("fixture parses")
}

fn shared() -> ProfileOverlay {
    ProfileOverlay::from_json(
        r#"{
            "schema_version": 1,
            "resources": [
                {
                    "key": "game-ini",
                    "items": [
                        { "category": "Server", "key": "Motd", "value": "Shared rules apply" },
                        { "category": "Server", "key": "Pvp", "value": "false" },
                        { "category": "Server", "key": "Difficulty", "value": "hard" }
                    ]
                }
            ],
            "launch": [{ "step": "server", "options": { "pve": true } }],
            "readiness": { "stall_timeout_secs": 1200 }
        }"#,
    )
    .expect("shared parses")
}

fn server() -> ProfileOverlay {
    ProfileOverlay::from_json(
        r#"{
            "schema_version": 1,
            "resources": [
                {
                    "key": "game-ini",
                    "items": [
                        { "category": "Server", "key": "Motd", "value": "Server rules" },
                        { "category": "Server", "key": "Pvp", "remove": true },
                        { "category": "Admins", "key": "Admin", "value": "carol", "duplicate_key": true }
                    ]
                },
                { "key": "banlist", "remove": true }
            ],
            "launch": [{ "step": "server", "options": { "log": false } }]
        }"#,
    )
    .expect("server parses")
}

fn item<'a>(
    resolved: &'a Resolved,
    resource: &str,
    category: &str,
    key: &str,
) -> Vec<(&'a str, Layer)> {
    resolved
        .resources
        .iter()
        .find(|r| r.key == resource)
        .expect("resource exists")
        .items
        .iter()
        .filter(|i| i.item.category == category && i.item.key == key)
        .map(|i| (i.item.value.as_str(), i.provenance))
        .collect()
}

#[test]
fn three_layers_override_delete_and_keep_provenance() {
    let resolved = resolve(&game_default(), Some(&shared()), &server());

    // Untouched values keep the game default provenance.
    assert_eq!(
        item(&resolved, "game-ini", "Server", "Name"),
        [("{{gw.server_name}}", Layer::GameDefault)]
    );
    // The server override beats the shared profile, which beat the default.
    assert_eq!(
        item(&resolved, "game-ini", "Server", "Motd"),
        [("Server rules", Layer::ServerOverride)]
    );
    // A shared-only addition survives with shared provenance.
    assert_eq!(
        item(&resolved, "game-ini", "Server", "Difficulty"),
        [("hard", Layer::SharedProfile)]
    );
    // The server delete marker removes the value the shared profile set.
    assert_eq!(
        item(&resolved, "game-ini", "Server", "Pvp"),
        [] as [(&str, Layer); 0]
    );
    // A duplicate-key group is replaced as a whole.
    assert_eq!(
        item(&resolved, "game-ini", "Admins", "Admin"),
        [("carol", Layer::ServerOverride)]
    );
    // The whole banlist resource is deleted.
    assert!(resolved.resources.iter().all(|r| r.key != "banlist"));

    let removed: Vec<_> = resolved
        .removals
        .iter()
        .map(|r| (r.resource.as_str(), r.item.clone(), r.by))
        .collect();
    assert_eq!(
        removed,
        [
            (
                "game-ini",
                Some(ItemId {
                    path: String::new(),
                    category: "Server".into(),
                    key: "Pvp".into()
                }),
                Layer::ServerOverride
            ),
            ("banlist", None, Layer::ServerOverride),
        ]
    );
    assert!(resolved.warnings.is_empty(), "{:?}", resolved.warnings);
}

#[test]
fn replaced_items_keep_their_position_and_friendly_name() {
    let overlay = ProfileOverlay::from_json(
        r#"{ "schema_version": 1, "resources": [{ "key": "game-ini", "items": [
            { "category": "Server", "key": "Name", "value": "Fixed name" }
        ]}]}"#,
    )
    .expect("parses");
    let resolved = resolve(&game_default(), None, &overlay);
    let items = &resolved.resources[0].items;
    assert_eq!(items[0].item.key, "Name");
    assert_eq!(items[0].item.value.as_str(), "Fixed name");
    assert_eq!(items[0].item.friendly_name.as_deref(), Some("Server name"));
    assert_eq!(items[0].provenance, Layer::ServerOverride);
    assert_eq!(items[1].item.key, "MaxPlayers");
}

#[test]
fn launch_options_and_readiness_track_the_setting_layer() {
    let resolved = resolve(&game_default(), Some(&shared()), &server());
    let step = &resolved.launch[0];
    let enabled: Vec<_> = step
        .step
        .options
        .iter()
        .map(|o| (o.key.as_str(), o.enabled))
        .collect();
    assert_eq!(enabled, [("log", false), ("pve", true)]);
    let layers: Vec<_> = step
        .options
        .iter()
        .map(|o| (o.key.as_str(), o.provenance))
        .collect();
    assert_eq!(
        layers,
        [
            ("log", Layer::ServerOverride),
            ("pve", Layer::SharedProfile)
        ]
    );
    assert_eq!(step.extra_args_provenance, Layer::GameDefault);
    assert_eq!(resolved.readiness.stall_timeout_secs, 1200);
    assert_eq!(resolved.stall_timeout_provenance, Layer::SharedProfile);
}

#[test]
fn dangling_patches_are_skipped_with_warnings() {
    let overlay = ProfileOverlay::from_json(
        r#"{ "schema_version": 1,
            "resources": [
                { "key": "gone", "items": [{ "key": "x", "value": "1" }] },
                { "key": "also-gone", "remove": true },
                { "key": "game-ini", "items": [{ "category": "Nope", "key": "x", "remove": true }] }
            ],
            "launch": [
                { "step": "missing", "options": { "log": true } },
                { "step": "server", "options": { "nope": true } }
            ]
        }"#,
    )
    .expect("parses");
    let resolved = resolve(&game_default(), None, &overlay);
    let codes: Vec<_> = resolved
        .warnings
        .iter()
        .map(|w| (w.code, w.layer))
        .collect();
    assert_eq!(
        codes,
        [
            (WarningCode::UnknownResource, Layer::ServerOverride),
            (WarningCode::UnknownResource, Layer::ServerOverride),
            (WarningCode::UnknownItem, Layer::ServerOverride),
            (WarningCode::UnknownStep, Layer::ServerOverride),
            (WarningCode::UnknownOption, Layer::ServerOverride),
        ]
    );
    assert_eq!(resolved.to_definition(), game_default());
}

#[test]
fn overlay_defined_resources_need_admin_and_join_the_definition() {
    let overlay = ProfileOverlay::from_json(
        r#"{ "schema_version": 1, "resources": [{
            "key": "extra",
            "define": { "kind": "config_file", "content": "json", "path_linux": "extra.json" },
            "items": [{ "path": "/name", "value": "\"{{gw.server_name}}\"" }]
        }]}"#,
    )
    .expect("parses");
    let checked = validate_overlay(&overlay).expect("valid");
    assert!(checked.requires_admin());

    let resolved = resolve(&game_default(), None, &overlay);
    let extra = resolved
        .resources
        .iter()
        .find(|r| r.key == "extra")
        .expect("defined");
    assert_eq!(extra.provenance, Layer::ServerOverride);
    assert_eq!(extra.items[0].provenance, Layer::ServerOverride);
    validate_definition(&resolved.to_definition()).expect("resolved definition is valid");
}

#[test]
fn item_only_overlays_do_not_need_admin() {
    let checked = validate_overlay(&server()).expect("valid");
    assert!(!checked.requires_admin());
    let checked = validate_overlay(&shared()).expect("valid");
    assert!(!checked.requires_admin());
}

#[test]
fn resolution_round_trips_through_json() {
    let resolved = resolve(&game_default(), Some(&shared()), &server());
    let json = serde_json::to_string(&resolved).expect("serializes");
    let back: Resolved = serde_json::from_str(&json).expect("deserializes");
    assert_eq!(back, resolved);
}

fn overlay(json: &str) -> ProfileOverlay {
    ProfileOverlay::from_json(json).expect("overlay parses")
}

/// Every patch of schema version 2 at once.
fn process_overlay() -> ProfileOverlay {
    overlay(
        r#"{
            "schema_version": 2,
            "resources": [{ "key": "game-ini", "path_linux": "Other/Game.ini" }],
            "launch": [
                {
                    "step": "server",
                    "program": { "executable": "bin/other" },
                    "args": ["-custom"],
                    "env": { "MODE": "fast" },
                    "options": { "pve": true }
                },
                {
                    "step": "helper",
                    "define": { "executable": "bin/helper", "options": [{ "key": "x", "args": ["-x"] }] },
                    "options": { "x": true }
                }
            ],
            "stop": { "method": "stdin", "command": "quit" },
            "readiness": { "checks": [{ "type": "port", "role": "game" }] },
            "query": { "protocol": "a2s", "port_role": "game" },
            "backup": { "include": ["game-ini"] }
        }"#,
    )
}

#[test]
fn process_patches_replace_their_part_with_provenance() {
    let patched = process_overlay();
    validate_overlay(&patched).expect("valid");
    let resolved = resolve(&game_default(), Some(&patched), &ProfileOverlay::default());
    assert_eq!(resolved.warnings, []);
    let step = &resolved.launch[0];
    assert_eq!(step.step.executable, "bin/other");
    assert_eq!(step.step.args.len(), 1);
    assert_eq!(step.provenance, Layer::GameDefault);
    assert_eq!(step.program_provenance, Layer::SharedProfile);
    assert_eq!(step.args_provenance, Layer::SharedProfile);
    assert_eq!(step.env_provenance["MODE"], Layer::SharedProfile);
    let helper = &resolved.launch[1];
    assert_eq!(helper.provenance, Layer::SharedProfile);
    assert!(helper.step.options[0].enabled);
    assert_eq!(resolved.stop.command.as_deref(), Some("quit"));
    assert_eq!(resolved.stop.graceful_timeout_secs, 60);
    assert_eq!(resolved.stop_method_provenance, Layer::SharedProfile);
    assert_eq!(resolved.stop_timeout_provenance, Layer::GameDefault);
    assert_eq!(resolved.readiness_checks_provenance, Layer::SharedProfile);
    assert_eq!(resolved.query_provenance, Layer::SharedProfile);
    assert_eq!(resolved.backup_provenance, Layer::SharedProfile);
    let ini = &resolved.resources[0];
    assert_eq!(ini.path_linux.as_deref(), Some("Other/Game.ini"));
    assert_eq!(ini.path_linux_provenance, Layer::SharedProfile);
    assert_eq!(ini.path_windows_provenance, Layer::GameDefault);
    validate_definition(&resolved.to_definition()).expect("resolved definition is valid");
}

#[test]
fn the_stop_signal_goes_with_the_stop_method() {
    let mut game = game_default();
    game.stop.signal = StopSignal::Sigint;
    let nothing = ProfileOverlay::default();
    let own = |stop: &str| {
        overlay(&format!(
            r#"{{ "schema_version": 2, "stop": {{ {stop} }} }}"#
        ))
    };
    let signal = |own: &ProfileOverlay| resolve(&game, None, own).stop.signal;
    assert_eq!(signal(&nothing), StopSignal::Sigint);
    assert_eq!(
        signal(&own(r#""graceful_timeout_secs": 90"#)),
        StopSignal::Sigint
    );
    // A method of its own never keeps the signal of the layer beneath.
    assert_eq!(signal(&own(r#""method": "signal""#)), StopSignal::Sigterm);
    let console = own(r#""method": "stdin", "command": "quit""#);
    let resolved = resolve(&game, None, &console);
    assert_eq!(resolved.stop.signal, StopSignal::Sigterm);
    validate_definition(&resolved.to_definition()).expect("valid");
}

#[test]
fn the_server_layer_wins_over_the_shared_one_part_by_part() {
    let own = overlay(
        r#"{ "schema_version": 2, "launch": [
            { "step": "server", "args": ["-mine"], "env": { "MODE": null } },
            { "step": "helper", "remove": true }
        ], "stop": { "graceful_timeout_secs": 90 } }"#,
    );
    let resolved = resolve(&game_default(), Some(&process_overlay()), &own);
    let step = &resolved.launch[0];
    assert_eq!(step.step.args[0].as_str(), "-mine");
    assert_eq!(step.args_provenance, Layer::ServerOverride);
    assert_eq!(step.step.executable, "bin/other");
    assert!(step.step.env.is_empty() && step.env_provenance.is_empty());
    assert_eq!(resolved.launch.len(), 1);
    assert_eq!(resolved.step_removals.len(), 1);
    assert_eq!(resolved.stop.graceful_timeout_secs, 90);
    assert_eq!(resolved.stop.command.as_deref(), Some("quit"));
}

#[test]
fn patches_that_lost_their_target_are_dropped_with_warnings() {
    let mut default = game_default();
    default.launch.clear();
    default.resources.clear();
    default.ports.ports.clear();
    let resolved = resolve(&default, None, &process_overlay());
    let codes: Vec<_> = resolved.warnings.iter().map(|w| w.code).collect();
    assert_eq!(
        codes,
        [
            WarningCode::UnknownResource,
            WarningCode::UnknownStep,
            WarningCode::UnknownPort,
            WarningCode::UnknownPort,
        ]
    );
    // Dropping the last name of the backup would change what it holds, so that is an issue.
    let mut definition = resolved.to_definition();
    let issues = validate_definition(&definition).expect_err("backup").issues;
    assert!(
        issues.iter().all(|i| i.location == "backup.include"),
        "{issues:?}"
    );
    definition.backup = None;
    validate_definition(&definition).expect("what remains is valid");
}

#[test]
fn a_query_check_without_a_query_is_dropped() {
    let mut default = game_default();
    default.query = Some(gw_gamedef::QuerySpec {
        protocol: gw_gamedef::QueryProtocol::A2s,
        port_role: gw_gamedef::PortRole::Game,
    });
    default.readiness.checks = vec![gw_gamedef::ReadinessCheck::Query];
    let off =
        overlay(r#"{ "schema_version": 2, "query": { "protocol": "none", "port_role": "game" } }"#);
    let resolved = resolve(&default, None, &off);
    assert_eq!(resolved.warnings[0].code, WarningCode::CheckWithoutQuery);
    validate_definition(&resolved.to_definition()).expect("valid without the check");
}

#[test]
fn a_defined_step_stays_when_the_default_gets_one_with_its_key() {
    let mut default = game_default();
    let mut added = default.launch[0].clone();
    added.key = "helper".into();
    default.launch.push(added);
    let resolved = resolve(&default, None, &process_overlay());
    let helper = &resolved.launch[1];
    assert_eq!(helper.step.executable, "bin/helper");
    assert_eq!(helper.provenance, Layer::ServerOverride);
    assert_eq!(resolved.warnings[0].code, WarningCode::StepReplaced);
}

#[test]
fn a_backup_that_names_only_missing_resources_does_not_become_the_default_one() {
    let named = |include: &str, rest: &str| {
        ProfileOverlay::from_json(&format!(
            r#"{{ "schema_version": 2, "backup": {{ "include": [{include}] }}{rest} }}"#
        ))
        .expect("overlay")
    };
    let remove = r#", "resources": [{ "key": "banlist", "remove": true }]"#;
    let none = ProfileOverlay::default();

    // One is left: the other is dropped and reported as a warning.
    let resolved = resolve(
        &game_default(),
        Some(&named(r#""game-ini", "banlist""#, remove)),
        &none,
    );
    assert_eq!(
        resolved.backup.expect("backup").include,
        ["game-ini".to_owned()]
    );
    assert_eq!(resolved.warnings.len(), 1);
    assert_eq!(resolved.warnings[0].code, WarningCode::UnknownResource);

    // None is left: an empty list would mean every save and configuration file.
    let resolved = resolve(&game_default(), Some(&named(r#""banlist""#, remove)), &none);
    let definition = resolved.to_definition();
    assert_eq!(
        definition.backup.as_ref().expect("backup").include,
        ["banlist".to_owned()]
    );
    let issues = validate_definition(&definition)
        .expect_err("reported")
        .issues;
    assert!(
        issues.iter().any(|i| i.location == "backup.include"),
        "{issues:?}"
    );
    assert_eq!(
        gw_gamedef::backup::BackupSpec::resources(definition.backup.as_ref(), &definition),
        Vec::<&gw_gamedef::Resource>::new()
    );
}
