//! The helper's systemd template unit and polkit rules. A change that widens the grant (another
//! verb, unit or account, transient units) or drops a unit directive fails here; the real
//! polkit decisions are proven on a Linux host (ADR 0003, ADR 0004).
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::Path;

fn packaging(path: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging");
    fs::read_to_string(root.join(path)).unwrap()
}

fn settings(unit: &str) -> Vec<(String, String)> {
    unit.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

#[test]
fn the_unit_is_a_root_oneshot_without_install_section() {
    let unit = packaging("systemd/gameweaver-update@.service");
    let settings = settings(&unit);
    let get = |key: &str| {
        settings
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(get("Type"), ["oneshot"]);
    assert_eq!(
        get("ExecStart"),
        ["/opt/gameweaver/libexec/gw-update-helper run --component %i"]
    );
    assert_eq!(get("TimeoutStartSec"), ["infinity"]);
    for key in ["NoNewPrivileges", "ProtectHome", "PrivateTmp"] {
        assert_eq!(get(key), ["yes"], "{key}");
    }
    assert!(get("User").is_empty(), "the helper runs as root");
    assert!(
        !unit.contains("[Install]"),
        "never started by systemd on its own"
    );
}

fn check_rule(file: &str, unit: &str, account: &str, other_unit: &str) {
    let rule = packaging(&format!("linux/polkit/{file}"));
    assert!(rule.contains("action.id !== \"org.freedesktop.systemd1.manage-units\""));
    assert!(rule.contains(&format!("subject.user !== \"{account}\")")));
    assert!(rule.contains(&format!(
        "action.lookup(\"unit\") === \"{unit}\" && action.lookup(\"verb\") === \"start\""
    )));
    assert!(!rule.contains(other_unit), "{file} names {other_unit}");
    assert!(rule.contains("message.indexOf(\"transient\") >= 0"));
    assert_eq!(rule.matches("polkit.Result.YES").count(), 1, "{file}");
    for verb in ["\"stop\"", "\"restart\"", "\"kill\"", "\"reload\""] {
        assert!(!rule.contains(verb), "{file} grants {verb}");
    }
    assert!(
        !rule.contains("RegExp") && !rule.contains(".test("),
        "exact names only"
    );
}

#[test]
fn each_rule_grants_start_of_one_instance_to_one_account() {
    check_rule(
        "60-gameweaver-update-server.rules",
        "gameweaver-update@server.service",
        "gameweaver",
        "gameweaver-update@woven.service",
    );
    check_rule(
        "60-gameweaver-update-woven.rules",
        "gameweaver-update@woven.service",
        "gameweaver-woven",
        "gameweaver-update@server.service",
    );
}

/// The helper runs as root, so its unit drops what the helper and the package scripts never use:
/// the network, the kernel interfaces and every capability outside the set below.
#[test]
fn the_unit_is_confined_to_what_the_helper_and_package_scripts_need() {
    let unit = packaging("systemd/gameweaver-update@.service");
    let settings = settings(&unit);
    let get = |key: &str| {
        settings
            .iter()
            .filter(|(k, _)| k == key)
            .flat_map(|(_, v)| v.split_whitespace())
            .collect::<Vec<_>>()
    };
    for key in [
        "ProtectKernelTunables",
        "ProtectKernelModules",
        "ProtectKernelLogs",
        "ProtectControlGroups",
        "ProtectClock",
        "ProtectHostname",
        "PrivateDevices",
        "RestrictRealtime",
        "LockPersonality",
    ] {
        assert_eq!(get(key), ["yes"], "{key}");
    }
    assert_eq!(get("SystemCallArchitectures"), ["native"]);
    assert_eq!(
        get("IPAddressDeny"),
        ["any"],
        "the helper has no network use"
    );
    assert_eq!(
        get("RestrictAddressFamilies"),
        ["AF_UNIX", "AF_NETLINK"],
        "no Internet sockets"
    );
    let caps = get("CapabilityBoundingSet");
    assert!(
        !caps.is_empty(),
        "an empty set would stop the package scripts"
    );
    for cap in [
        "CAP_SYS_ADMIN",
        "CAP_SYS_PTRACE",
        "CAP_SYS_MODULE",
        "CAP_SYS_RAWIO",
        "CAP_SYS_TIME",
        "CAP_SYS_BOOT",
        "CAP_NET_ADMIN",
        "CAP_NET_RAW",
        "CAP_NET_BIND_SERVICE",
        "CAP_BPF",
        "CAP_MKNOD",
        "CAP_SYSLOG",
        "CAP_IPC_LOCK",
        "CAP_LINUX_IMMUTABLE",
        "CAP_MAC_ADMIN",
        "CAP_MAC_OVERRIDE",
    ] {
        assert!(
            !caps.contains(&cap),
            "{cap} must stay out of the bounding set"
        );
    }
    for cap in [
        "CAP_CHOWN",
        "CAP_DAC_OVERRIDE",
        "CAP_FOWNER",
        "CAP_SETUID",
        "CAP_SETGID",
    ] {
        assert!(
            caps.contains(&cap),
            "{cap} is needed to replace and own files"
        );
    }
}
