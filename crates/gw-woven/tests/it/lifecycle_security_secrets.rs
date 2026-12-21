//! Secrets carried by wire types never reach a `Debug` rendering (and so never a log line or
//! an error that formats the command): console input and RCON lines, Steam Guard codes, Steam
//! passwords, configuration content and items, and launch values.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use gw_protocol::command::Command;
use gw_protocol::launch::LaunchValue;
use gw_protocol::steam::SteamLogin;
use serde_json::{Value, json};
use uuid::Uuid;

fn command(kind: &Value) -> Command {
    serde_json::from_value(json!({
        "command_id": Uuid::new_v4(),
        "lease_secs": 60,
        "attempt": 1,
        "kind": kind,
    }))
    .unwrap()
}

#[test]
fn debug_output_of_commands_never_holds_a_secret() {
    let canary = format!("canary-{}", Uuid::new_v4().simple());
    let server = Uuid::new_v4();
    let kinds = [
        json!({ "kind": "console_input", "server_id": server, "line": canary }),
        json!({ "kind": "rcon_command", "server_id": server, "command": canary }),
        json!({ "kind": "steam_guard_code", "command_id": Uuid::new_v4(), "code": canary }),
        json!({
            "kind": "launch_values_set", "server_id": server,
            "values": [{ "name": "rcon_password", "value": canary }],
        }),
        json!({
            "kind": "config_apply", "server_id": server, "scope": { "scope": "full" }, "revision": 1,
            "files": [{
                "path": "a.ini", "content": canary,
                "edit": {
                    "format": "ini", "mode": "merge", "restart_required": false,
                    "items": [{ "key": "Password", "value": canary }],
                },
            }],
        }),
    ];
    for kind in &kinds {
        let command = command(kind);
        let debug = format!("{command:?}");
        assert!(
            !debug.contains(&canary),
            "{} leaks in Debug: {debug}",
            kind["kind"]
        );
        assert!(
            !format!("{command:#?}").contains(&canary),
            "{} leaks in pretty Debug",
            kind["kind"]
        );
    }

    let value = LaunchValue::new("rcon_password", canary.clone());
    assert!(!format!("{value:?}").contains(&canary));

    let login: SteamLogin = serde_json::from_value(json!({
        "type": "account", "account_id": Uuid::new_v4(), "username": "user",
        "password": canary,
    }))
    .unwrap();
    assert!(!format!("{login:?}").contains(&canary));
    assert!(!format!("{login:#?}").contains(&canary));
}
