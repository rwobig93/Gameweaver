#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use gw_common::fs_meta::FileOwner;
use gw_common::hash::{HashAlgorithm, Hasher};
use gw_common::paths::Confined;
use gw_protocol::files::FileKind;

use super::*;

struct Fixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    outside: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("server");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"host secret").unwrap();
        Self {
            _dir: dir,
            root,
            outside,
        }
    }

    fn confined(&self) -> Confined {
        Confined::open_root(&self.root).unwrap()
    }

    fn me(&self) -> TrustedOwners {
        let probe = self.root.join(".owner-probe");
        fs::write(&probe, b"").unwrap();
        let owner = gw_common::fs_meta::owner(&fs::File::open(&probe).unwrap()).unwrap();
        fs::remove_file(&probe).unwrap();
        TrustedOwners::new(vec![owner])
    }
}

fn other_owner() -> FileOwner {
    #[cfg(unix)]
    {
        FileOwner::from_uid(rustix::process::geteuid().as_raw().wrapping_add(1))
    }
    #[cfg(windows)]
    {
        FileOwner::from_sid("S-1-5-21-1-2-3-4242").unwrap()
    }
}

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Hasher::new(HashAlgorithm::Sha256);
    hasher.update(bytes);
    hasher.finalize().to_hex()
}

/// Creates a symlink to a file, or returns false where the OS refuses (Windows without the
/// symlink privilege or Developer Mode).
fn symlink_file(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(1314) => {
                eprintln!("SKIPPED: creating symlinks needs a privilege on this host");
                false
            }
            Err(e) => panic!("symlink_file: {e}"),
        }
    }
}

#[test]
fn traversal_and_absolute_paths_are_refused_everywhere() {
    let fx = Fixture::new();
    let c = fx.confined();
    let owners = fx.me();
    let absolute = fx.outside.join("secret.txt").display().to_string();
    for bad in [
        "../../etc/passwd",
        "../outside/secret.txt",
        "/etc/passwd",
        absolute.as_str(),
        "C:\\Windows\\win.ini",
        "\\\\server\\share\\x",
        "a/../../outside",
        "file.txt:stream",
        "CON",
    ] {
        let code = |r: Result<(), CommandError>| r.unwrap_err().code;
        assert_eq!(code(list(&c, bad).map(drop)), "invalid_path", "{bad}");
        assert_eq!(
            code(open_for_read(&c, &owners, bad, u64::MAX).map(drop)),
            "invalid_path",
            "{bad}"
        );
        let rule = WriteRule {
            expected_modified_at: None,
            overwrite: true,
        };
        assert_eq!(code(check_write(&c, bad, rule)), "invalid_path", "{bad}");
        assert_eq!(code(delete(&c, bad, true)), "invalid_path", "{bad}");
        assert_eq!(code(rename(&c, bad, "x")), "invalid_path", "{bad}");
        assert_eq!(code(rename(&c, "x", bad)), "invalid_path", "{bad}");
        assert_eq!(code(mkdir(&c, bad)), "invalid_path", "{bad}");
    }
    assert_eq!(
        fs::read(fx.outside.join("secret.txt")).unwrap(),
        b"host secret"
    );
}

#[test]
fn listing_reports_kinds_sizes_and_times_without_following_links() {
    let fx = Fixture::new();
    fs::create_dir_all(fx.root.join("world")).unwrap();
    fs::write(fx.root.join("server.properties"), b"motd=hi\n").unwrap();
    let c = fx.confined();
    let listing = list(&c, "").unwrap();
    assert!(!listing.truncated);
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["server.properties", "world"]);
    let file = &listing.entries[0];
    assert_eq!(file.kind, FileKind::File);
    assert_eq!(file.size_bytes, 8);
    assert!(file.modified_at.is_some_and(|t| t > 0));
    assert_eq!(listing.entries[1].kind, FileKind::Dir);
    assert_eq!(listing.entries[1].size_bytes, 0);
    assert_eq!(list(&c, "world").unwrap().entries, []);
    assert_eq!(list(&c, "missing").unwrap_err().code, codes::NOT_FOUND);
    assert_eq!(
        list(&c, "server.properties").unwrap_err().code,
        codes::NOT_A_DIRECTORY
    );
}

