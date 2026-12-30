//! The OS-level isolation that the code relies on is set by the packaged units, tmpfiles and
//! polkit rule. These tests read those files so a change that weakens one fails here: the
//! game user cannot reach Woven's state (backups, secrets), `SteamCMD` never runs as the game
//! user, and Woven may only start, stop and kill the unit names it generates itself.
//!
//! Running a process as the isolation user needs root and a systemd host; the end-to-end
//! cases are in `crates/gw-shim/tests/systemd.rs` (root only) and the manual record in
//! `docs/dev/security.md`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::assert_is_empty,
    clippy::err_expect,
    clippy::match_wild_err_arm
)]

use std::fs;
use std::path::PathBuf;

use gw_woven::runtime::isolation::{Instance, instance_of_unit, unit_name};
use regex_automata::meta::Regex;
use uuid::Uuid;

fn packaging(path: &str) -> String {
    let root: PathBuf = [env!("CARGO_MANIFEST_DIR"), "..", ".."].iter().collect();
    fs::read_to_string(root.join("packaging").join(path)).unwrap()
}

/// `key=value` lines of a unit file, comments removed.
fn settings(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

fn values<'a>(settings: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    settings
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .collect()
}

fn one<'a>(settings: &'a [(String, String)], key: &str) -> &'a str {
    let all = values(settings, key);
    assert_eq!(all.len(), 1, "{key} must be set exactly once: {all:?}");
    all[0]
}

fn words(settings: &[(String, String)], key: &str) -> Vec<String> {
    values(settings, key)
        .iter()
        .flat_map(|v| v.split_whitespace())
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_polkit_rule_matches_exactly_the_unit_names_woven_generates() {
    let rule = packaging("linux/polkit/50-gameweaver-woven.rules");
    let line = rule
        .lines()
        .find(|l| l.trim_start().starts_with("var re = /"))
        .expect("the rule has a unit regex");
    let pattern = line
        .trim()
        .strip_prefix("var re = /")
        .and_then(|l| l.strip_suffix("/;"))
        .expect("the regex literal");
    let re = Regex::new(pattern).unwrap();

    let id = Uuid::new_v4();
    let mut allowed = vec![unit_name(id)];
    for step in 1..=3_u8 {
        allowed.push(
            Instance {
                server_id: id,
                step: Some(step),
            }
            .unit_name(),
        );
    }
    for unit in &allowed {
        assert!(re.is_match(unit), "the rule refuses {unit}");
        assert!(
            instance_of_unit(unit).is_some(),
            "Woven does not parse {unit}"
        );
    }

    let hostile = [
        format!("gw-game@{id}-s0.service"),
        format!("gw-game@{id}-s4.service"),
        format!("gw-game@{id}-s10.service"),
        format!("gw-game@{id}-s1-s2.service"),
        format!("gw-game@{}.service", id.to_string().to_uppercase()),
        format!("gw-game@{}.service", id.simple()),
        format!("gw-game@{id}.service\n"),
        format!("gw-game@{id}.service.d"),
        format!("gw-game@{id}.socket"),
        format!("gw-game@{id}.service;x"),
        format!("xgw-game@{id}.service"),
        format!("gw-game@../{id}.service"),
        "gw-game@.service".to_owned(),
        "gw-game@a.service".to_owned(),
        "gw-steam@abc.service".to_owned(),
        "gameweaver-woven.service".to_owned(),
        "sshd.service".to_owned(),
    ];
    for unit in &hostile {
        assert!(!re.is_match(unit), "the rule accepts {unit:?}");
        assert!(instance_of_unit(unit).is_none(), "Woven parses {unit:?}");
    }

    // Only Woven's account, only the three verbs, and never a transient unit.
    assert!(rule.contains("subject.user !== \"gameweaver-woven\""));
    assert!(rule.contains("[\"start\", \"stop\", \"kill\"]"));
    assert!(rule.contains("indexOf(\"transient\") >= 0"));
    assert!(rule.contains("polkit.Result.NO;"));
    assert_eq!(
        rule.matches("polkit.Result.YES").count(),
        1,
        "one grant only"
    );
}

#[test]
fn the_game_unit_runs_as_the_game_user_without_access_to_woven_or_steam_state() {
    let unit = settings(&packaging("systemd/gw-game@.service"));
    assert_eq!(one(&unit, "User"), "gameweaver-game");
    assert_eq!(one(&unit, "Group"), "gameweaver-game");
    assert_eq!(one(&unit, "NoNewPrivileges"), "yes");
    assert_eq!(one(&unit, "ProtectSystem"), "strict");
    assert_eq!(one(&unit, "CapabilityBoundingSet"), "");
    assert_eq!(
        words(&unit, "ReadWritePaths"),
        ["/srv/gameweaver-woven/servers"]
    );
    let hidden = words(&unit, "InaccessiblePaths");
    for path in [
        "-/var/lib/gameweaver-woven",
        "-/var/lib/gameweaver-steam",
        "-/etc/gameweaver-woven",
    ] {
        assert!(
            hidden.iter().any(|h| h == path),
            "{path} is reachable by the game"
        );
    }
    // The game user does not share a group with Woven or SteamCMD through the unit.
    assert!(values(&unit, "SupplementaryGroups").is_empty());
}

#[test]
fn steamcmd_runs_as_its_own_account_and_never_as_the_game_user() {
    let unit = settings(&packaging("systemd/gw-steam@.service"));
    assert_eq!(one(&unit, "User"), "gameweaver-steam");
    assert_eq!(one(&unit, "Group"), "gameweaver-steam");
    assert_eq!(words(&unit, "SupplementaryGroups"), ["gameweaver-game"]);
    assert_eq!(one(&unit, "NoNewPrivileges"), "yes");
    let hidden = words(&unit, "InaccessiblePaths");
    for path in ["-/var/lib/gameweaver-woven", "-/etc/gameweaver-woven"] {
        assert!(
            hidden.iter().any(|h| h == path),
            "{path} is reachable by SteamCMD"
        );
    }

    // The runscript and SteamCMD trees are group-readable by the SteamCMD account only; the
    // game user is not in that group and the world has no access.
    let tmpfiles = packaging("linux/tmpfiles.d/gameweaver-steam.conf");
    for line in tmpfiles.lines().filter(|l| l.starts_with("d ")) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let (path, mode, owner, group) = (parts[1], parts[2], parts[3], parts[4]);
        assert!(
            owner == "gameweaver-steam" || owner == "gameweaver-woven",
            "{line}"
        );
        if path.ends_with("/runscripts") || path.ends_with("/steamcmd") {
            assert_eq!(group, "gameweaver-steam", "{line}");
            assert!(
                mode.ends_with('0'),
                "{path} is accessible to others: {mode}"
            );
        }
        assert_ne!(group, "gameweaver-game", "{line}");
    }
}

