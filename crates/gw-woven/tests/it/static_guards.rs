//! Source-scan guards over the production code of Woven and the shim.
//!
//! Each guard lists the files that may use a dangerous construct, with the reason. A new file
//! that uses one fails the guard; an allowlist entry that no longer matches fails too, so the
//! lists cannot rot. Add an entry only with a justification next to it.
//!
//! The scanner skips comment lines, test files (`tests.rs`, `tests/`, `fake.rs`,
//! `owner_check.rs`) and everything after an inline `#[cfg(test)] mod name { ... }`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::assert_is_empty,
    clippy::err_expect,
    clippy::match_wild_err_arm
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// One production source file: its path relative to the crate and its scannable lines.
struct Source {
    path: String,
    lines: Vec<(usize, String)>,
}

fn crate_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join(name)
}

fn is_test_file(path: &Path) -> bool {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    stem == "tests"
        || stem.ends_with("_tests")
        || matches!(stem, "fake" | "owner_check" | "test_game")
        || path
            .components()
            .any(|c| c.as_os_str() == "tests" || c.as_os_str() == "support")
}

/// The lines of `text` that are production code: comment lines are dropped and scanning stops
/// at an inline test module (a `#[cfg(test)]` item that is a `mod` with a body).
fn production_lines(text: &str) -> Vec<(usize, String)> {
    let all: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < all.len() {
        let trimmed = all[index].trim();
        if trimmed == "#[cfg(test)]" {
            let mut next = index + 1;
            while next < all.len() && all[next].trim().starts_with("#[") {
                next += 1;
            }
            let item = all.get(next).map_or("", |l| l.trim());
            let is_mod = item.starts_with("mod ") || item.starts_with("pub mod ");
            if is_mod && !item.ends_with(';') {
                break;
            }
            index = next + 1;
            continue;
        }
        if !trimmed.starts_with("//") {
            out.push((index + 1, all[index].to_owned()));
        }
        index += 1;
    }
    out
}

fn collect(dir: &Path, root: &Path, out: &mut Vec<Source>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect(&path, root, out);
        } else if path.extension().is_some_and(|e| e == "rs") && !is_test_file(&path) {
            let text = fs::read_to_string(&path).unwrap();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push(Source {
                path: rel,
                lines: production_lines(&text),
            });
        }
    }
}

fn sources(krate: &str) -> Vec<Source> {
    let root = crate_dir(krate);
    let mut out = Vec::new();
    collect(&root.join("src"), &root, &mut out);
    assert!(out.len() > 5, "found no sources of {krate}");
    out
}

/// A guard: which files hit `forbidden`, compared with the allowlist of `(file, reason)`.
fn check_each(
    guard: &str,
    sources: &[Source],
    forbidden: impl Fn(&Source) -> Vec<(usize, String)>,
    allowed: &[(&str, &str)],
) {
    let allow: BTreeSet<&str> = allowed.iter().map(|(file, _)| *file).collect();
    assert!(
        allowed.iter().all(|(_, why)| why.len() > 12),
        "{guard}: every allowlist entry needs a justification"
    );
    let mut hits = BTreeSet::new();
    let mut unlisted = Vec::new();
    for source in sources {
        for (number, line) in forbidden(source) {
            hits.insert(source.path.as_str());
            if !allow.contains(source.path.as_str()) {
                unlisted.push(format!("{}:{number}: {}", source.path, line.trim()));
            }
        }
    }
    assert!(
        unlisted.is_empty(),
        "{guard}: forbidden pattern outside the allowlist:\n{}",
        unlisted.join("\n")
    );
    let stale: Vec<_> = allow.difference(&hits).collect();
    assert!(
        stale.is_empty(),
        "{guard}: allowlist entries without a match (remove them): {stale:?}"
    );
}

/// [`check_each`] for a guard that looks at one line at a time.
fn check(
    guard: &str,
    sources: &[Source],
    forbidden: impl Fn(&str) -> bool,
    allowed: &[(&str, &str)],
) {
    check_each(
        guard,
        sources,
        |source| {
            source
                .lines
                .iter()
                .filter(|(_, line)| forbidden(line))
                .cloned()
                .collect()
        },
        allowed,
    );
}
// ---------------------------------------------------------------------------------------------
// Patterns

/// Ambient filesystem access (`std::fs`, `tokio::fs`) instead of `gw_common::paths::Confined`.
fn ambient_fs(line: &str) -> bool {
    line.contains("std::fs")
        || line.contains("tokio::fs")
        || (line.contains("use std::{") && line.contains("fs"))
        || (line.contains("use std::{") && line.contains("fs,"))
}