#[test]
fn a_symlink_out_of_the_root_is_listed_but_not_readable() {
    let fx = Fixture::new();
    if !symlink_file(&fx.outside.join("secret.txt"), &fx.root.join("leak.txt")) {
        return;
    }
    let c = fx.confined();
    let listing = list(&c, "").unwrap();
    let entry = listing
        .entries
        .iter()
        .find(|e| e.name == "leak.txt")
        .unwrap();
    assert_eq!(entry.kind, FileKind::Link);
    let owners = fx.me();
    let error = open_for_read(&c, &owners, "leak.txt", u64::MAX).unwrap_err();
    assert_eq!(error.code, "untrusted_file");
    // Writing through the link is refused as well, and deleting removes only the link.
    let rule = WriteRule {
        expected_modified_at: None,
        overwrite: true,
    };
    assert_eq!(
        check_write(&c, "leak.txt", rule).unwrap_err().code,
        "link_refused"
    );
    delete(&c, "leak.txt", false).unwrap();
    assert_eq!(
        fs::read(fx.outside.join("secret.txt")).unwrap(),
        b"host secret"
    );
}

#[cfg(windows)]
#[test]
fn a_junction_out_of_the_root_is_listed_but_never_entered() {
    let fx = Fixture::new();
    crate::test_support::dir_link(&fx.outside, &fx.root.join("j"));
    let c = fx.confined();
    let entry = list(&c, "")
        .unwrap()
        .entries
        .into_iter()
        .find(|e| e.name == "j")
        .unwrap();
    assert_eq!(entry.kind, FileKind::Link);
    assert_eq!(list(&c, "j").unwrap_err().code, "link_refused");
    let owners = fx.me();
    assert!(open_for_read(&c, &owners, "j/secret.txt", u64::MAX).is_err());
    assert!(mkdir(&c, "j/new").is_err());
    delete(&c, "j", true).unwrap();
    assert_eq!(
        fs::read(fx.outside.join("secret.txt")).unwrap(),
        b"host secret"
    );
}

#[test]
fn a_hard_linked_file_is_untrusted() {
    let fx = Fixture::new();
    fs::hard_link(fx.outside.join("secret.txt"), fx.root.join("planted.txt")).unwrap();
    let c = fx.confined();
    let owners = fx.me();
    let error = open_for_read(&c, &owners, "planted.txt", u64::MAX).unwrap_err();
    assert_eq!(error.code, "untrusted_file");
    assert!(!error.message.contains("host secret"));
}

#[cfg(windows)]
#[test]
fn a_deduplicated_file_is_listed_and_deletable_but_not_read() {
    let fx = Fixture::new();
    let file = fx.root.join("world.db");
    fs::write(&file, b"saved").unwrap();
    gw_common::fs_meta::set_reparse_tag(&file, 0x8000_0013).unwrap();
    let c = fx.confined();
    let error = open_for_read(&c, &fx.me(), "world.db", u64::MAX).unwrap_err();
    assert_eq!(error.code, "untrusted_file");
    assert!(
        error.message.contains("deduplicated by Windows") && !error.message.contains("link"),
        "{}",
        error.message
    );
    assert_eq!(list(&c, "").unwrap().entries[0].kind, FileKind::File);
    delete(&c, "world.db", false).unwrap();
    assert_eq!(list(&c, "").unwrap().entries, []);
}