#[test]
fn woven_runs_as_its_own_account_with_a_private_state_directory() {
    let unit = settings(&packaging("systemd/gameweaver-woven.service"));
    assert_eq!(one(&unit, "User"), "gameweaver-woven");
    assert_ne!(one(&unit, "Group"), "gameweaver-game");
    assert_eq!(one(&unit, "StateDirectoryMode"), "0700");
    assert_eq!(one(&unit, "UMask"), "0077");
    // Backups live under the state directory, so the game user cannot read them.
    #[cfg(not(windows))]
    {
        let paths = gw_woven::paths::WovenPaths::linux_layout();
        assert!(
            paths
                .default_backups_root
                .starts_with("/var/lib/gameweaver-woven"),
            "{:?}",
            paths.default_backups_root
        );
    }
}

#[test]
fn the_game_and_steam_units_bound_resources_and_never_dump_core() {
    let game = settings(&packaging("systemd/gw-game@.service"));
    assert_eq!(one(&game, "MemoryMax"), "80%");
    assert_eq!(one(&game, "TasksMax"), "4096");
    assert_eq!(one(&game, "LimitNOFILE"), "65536");
    assert_eq!(one(&game, "LimitCORE"), "0");
    assert_eq!(one(&game, "OOMPolicy"), "continue");
    assert_eq!(one(&game, "CPUQuota"), "", "no CPU cap by default");
    assert_eq!(one(&game, "UMask"), "0007");

    let steam = settings(&packaging("systemd/gw-steam@.service"));
    assert_eq!(one(&steam, "MemoryMax"), "4G");
    assert_eq!(one(&steam, "TasksMax"), "512");
    assert_eq!(one(&steam, "RuntimeMaxSec"), "6h");
    assert_eq!(one(&steam, "LimitCORE"), "0");
}

#[test]
fn the_service_units_hold_no_capability_and_dump_no_core() {
    for file in [
        "systemd/gameweaver-server.service",
        "systemd/gameweaver-woven.service",
        "systemd/gw-game@.service",
        "systemd/gw-steam@.service",
    ] {
        let unit = settings(&packaging(file));
        assert_eq!(one(&unit, "CapabilityBoundingSet"), "", "{file}");
        assert_eq!(one(&unit, "AmbientCapabilities"), "", "{file}");
        assert_eq!(one(&unit, "NoNewPrivileges"), "yes", "{file}");
        assert_eq!(one(&unit, "LimitCORE"), "0", "{file}");
    }
    for file in [
        "systemd/gameweaver-server.service",
        "systemd/gameweaver-woven.service",
    ] {
        assert_eq!(one(&settings(&packaging(file)), "UMask"), "0077", "{file}");
    }
}

/// Woven gives `/run/gameweaver-woven` to the group of the game account and creates server
/// directories with the set-group-id bit; a unit that refuses either can run no game server.
#[test]
fn the_woven_unit_allows_the_calls_that_share_files_with_the_game_account() {
    let unit = settings(&packaging("systemd/gameweaver-woven.service"));
    assert_eq!(words(&unit, "SupplementaryGroups"), ["gameweaver-game"]);
    // Later filters win over earlier ones, and `@privileged` contains `@chown`.
    assert_eq!(
        values(&unit, "SystemCallFilter"),
        ["@system-service", "~@privileged", "@chown"]
    );
    assert_eq!(
        values(&unit, "RestrictSUIDSGID"),
        Vec::<&str>::new(),
        "it refuses mode 2770"
    );
}

/// Call groups that need a capability the game and `SteamCMD` units lack anyway are filtered;
/// groups that games and Wine use (privileged, resources, debug, CPU emulation) stay open.
#[test]
fn the_game_and_steam_syscall_filters_deny_only_capability_gated_groups() {
    for file in ["systemd/gw-game@.service", "systemd/gw-steam@.service"] {
        let unit = settings(&packaging(file));
        let mut denied = words(&unit, "SystemCallFilter");
        denied.sort();
        assert_eq!(
            denied,
            [
                "@module", "@mount", "@raw-io", "@reboot", "@swap", "~@clock"
            ]
            .map(str::to_owned),
            "{file}"
        );
        assert_eq!(one(&unit, "SystemCallErrorNumber"), "EPERM", "{file}");
    }
}