/// Process creation. A name that merely ends in `Command` (such as `NewCommand::new(`) is not one.
fn spawns_process(line: &str) -> bool {
    line.match_indices("Command::new(").any(|(at, _)| {
        !line[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// The checker program: no service may name it, so none can run it.
fn names_the_checker(line: &str) -> bool {
    line.contains("gw-verify") || line.contains("gw_verify")
}

/// A shell as a program or a shell command line.
fn names_a_shell(line: &str) -> bool {
    // Comparing a file extension is not naming a program.
    if line.contains("== Some(\"sh\")") {
        return false;
    }
    [
        "\"sh\"",
        "\"/bin/sh\"",
        "\"/bin/bash\"",
        "\"bash -c\"",
        "\"cmd /c\"",
        "\"cmd.exe /c\"",
    ]
    .iter()
    .any(|needle| line.contains(needle))
        || line.contains(".arg(\"-c\")")
        || line.contains(".arg(\"/c\")")
}

const FORMATTERS: [&str; 12] = [
    "tracing::",
    "info!",
    "warn!",
    "debug!",
    "error!",
    "trace!",
    "println!",
    "eprintln!",
    "format!",
    "write!",
    "writeln!",
    "dbg!",
];

/// Statements that read a `Sensitive` value and format in the same statement. A statement is
/// approximated by the line and the three before it.
fn exposes_into_a_format(source: &Source) -> Vec<(usize, String)> {
    let mut hits = Vec::new();
    for (position, (number, line)) in source.lines.iter().enumerate() {
        if !line.contains("expose()") {
            continue;
        }
        let from = position.saturating_sub(3);
        let window: Vec<&str> = source.lines[from..=position]
            .iter()
            .map(|(_, l)| l.as_str())
            .collect();
        let current = window.len() - 1;
        let statement_start = (0..current)
            .rev()
            .find(|&i| {
                let end = window[i].trim_end();
                end.ends_with(';') || end.ends_with('{') || end.ends_with('}')
            })
            .map_or(0, |i| i + 1);
        let statement = window[statement_start..].join(" ");
        if FORMATTERS.iter().any(|f| statement.contains(f)) {
            hits.push((*number, line.trim().to_owned()));
        }
    }
    hits
}

// ---------------------------------------------------------------------------------------------
// Guards

#[test]
fn filesystem_access_goes_through_confined_paths_except_where_listed() {
    check(
        "std::fs",
        &sources("gw-woven"),
        ambient_fs,
        &[
            (
                "src/backup/create.rs",
                "reads server files through untrusted handles opened by Confined; std::fs only for the archive in backups_root, a Woven-owned directory",
            ),
            (
                "src/backup/mod.rs",
                "Woven-owned backups_root and staging directories",
            ),
            (
                "src/backup/restore.rs",
                "Woven-owned staging and the swap of the server directory after Confined extraction",
            ),
            (
                "src/config.rs",
                "reads woven.toml, an administrator-owned file",
            ),
            (
                "src/conn/client.rs",
                "Woven-owned identity and server.toml files",
            ),
            (
                "src/conn/enroll.rs",
                "Woven-owned identity files written at enrollment",
            ),
            (
                "src/exec/handlers/files.rs",
                "Confined root of the server directory is opened here; transfers stream through handles Confined returned",
            ),
            (
                "src/exec/handlers/logs.rs",
                "reads log files through handles from Confined::open_read_untrusted",
            ),
            (
                "src/files/mod.rs",
                "wraps handles from Confined; type names only",
            ),
            (
                "src/files/scan.rs",
                "reads permission bits of handles from TrustedOwners::open; type names only",
            ),
            (
                "src/install/download.rs",
                "writes the resumable download into Woven-owned staging",
            ),
            (
                "src/install/manual.rs",
                "Woven-owned staging and the move into the server directory after safe extraction",
            ),
            (
                "src/inventory.rs",
                "reads OS release files (/etc/os-release, /proc)",
            ),
            (
                "src/keystore.rs",
                "Woven-owned identity and key files with owner checks",
            ),
            (
                "src/keystore_windows_ffi.rs",
                "Woven-owned key files on Windows",
            ),
            (
                "src/mods.rs",
                "Woven-owned staging; placement into the server directory goes through Confined",
            ),
            ("src/reconcile.rs", "reads a Woven-owned marker"),
            (
                "src/runtime/ipc_auth.rs",
                "reads /proc/<pid>/cgroup with a size cap",
            ),
            (
                "src/runtime/ipc_server.rs",
                "creates the Woven-owned socket directory and checks its ownership",
            ),
            (
                "src/runtime/isolation_linux.rs",
                "Woven-owned unit environment, runscript and ownership repair under paths Woven created",
            ),
            (
                "src/runtime/isolation_windows.rs",
                "Woven-owned task files and ACL repair under paths Woven created",
            ),
            (
                "src/runtime/isolation_windows_ffi.rs",
                "Woven-owned files opened for ACL changes",
            ),
            ("src/runtime/readiness.rs", "reads /proc/net socket tables"),
            ("src/service/mod.rs", "Woven-owned service files"),
            ("src/service/windows.rs", "Woven-owned service files"),
            (
                "src/steamcmd/bootstrap.rs",
                "pinned SteamCMD bootstrap into the Woven-owned SteamCMD tree",
            ),
            (
                "src/steamcmd/client.rs",
                "opens the published library to Woven: modes only, by the SteamCMD account in its own folder",
            ),
            (
                "src/steamcmd/relay.rs",
                "Woven-owned runscript and socket files",
            ),
            ("src/steamcmd/runner.rs", "Woven-owned runscript directory"),
            (
                "src/update.rs",
                "Woven-owned state-directory files with fixed names: the update status, the restore ledger and the database restore",
            ),
        ],
    );
}

#[test]
fn processes_start_only_in_the_audited_launchers() {
    check(
        "Command::new",
        &sources("gw-woven"),
        spawns_process,
        &[
            (
                "src/install/requirements.rs",
                "runs the configured Java executable with a fixed -version argument",
            ),
            (
                "src/metrics_server.rs",
                "runs the fixed systemctl program for unit counters, no untrusted arguments",
            ),
            (
                "src/runtime/isolation_linux.rs",
                "launches the isolation program (systemctl/systemd-run) with argv built by the launcher, never a shell",
            ),
            (
                "src/service/systemd.rs",
                "runs systemctl with fixed arguments for Woven's own unit",
            ),
            (
                "src/steamcmd/relay.rs",
                "runs the SteamCMD binary with the private runscript",
            ),
            (
                "src/test_support.rs",
                "compiled for unit tests only: creates a junction, which has no function in std",
            ),
        ],
    );
}

#[test]
fn the_shim_spawns_only_the_game() {
    check(
        "gw-shim Command::new",
        &sources("gw-shim"),
        spawns_process,
        &[(
            "src/supervisor.rs",
            "spawns the game executable with an argv list; the only game spawn",
        )],
    );
}

#[test]
fn the_server_and_the_update_helper_start_only_the_audited_programs() {
    check(
        "gw-server Command::new",
        &sources("gw-server"),
        spawns_process,
        &[
            (
                "src/service/windows.rs",
                "runs the update helper to register its Windows service, with fixed arguments",
            ),
            (
                "src/updates/pg_tools.rs",
                "runs the PostgreSQL client tools found in owner-checked directories, with a cleared environment and an argument list",
            ),
        ],
    );
    check(
        "gw-update-helper Command::new",
        &sources("gw-update-helper"),
        spawns_process,
        &[
            (
                "src/launch.rs",
                "starts the component's update unit through the fixed systemctl program",
            ),
            (
                "src/platform.rs",
                "runs systemctl and the package manager with argv lists built by the helper, never a shell",
            ),
            (
                "src/service_windows.rs",
                "runs sc.exe for the service DACL and the verified installer",
            ),
        ],
    );
}

#[test]
fn neither_the_server_nor_the_update_helper_can_run_the_checker() {
    check(
        "checker named in gw-server",
        &sources("gw-server"),
        names_the_checker,
        &[],
    );
    check(
        "checker named in gw-update-helper",
        &sources("gw-update-helper"),
        names_the_checker,
        &[],
    );
}

#[test]
fn no_shell_is_named_as_a_program_or_command_line() {
    check(
        "shell literal (woven)",
        &sources("gw-woven"),
        names_a_shell,
        &[],
    );
    check(
        "shell literal (shim)",
        &sources("gw-shim"),
        names_a_shell,
        &[],
    );
}

#[test]
fn secrets_are_never_exposed_into_a_format_or_log_macro() {
    check_each(
        "expose() in a format (woven)",
        &sources("gw-woven"),
        exposes_into_a_format,
        &[(
            "src/steamcmd/runner.rs",
            "writes the login line into the private runscript file; the text goes to that file only, never to a log or argv",
        )],
    );
    check_each(
        "expose() in a format (shim)",
        &sources("gw-shim"),
        exposes_into_a_format,
        &[],
    );
}

/// `Debug` on `Sensitive` must stay a fixed text: no field access and no `expose`.
#[test]
fn the_sensitive_wrappers_redact_debug_and_display() {
    for (krate, file) in [
        ("gw-protocol", "src/command.rs"),
        ("gw-woven", "src/logging.rs"),
    ] {
        let text = fs::read_to_string(crate_dir(krate).join(file)).unwrap();
        let mut seen = 0;
        for (position, _) in text.match_indices("for Sensitive<T> {") {
            let head = &text[..position];
            let impl_line = head.rsplit('\n').next().unwrap_or("");
            if !(impl_line.contains("fmt::Debug") || impl_line.contains("fmt::Display")) {
                continue;
            }
            seen += 1;
            let body = text[position..].split("\n}\n").next().unwrap();
            assert!(
                !body.contains("self.0") && !body.contains("expose"),
                "{krate}/{file}: a Sensitive formatter reads the value:\n{body}"
            );
        }
        assert!(seen >= 1, "{krate}/{file}: no Sensitive formatter found");
    }
}

// ---------------------------------------------------------------------------------------------
// The scanner itself: each guard must be able to fail.

fn planted(text: &str) -> Vec<Source> {
    vec![Source {
        path: "src/planted.rs".into(),
        lines: production_lines(text),
    }]
}

fn fails(guard: impl FnOnce() + std::panic::UnwindSafe) -> bool {
    std::panic::catch_unwind(guard).is_err()
}

#[test]
fn a_planted_pattern_fails_each_guard() {
    assert!(fails(|| check(
        "fs",
        &planted("let _ = std::fs::read(p);"),
        ambient_fs,
        &[]
    )));
    assert!(fails(|| check(
        "fs",
        &planted("use tokio::fs::File;"),
        ambient_fs,
        &[]
    )));
    assert!(fails(|| check(
        "fs",
        &planted("use std::{fs, io};"),
        ambient_fs,
        &[]
    )));
    assert!(fails(|| check(
        "spawn",
        &planted("let c = Command::new(p);"),
        spawns_process,
        &[]
    )));
    assert!(fails(|| check(
        "spawn",
        &planted("tokio::process::Command::new(p)"),
        spawns_process,
        &[]
    )));
    assert!(fails(|| check(
        "checker",
        &planted("Command::new(dir.join(\"gw-verify\"))"),
        names_the_checker,
        &[]
    )));
    check(
        "spawn",
        &planted("let c = NewCommand::new(host, kind);"),
        spawns_process,
        &[],
    );
    assert!(fails(|| check(
        "shell",
        &planted("Command::new(\"sh\")"),
        names_a_shell,
        &[]
    )));
    assert!(fails(|| check(
        "shell",
        &planted("cmd.arg(\"/c\")"),
        names_a_shell,
        &[]
    )));
    assert!(fails(|| check(
        "shell",
        &planted("let s = \"cmd /c\";"),
        names_a_shell,
        &[]
    )));
    let leak = planted("tracing::info!(\n    secret = %code.expose(),\n);");
    assert!(!exposes_into_a_format(&leak[0]).is_empty());
    let leak = planted("let text = format!(\"{}\", password.expose());");
    assert!(!exposes_into_a_format(&leak[0]).is_empty());
}

#[test]
fn clean_code_comments_and_test_modules_pass() {
    let text = "// std::fs and Command::new(\"sh\") in a comment\nlet x = 1;\n#[cfg(test)]\nmod tests {\n    use std::fs;\n    fn t() { Command::new(\"sh\"); }\n}\n";
    check("fs", &planted(text), ambient_fs, &[]);
    check("spawn", &planted(text), spawns_process, &[]);
    check("shell", &planted(text), names_a_shell, &[]);
    let safe = planted("let n = secret.expose().len();\nlet y = 2;");
    assert!(exposes_into_a_format(&safe[0]).is_empty());
    assert!(fails(|| check(
        "fs",
        &planted("let x = 1;"),
        ambient_fs,
        &[("src/planted.rs", "a stale entry without a match")]
    )));
}