#[test]
fn reads_accept_any_trusted_owner_and_refuse_others() {
    let fx = Fixture::new();
    fs::write(fx.root.join("a.txt"), b"hello").unwrap();
    let c = fx.confined();
    let mine = fx.me();
    let opened = open_for_read(&c, &mine, "a.txt", 5).unwrap();
    assert_eq!(opened.size, 5);
    let mut text = String::new();
    { opened.file }.read_to_string(&mut text).unwrap();
    assert_eq!(text, "hello");
    // Another trusted owner listed first does not hide this one.
    let both = TrustedOwners::new(vec![other_owner(), mine.owners[0].clone()]);
    assert!(open_for_read(&c, &both, "a.txt", 5).is_ok());
    let foreign = TrustedOwners::new(vec![other_owner()]);
    assert_eq!(
        open_for_read(&c, &foreign, "a.txt", 5).unwrap_err().code,
        "untrusted_file"
    );
    assert_eq!(
        open_for_read(&c, &mine, "a.txt", 4).unwrap_err().code,
        codes::FILE_TOO_LARGE
    );
}

#[test]
fn a_stale_modification_time_refuses_the_write() {
    let fx = Fixture::new();
    fs::write(fx.root.join("cfg.ini"), b"a=1\n").unwrap();
    let c = fx.confined();
    let now = modified_at(&c, "cfg.ini").unwrap();
    let rule = |expected| WriteRule {
        expected_modified_at: expected,
        overwrite: false,
    };
    check_write(&c, "cfg.ini", rule(Some(now))).unwrap();
    assert_eq!(
        check_write(&c, "cfg.ini", rule(Some(now - 1000)))
            .unwrap_err()
            .code,
        codes::STALE_FILE
    );
    assert_eq!(
        check_write(&c, "gone.ini", rule(Some(now)))
            .unwrap_err()
            .code,
        codes::STALE_FILE
    );
    assert_eq!(
        check_write(&c, "cfg.ini", rule(None)).unwrap_err().code,
        "exists"
    );
    check_write(&c, "new.ini", rule(None)).unwrap();
    assert_eq!(
        check_write(&c, "no/such/dir.ini", rule(None))
            .unwrap_err()
            .code,
        codes::NOT_FOUND
    );
}

#[test]
fn a_write_is_verified_atomic_and_never_executable() {
    let fx = Fixture::new();
    let c = fx.confined();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(fx.root.join("start.sh"), b"old").unwrap();
        fs::set_permissions(fx.root.join("start.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(windows)]
    fs::write(fx.root.join("start.sh"), b"old").unwrap();
    let body = b"#!/bin/sh\necho new\n";
    let mut file = begin_write(&c, "start.sh", &sha256(body)).unwrap();
    file.write_all(body).unwrap();
    file.commit().unwrap();
    assert_eq!(fs::read(fx.root.join("start.sh")).unwrap(), body);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(fx.root.join("start.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0, "{mode:o}");
    }
    // Content that does not match the announced digest never replaces the file.
    let mut wrong = begin_write(&c, "start.sh", &sha256(b"other")).unwrap();
    wrong.write_all(b"tampered").unwrap();
    assert_eq!(fs::read(fx.root.join("start.sh")).unwrap(), body);
    assert_eq!(fs_error(&wrong.commit().unwrap_err()).code, "hash_mismatch");
    assert_eq!(fs::read(fx.root.join("start.sh")).unwrap(), body);
    assert_eq!(
        list(&c, "").unwrap().entries.len(),
        1,
        "no temporary files left"
    );
}

#[test]
fn delete_rename_and_mkdir_keep_to_their_rules() {
    let fx = Fixture::new();
    let c = fx.confined();
    mkdir(&c, "a/b").unwrap();
    mkdir(&c, "a/b").unwrap();
    fs::write(fx.root.join("a/b/f.txt"), b"x").unwrap();
    assert_eq!(mkdir(&c, "a/b/f.txt").unwrap_err().code, "exists");
    assert_eq!(
        delete(&c, "a", false).unwrap_err().code,
        codes::DIRECTORY_NOT_EMPTY
    );
    assert_eq!(
        rename(&c, "a", "a/b/c").unwrap_err().code,
        codes::INVALID_MOVE
    );
    assert_eq!(rename(&c, "a/b/f.txt", "a/b").unwrap_err().code, "exists");
    assert_eq!(
        rename(&c, "missing", "x").unwrap_err().code,
        codes::NOT_FOUND
    );
    assert_eq!(
        rename(&c, "a/b/f.txt", "z/f.txt").unwrap_err().code,
        codes::NOT_FOUND
    );
    rename(&c, "a/b/f.txt", "g.txt").unwrap();
    assert_eq!(fs::read(fx.root.join("g.txt")).unwrap(), b"x");
    assert_eq!(
        delete(&c, "missing", true).unwrap_err().code,
        codes::NOT_FOUND
    );
    delete(&c, "a", true).unwrap();
    delete(&c, "g.txt", false).unwrap();
    assert_eq!(list(&c, "").unwrap().entries, []);
}

#[cfg(unix)]
#[test]
fn names_that_break_the_path_rules_are_skipped() {
    let fx = Fixture::new();
    fs::write(fx.root.join("ok.txt"), b"").unwrap();
    fs::write(fx.root.join("bad:name"), b"").unwrap();
    fs::write(fx.root.join("trailing."), b"").unwrap();
    let listing = list(&fx.confined(), "").unwrap();
    assert_eq!(listing.skipped, 2);
    assert_eq!(listing.entries.len(), 1);
}

#[test]
fn a_huge_directory_is_truncated_within_the_list_limit() {
    let fx = Fixture::new();
    for i in 0..(MAX_LIST_ITEMS + 5) {
        fs::write(fx.root.join(format!("f{i:05}")), b"").unwrap();
    }
    let listing = list(&fx.confined(), "").unwrap();
    assert!(listing.truncated);
    assert_eq!(listing.entries.len(), MAX_LIST_ITEMS);
    gw_protocol::files::validate_entries(&listing.entries).unwrap();
}

mod scan_tests {
    use super::*;
    use gw_protocol::discovery::DiscoveredFormat;

    fn write(fx: &Fixture, rel: &str, bytes: &[u8]) {
        let path = fx.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_scan_lists_executables_and_configs_with_their_formats() {
        let fx = Fixture::new();
        write(&fx, "MyGameServer.exe", b"MZ");
        write(&fx, "start.sh", b"#!/bin/sh\n");
        write(&fx, "Config/server.ini", b"[Server]\nName=x\n");
        write(&fx, "settings.json", b"{\"a\":1}");
        write(&fx, "assets/deep/atlas.json", b"{}");
        write(&fx, "readme.txt", b"hi");
        write(&fx, ".gameweaver/state.json", b"{}");
        let found = scan::scan(&fx.confined(), &fx.me()).unwrap();
        let paths: Vec<&str> = found.files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"MyGameServer.exe"), "{paths:?}");
        assert!(paths.contains(&"start.sh"), "{paths:?}");
        assert!(paths.contains(&"Config/server.ini"), "{paths:?}");
        assert!(paths.contains(&"settings.json"), "{paths:?}");
        assert!(!paths.contains(&"assets/deep/atlas.json"), "{paths:?}");
        assert!(!paths.contains(&"readme.txt"), "{paths:?}");
        assert!(
            !paths.iter().any(|p| p.starts_with(".gameweaver")),
            "{paths:?}"
        );
        let ini = found
            .files
            .iter()
            .find(|f| f.path == "Config/server.ini")
            .unwrap();
        assert_eq!(ini.format, DiscoveredFormat::Ini);
    }

    #[test]
    fn files_of_an_untrusted_owner_are_counted_not_read() {
        let fx = Fixture::new();
        write(&fx, "server.cfg", b"a=b\n");
        let foreign = TrustedOwners::new(vec![other_owner()]);
        let found = scan::scan(&fx.confined(), &foreign).unwrap();
        assert_eq!(found.files, Vec::new());
        assert_eq!(found.skipped, 1);
    }

    #[test]
    fn a_large_config_is_not_a_candidate() {
        let fx = Fixture::new();
        let big = vec![b'a'; usize::try_from(scan::MAX_CONFIG_BYTES).unwrap() + 1];
        write(&fx, "server.json", &big);
        let found = scan::scan(&fx.confined(), &fx.me()).unwrap();
        assert_eq!(found.files, Vec::new());
    }
}
