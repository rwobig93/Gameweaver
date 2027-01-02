//! Path rules, confined access, link and junction escapes, untrusted reads, planted-link
//! removal and atomic writes.
//!
//! Symlink tests need the create-symlink privilege (or Developer Mode) on Windows; without it
//! they print `SKIPPED (no symlink privilege)` and return. Junction tests need no privilege.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use gw_common::atomic::{self, AtomicFile};
use gw_common::fs_meta::{self, EntryKind, FileOwner};
use gw_common::hash::{Digest, HashAlgorithm};
use gw_common::paths::{
    Confined, FsError, PathError, PlantedLink, PlantedLinkKind, UntrustedReason, WalkEntry,
    validate_relative,
};

/// A temp dir with `root/` (the confinement root) and `outside/secret.txt` beside it.
struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        Self {
            _tmp: tmp,
            root,
            outside,
        }
    }

    fn confined(&self) -> Confined {
        Confined::open_root(&self.root).unwrap()
    }

    fn outside_untouched(&self) {
        assert_eq!(
            fs::read(self.outside.join("secret.txt")).unwrap(),
            b"secret"
        );
        let names: Vec<_> = fs::read_dir(&self.outside)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            ["secret.txt"],
            "nothing new appeared outside the root"
        );
    }
}

/// Creates a directory symlink; `false` (and a SKIPPED line) when Windows lacks the privilege.
fn symlink_dir(target: &Path, link: &Path, test: &str) -> bool {
    #[cfg(unix)]
    {
        let _ = test;
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(1314) => {
                eprintln!("SKIPPED (no symlink privilege): {test}");
                false
            }
            Err(e) => panic!("symlink_dir: {e}"),
        }
    }
}

/// Creates a file symlink; `false` (and a SKIPPED line) when Windows lacks the privilege.
fn symlink_file(target: &Path, link: &Path, test: &str) -> bool {
    #[cfg(unix)]
    {
        let _ = test;
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(1314) => {
                eprintln!("SKIPPED (no symlink privilege): {test}");
                false
            }
            Err(e) => panic!("symlink_file: {e}"),
        }
    }
}

/// Creates a directory junction with `mklink /J` (test fixture only; no privilege needed).
#[cfg(windows)]
fn junction(target: &Path, link: &Path) {
    let status = std::process::Command::new("cmd.exe")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed");
    assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
}

fn current_owner(path: &Path) -> FileOwner {
    fs_meta::owner(&fs::File::open(path).unwrap()).unwrap()
}

/// An owner that is certainly not the owner of files this test creates.
fn other_owner(path: &Path) -> FileOwner {
    #[cfg(unix)]
    {
        FileOwner::from_uid(current_owner(path).uid().wrapping_add(1))
    }
    #[cfg(windows)]
    {
        let _ = path;
        // A well-formed domain SID with an unused relative id.
        FileOwner::from_sid("S-1-5-21-1-2-3-4242").unwrap()
    }
}

// ---------------------------------------------------------------------------------------------
// validate_relative

#[test]
fn rejects_unsafe_paths_on_every_os() {
    let cases: &[(&str, PathError)] = &[
        ("../x", PathError::ParentComponent),
        ("../../evil", PathError::ParentComponent),
        ("a/../../x", PathError::ParentComponent),
        ("a\\..\\..\\x", PathError::ParentComponent),
        ("C:\\x", PathError::NotRelative),
        ("c:x", PathError::NotRelative),
        ("\\\\srv\\share\\x", PathError::NotRelative),
        ("//srv/x", PathError::NotRelative),
        ("\\\\?\\C:\\x", PathError::NotRelative),
        ("\\\\.\\pipe\\x", PathError::NotRelative),
        ("/etc/passwd", PathError::NotRelative),
        ("a:stream", PathError::NotRelative),
        ("file.txt:secret", PathError::ForbiddenChar(':')),
        ("dir/file.txt::$DATA", PathError::ForbiddenChar(':')),
        ("CON", PathError::ReservedName("CON".into())),
        ("logs/nul.txt", PathError::ReservedName("nul.txt".into())),
        ("aux.tar.gz", PathError::ReservedName("aux.tar.gz".into())),
        ("Com1", PathError::ReservedName("Com1".into())),
        ("lpt9.log", PathError::ReservedName("lpt9.log".into())),
        ("COM\u{B9}", PathError::ReservedName("COM\u{B9}".into())),
        ("conin$", PathError::ReservedName("conin$".into())),
        ("CON .txt", PathError::ReservedName("CON .txt".into())),
        ("dir/name.", PathError::TrailingDotOrSpace),
        ("dir/name ", PathError::TrailingDotOrSpace),
        ("...", PathError::TrailingDotOrSpace),
        ("", PathError::Empty),
        ("a//b", PathError::EmptyComponent),
        ("./a", PathError::EmptyComponent),
        ("a/", PathError::EmptyComponent),
        ("a\0b", PathError::ForbiddenChar('\0')),
        ("a\nb", PathError::ForbiddenChar('\n')),
        ("a*b", PathError::ForbiddenChar('*')),
        ("a?b", PathError::ForbiddenChar('?')),
    ];
    for (path, expected) in cases {
        assert_eq!(validate_relative(path).as_ref(), Err(expected), "{path:?}");
    }
    assert_eq!(
        validate_relative("a/".repeat(65).trim_end_matches('/')),
        Err(PathError::TooLong)
    );
    assert_eq!(
        validate_relative(&"a".repeat(1025)),
        Err(PathError::TooLong)
    );
}

#[test]
fn accepts_and_normalizes_relative_paths() {
    assert_eq!(
        validate_relative("Config\\Game.ini").as_deref(),
        Ok("Config/Game.ini")
    );
    for ok in [
        "console.log",
        "CONSOLE/com10.txt",
        "..foo/bar",
        ".hidden",
        "a b/c",
    ] {
        assert!(validate_relative(ok).is_ok(), "{ok:?}");
    }
    assert!(validate_relative(&"a/".repeat(64)[..127]).is_ok());
}

// ---------------------------------------------------------------------------------------------
// Confined: lexical rules

#[test]
fn confined_rejects_invalid_paths_before_touching_the_disk() {
    let fx = Fixture::new();
    let c = fx.confined();
    for bad in [
        "../outside/secret.txt",
        "/etc/passwd",
        "a.txt:stream",
        "NUL",
    ] {
        assert!(
            matches!(c.open_read(bad), Err(FsError::InvalidPath(_))),
            "{bad}"
        );
        assert!(
            matches!(c.create(bad), Err(FsError::InvalidPath(_))),
            "{bad}"
        );
        assert!(
            matches!(c.resolve(bad), Err(FsError::InvalidPath(_))),
            "{bad}"
        );
    }
    assert!(matches!(c.remove(""), Err(FsError::RootRefused)));
    assert!(matches!(c.remove("."), Err(FsError::RootRefused)));
    assert!(matches!(
        Confined::open_root("relative/root"),
        Err(FsError::BadRoot(_))
    ));
    assert_eq!(
        c.resolve("a\\b.txt").unwrap(),
        fx.root.join("a").join("b.txt")
    );
    fx.outside_untouched();
}

#[test]
fn confined_reads_writes_lists_renames_and_removes() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("a/b").unwrap();
    c.create("a/b/f.txt").unwrap().write_all(b"one").unwrap();
    assert!(c.create_new("a/b/f.txt").is_err());
    let mut text = String::new();
    c.open_read("a\\b\\f.txt")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "one");
    c.rename("a/b/f.txt", "a/g.txt").unwrap();
    assert_eq!(c.kind("a/g.txt").unwrap(), Some(EntryKind::File));
    assert_eq!(c.kind("a/b/f.txt").unwrap(), None);
    let listed = c.list_dir("a").unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(
        (listed[0].name.as_str(), listed[0].kind),
        ("b", EntryKind::Dir)
    );
    assert_eq!(
        (listed[1].name.as_str(), listed[1].kind),
        ("g.txt", EntryKind::File)
    );
    let sub = c.sub("a").unwrap();
    assert_eq!(sub.root(), fx.root.join("a"));
    assert_eq!(sub.kind("g.txt").unwrap(), Some(EntryKind::File));
    drop(sub);
    c.remove("a").unwrap();
    assert_eq!(c.kind("a").unwrap(), None);
    assert!(fx.root.exists(), "the root itself stays");
}

#[test]
fn find_files_names_regular_files_up_to_a_limit() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("a/b.txt").unwrap();
    for name in ["c.txt", "d.txt", "e.md"] {
        c.create(&format!("a/{name}")).unwrap();
    }
    let find = |rel: &str, limit: usize| {
        let (mut names, all) = c.find_files(rel, limit, |n| n.ends_with("txt"))?;
        names.sort();
        Ok::<_, FsError>((names, all))
    };
    let files = vec!["c.txt".to_owned(), "d.txt".to_owned()];
    assert_eq!(find("a", 5).unwrap(), (files.clone(), true));
    assert_eq!(
        find("a", 4).unwrap(),
        (files, true),
        "the directory is none"
    );
    assert!(!find("a", 3).unwrap().1);
    assert_eq!(find("a", 0).unwrap(), (Vec::new(), false));
    assert!(find("missing", 5).is_err());
}

// ---------------------------------------------------------------------------------------------
// Confined: link and junction escapes

#[test]
fn symlink_inside_root_pointing_outside_is_refused() {
    let fx = Fixture::new();
    let test = "symlink_inside_root_pointing_outside_is_refused";
    if !symlink_dir(&fx.outside, &fx.root.join("out"), test) {
        return;
    }
    if !symlink_file(
        &fx.outside.join("secret.txt"),
        &fx.root.join("secret-link.txt"),
        test,
    ) {
        return;
    }
    let c = fx.confined();
    let owner = current_owner(&fx.outside.join("secret.txt"));
    let any = |_: &str| true;
    assert!(c.find_files("out", 9, any).is_err());
    assert_eq!(c.find_files("", 9, any).unwrap(), (Vec::new(), true));
    assert!(c.open_read("out/secret.txt").is_err());
    assert!(c.open_read("secret-link.txt").is_err());
    assert!(c.create("out/new.txt").is_err());
    assert!(c.create("secret-link.txt").is_err());
    assert!(c.create_new("out/new.txt").is_err());
    assert!(c.create_dir_all("out/newdir").is_err());
    assert!(c.sub("out").is_err());
    assert!(c.list_dir("out").is_err());
    assert!(c.open_read_untrusted("out/secret.txt", &owner).is_err());
    assert!(matches!(
        c.open_read_untrusted("secret-link.txt", &owner),
        Err(FsError::Untrusted {
            reason: UntrustedReason::Link,
            ..
        })
    ));
    assert!(c.rename("secret-link.txt", "out/moved.txt").is_err());
    fx.outside_untouched();
    // Removing the links removes the links, never the targets.
    c.remove("out").unwrap();
    c.remove("secret-link.txt").unwrap();
    assert_eq!(c.list_dir("").unwrap(), []);
    fx.outside_untouched();
}

#[test]
fn symlink_inside_root_pointing_inside_is_followed_by_open_read() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("real").unwrap();
    c.create("real/f.txt").unwrap().write_all(b"x").unwrap();
    if !symlink_dir(
        Path::new("real"),
        &fx.root.join("alias"),
        "symlink_inside_root_pointing_inside_is_followed_by_open_read",
    ) {
        return;
    }
    let mut s = String::new();
    c.open_read("alias/f.txt")
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    assert_eq!(s, "x");
    // The final component is never followed for writes or untrusted reads.
    assert!(matches!(c.create("alias"), Err(FsError::Link { .. })));
}

#[cfg(windows)]
#[test]
fn junction_escape_is_refused() {
    let fx = Fixture::new();
    junction(&fx.outside, &fx.root.join("j"));
    let c = fx.confined();
    let owner = current_owner(&fx.outside.join("secret.txt"));
    assert!(c.open_read("j/secret.txt").is_err());
    assert!(c.open_read_untrusted("j/secret.txt", &owner).is_err());
    assert!(matches!(
        c.open_read_untrusted("j", &owner),
        Err(FsError::Untrusted {
            reason: UntrustedReason::Link,
            ..
        })
    ));
    assert!(c.create("j/new.txt").is_err());
    assert!(c.create_new("j/new.txt").is_err());
    assert!(c.create_dir_all("j/newdir").is_err());
    assert!(c.sub("j").is_err());
    assert!(c.list_dir("j").is_err());
    assert!(atomic::write(&c, "j/new.txt", b"x").is_err());
    assert_eq!(c.kind("j").unwrap(), Some(EntryKind::Link));
    fx.outside_untouched();
    // Removing the junction removes only the junction.
    c.remove("j").unwrap();
    assert_eq!(c.kind("j").unwrap(), None);
    fx.outside_untouched();
}

#[cfg(windows)]
#[test]
fn remove_of_a_tree_with_a_junction_never_follows_it() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("tree/sub").unwrap();
    c.create("tree/sub/f.txt").unwrap();
    junction(&fx.outside, &fx.root.join("tree").join("sub").join("j"));
    c.remove("tree").unwrap();
    assert_eq!(c.kind("tree").unwrap(), None);
    fx.outside_untouched();
}

#[test]
fn remove_of_a_tree_with_a_symlink_never_follows_it() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("tree/sub").unwrap();
    if !symlink_dir(
        &fx.outside,
        &fx.root.join("tree").join("sub").join("l"),
        "remove_of_a_tree_with_a_symlink_never_follows_it",
    ) {
        return;
    }
    c.remove("tree").unwrap();
    assert_eq!(c.kind("tree").unwrap(), None);
    fx.outside_untouched();
}

#[test]
fn only_an_empty_folder_is_removed_as_one() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("a/b").unwrap();
    c.create("file").unwrap();
    assert!(!c.remove_empty_dir("a").unwrap());
    assert!(!c.remove_empty_dir("file").unwrap());
    assert!(c.remove_empty_dir("a/b").unwrap());
    assert!(c.remove_empty_dir("a").unwrap());
    assert_eq!(c.kind("a").unwrap(), None);
    assert!(c.kind("file").unwrap().is_some());
    assert!(c.remove_empty_dir("../x").is_err());
    fx.outside_untouched();
}

#[test]
fn remove_refuses_a_link_back_to_the_root_as_root() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create("keep.txt").unwrap();
    if !symlink_dir(
        &fx.root,
        &fx.root.join("self"),
        "remove_refuses_a_link_back_to_the_root_as_root",
    ) {
        return;
    }
    // The link is removed as a link; the root and its contents stay.
    c.remove("self").unwrap();
    assert_eq!(c.kind("keep.txt").unwrap(), Some(EntryKind::File));
}

// ---------------------------------------------------------------------------------------------
// Untrusted reads

#[test]
fn open_read_untrusted_accepts_a_plain_file_of_the_expected_owner() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create("log.txt").unwrap().write_all(b"hello").unwrap();
    let owner = current_owner(&fx.root.join("log.txt"));
    let mut s = String::new();
    c.open_read_untrusted("log.txt", &owner)
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    assert_eq!(s, "hello");
}

/// A planted hard link (made with `CreateHardLinkW` on Windows, `link` on Unix) to a file the
/// game user could not read is refused, and so is the original once it has two links.
#[test]
fn open_read_untrusted_rejects_hard_links() {
    let fx = Fixture::new();
    let c = fx.confined();
    fs::hard_link(fx.outside.join("secret.txt"), fx.root.join("planted.txt")).unwrap();
    let owner = current_owner(&fx.root.join("planted.txt"));
    let err = c.open_read_untrusted("planted.txt", &owner).unwrap_err();
    assert!(
        matches!(
            err,
            FsError::Untrusted {
                reason: UntrustedReason::HardLinked(2),
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(err.code(), "untrusted_file");
    // The trusted reader still works, which shows the refusal comes from the link check.
    assert!(c.open_read("planted.txt").is_ok());
}

/// On Linux as root (CI) the file really belongs to another user (`nobody`); otherwise, and on
/// Windows, the expected owner is set to another account. The Windows case with a file truly
/// owned by another account needs `SeRestorePrivilege` and is a manual test (docs/dev/woven.md).
#[test]
fn open_read_untrusted_rejects_a_foreign_owner() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create("cfg.txt").unwrap().write_all(b"x").unwrap();
    let path = fx.root.join("cfg.txt");
    #[cfg(unix)]
    let expected = if rustix::process::geteuid().is_root() {
        std::os::unix::fs::chown(&path, Some(65534), Some(65534)).unwrap();
        FileOwner::from_uid(0)
    } else {
        eprintln!("NOTE: not root; foreign owner simulated through the expected uid");
        other_owner(&path)
    };
    #[cfg(windows)]
    let expected = other_owner(&path);
    assert!(matches!(
        c.open_read_untrusted("cfg.txt", &expected),
        Err(FsError::Untrusted {
            reason: UntrustedReason::ForeignOwner,
            ..
        })
    ));
}

#[test]
fn open_read_untrusted_rejects_directories() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("d").unwrap();
    let owner = current_owner(&fx.outside.join("secret.txt"));
    assert!(c.open_read_untrusted("d", &owner).is_err());
}

#[cfg(unix)]
#[test]
fn make_executable_changes_one_regular_file_and_follows_no_link() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fx = Fixture::new();
    let c = fx.confined();
    let set = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    fs::create_dir(fx.root.join("bin")).unwrap();
    let file = fx.root.join("bin/server");
    fs::write(&file, b"elf").unwrap();
    for (before, after, changed) in [
        (0o640, 0o750, true),
        (0o644, 0o755, true),
        (0o600, 0o700, true),
        (0o744, 0o744, false),
    ] {
        set(&file, before);
        assert_eq!(c.make_executable("bin/server").unwrap(), changed);
        assert_eq!(mode(&file), after, "{before:o}");
    }

    let secret = fx.outside.join("secret.txt");
    set(&secret, 0o644);
    symlink(&secret, fx.root.join("link")).unwrap();
    symlink(&fx.outside, fx.root.join("out")).unwrap();
    symlink(fx.root.join("bin"), fx.root.join("inside")).unwrap();
    fs::hard_link(&secret, fx.root.join("hard")).unwrap();
    set(&file, 0o640);
    for rel in [
        "link",
        "out/secret.txt",
        "inside/server",
        "hard",
        "bin",
        "../x",
    ] {
        assert!(c.make_executable(rel).is_err(), "{rel}");
    }
    assert_eq!((mode(&secret), mode(&file)), (0o644, 0o640));
}

#[cfg(unix)]
#[test]
fn open_read_untrusted_does_not_block_on_a_planted_fifo() {
    let fx = Fixture::new();
    let c = fx.confined();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        fx.root.join("console.log"),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    let owner = current_owner(&fx.outside.join("secret.txt"));
    assert!(matches!(
        c.open_read_untrusted("console.log", &owner),
        Err(FsError::Untrusted {
            reason: UntrustedReason::NotRegular,
            ..
        })
    ));
}

#[test]
fn walk_untrusted_yields_trusted_files_and_skips_the_rest() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("saves/world").unwrap();
    c.create("server.cfg").unwrap().write_all(b"cfg").unwrap();
    c.create("saves/world/level.dat")
        .unwrap()
        .write_all(b"lvl")
        .unwrap();
    fs::hard_link(
        fx.outside.join("secret.txt"),
        fx.root.join("saves").join("stolen.txt"),
    )
    .unwrap();
    #[cfg(windows)]
    junction(&fx.outside, &fx.root.join("saves").join("j"));
    let owner = current_owner(&fx.root.join("server.cfg"));
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut skipped = Vec::new();
    for entry in c.walk_untrusted("", &owner).unwrap() {
        match entry.unwrap() {
            WalkEntry::Dir { path } => dirs.push(path),
            WalkEntry::File {
                path,
                mut file,
                len,
            } => {
                let mut buf = Vec::new();
                file.read_to_end(&mut buf).unwrap();
                assert_eq!(buf.len() as u64, len);
                files.push(path);
            }
            WalkEntry::Skipped { path, reason } => skipped.push((path, reason)),
        }
    }
    files.sort();
    dirs.sort();
    skipped.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(files, ["saves/world/level.dat", "server.cfg"]);
    assert_eq!(dirs, ["saves", "saves/world"]);
    #[allow(unused_mut)] // Only Windows adds the junction entry.
    let mut expected = vec![(
        "saves/stolen.txt".to_owned(),
        UntrustedReason::HardLinked(2),
    )];
    #[cfg(windows)]
    expected.insert(0, ("saves/j".to_owned(), UntrustedReason::Link));
    assert_eq!(skipped, expected);
    // With a foreign expected owner every file is skipped, none is yielded.
    let other = other_owner(&fx.root.join("server.cfg"));
    let yielded = c
        .walk_untrusted("", &other)
        .unwrap()
        .filter(|e| matches!(e, Ok(WalkEntry::File { .. })))
        .count();
    assert_eq!(yielded, 0);
}

// ---------------------------------------------------------------------------------------------
// Planted-link removal

#[test]
fn remove_planted_links_removes_links_and_leaves_targets_intact() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("steamapps/common").unwrap();
    c.create("steamclient.so")
        .unwrap()
        .write_all(b"real")
        .unwrap();
    // A hard link whose other name is outside the root.
    fs::hard_link(
        fx.outside.join("secret.txt"),
        fx.root.join("steamapps").join("common").join("lib.dll"),
    )
    .unwrap();
    let mut expected = vec![(
        "steamapps/common/lib.dll".to_owned(),
        PlantedLinkKind::HardLink(2),
    )];
    #[cfg(windows)]
    {
        junction(&fx.outside, &fx.root.join("steamapps").join("downloading"));
        expected.push(("steamapps/downloading".to_owned(), PlantedLinkKind::Link));
    }
    let have_symlink = symlink_dir(
        &fx.outside,
        &fx.root.join("temp"),
        "remove_planted_links_removes_links_and_leaves_targets_intact (symlink part)",
    );
    if have_symlink {
        expected.push(("temp".to_owned(), PlantedLinkKind::Link));
    }
    let mut removed: Vec<_> = c
        .remove_planted_links("")
        .unwrap()
        .into_iter()
        .map(|l| (l.path, l.kind))
        .collect();
    removed.sort_by(|a, b| a.0.cmp(&b.0));
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(removed, expected);
    // Targets are untouched: the outside dir still holds its file with the same content, and
    // the hard-link target now has a single link again.
    fx.outside_untouched();
    let target = fs::File::open(fx.outside.join("secret.txt")).unwrap();
    assert_eq!(fs_meta::handle_info(&target).unwrap().links, 1);
    // Ordinary content stays; a second walk finds nothing.
    assert_eq!(c.kind("steamclient.so").unwrap(), Some(EntryKind::File));
    assert_eq!(c.kind("steamapps/common").unwrap(), Some(EntryKind::Dir));
    assert_eq!(
        c.remove_planted_links("").unwrap(),
        Vec::<PlantedLink>::new()
    );
    assert_eq!(
        c.remove_planted_links("steamapps").unwrap(),
        Vec::<PlantedLink>::new()
    );
}

/// Tags a file in the temp dir as Windows Data Deduplication does. The data is made up, as a
/// game could do it, so no volume with that feature is needed.
#[cfg(windows)]
const REPARSE_TAG_DEDUP: u32 = 0x8000_0013;

#[cfg(windows)]
fn tagged(path: &Path, tag: u32) {
    fs::write(path, b"content").unwrap();
    fs_meta::set_reparse_tag(path, tag).unwrap();
}

#[cfg(windows)]
#[test]
fn remove_planted_links_keeps_a_deduplicated_file_and_nothing_else_with_a_tag() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("saves").unwrap();
    c.create_dir_all("dedup-folder").unwrap();
    let saves = fx.root.join("saves");
    tagged(&saves.join("world.db"), REPARSE_TAG_DEDUP);
    fs_meta::set_reparse_tag(&fx.root.join("dedup-folder"), REPARSE_TAG_DEDUP).unwrap();
    tagged(&saves.join("unknown"), 0x8000_7777);
    tagged(&saves.join("surrogate"), 0xA000_0013);
    tagged(&fx.outside.join("other.db"), REPARSE_TAG_DEDUP);
    fs::hard_link(fx.outside.join("other.db"), saves.join("planted.db")).unwrap();
    junction(&fx.outside, &saves.join("junction"));

    let mut removed: Vec<_> = c
        .remove_planted_links("")
        .unwrap()
        .into_iter()
        .map(|l| (l.path, l.kind))
        .collect();
    removed.sort_by(|a, b| a.0.cmp(&b.0));
    let expected = [
        "dedup-folder",
        "saves/junction",
        "saves/planted.db",
        "saves/surrogate",
        "saves/unknown",
    ]
    .map(|path| (path.to_owned(), PlantedLinkKind::Link));
    assert_eq!(removed, expected);
    let left = c.list_dir("saves").unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(
        (left[0].name.as_str(), left[0].kind),
        ("world.db", EntryKind::Link)
    );
    assert_eq!(c.remove_planted_links("").unwrap(), []);
    // Only the planted name went, not the file it also named.
    assert!(fs::symlink_metadata(fx.outside.join("other.db")).is_ok());
    c.remove("saves/world.db").unwrap();
    assert_eq!(c.list_dir("saves").unwrap(), []);
}

#[cfg(windows)]
#[test]
fn a_deduplicated_file_is_refused_by_every_reader_with_its_own_reason() {
    fn deduplicated<T: std::fmt::Debug>(result: Result<T, FsError>) -> bool {
        let error = result.unwrap_err();
        error.code() == "untrusted_file"
            && error.to_string().contains("deduplicated by Windows")
            && matches!(
                error,
                FsError::Untrusted {
                    reason: UntrustedReason::Deduplicated,
                    ..
                }
            )
    }
    let fx = Fixture::new();
    let c = fx.confined();
    tagged(&fx.root.join("world.db"), REPARSE_TAG_DEDUP);
    let owner = current_owner(&fx.outside.join("secret.txt"));
    assert!(deduplicated(c.open_read_untrusted("world.db", &owner)));
    let walked: Vec<_> = c
        .walk_untrusted("", &owner)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        matches!(
            walked.as_slice(),
            [WalkEntry::Skipped { path, reason: UntrustedReason::Deduplicated }] if path == "world.db"
        ),
        "{walked:?}"
    );
    // Which check refuses it depends on whether the system has the filter of Data Deduplication.
    assert!(c.open_read("world.db").is_err());
}

// ---------------------------------------------------------------------------------------------
// Atomic writes

#[cfg(unix)]
#[test]
fn atomic_write_persists_inside_nested_directories() {
    let fx = Fixture::new();
    let c = fx.confined();
    c.create_dir_all("a/b/c").unwrap();
    atomic::write(&c, "a/b/c/game.ini", b"v1").unwrap();
    atomic::write(&c, "a/b/c/game.ini", b"v2").unwrap();
    assert_eq!(
        fs::read(fx.root.join("a").join("b").join("c").join("game.ini")).unwrap(),
        b"v2"
    );
}

#[test]
fn atomic_write_creates_and_replaces() {
    let fx = Fixture::new();
    let c = fx.confined();
    atomic::write(&c, "game.ini", b"v1").unwrap();
    assert_eq!(fs::read(fx.root.join("game.ini")).unwrap(), b"v1");
    atomic::write(&c, "game.ini", b"v2").unwrap();
    assert_eq!(fs::read(fx.root.join("game.ini")).unwrap(), b"v2");
    assert_eq!(c.list_dir("").unwrap().len(), 1, "no temporary files left");
    assert!(matches!(
        atomic::write(&c, "missing/game.ini", b"x"),
        Err(FsError::Io { .. })
    ));
    c.create_dir_all("d").unwrap();
    assert!(matches!(
        atomic::write(&c, "d", b"x"),
        Err(FsError::IsDirectory { .. })
    ));
}

#[test]
fn atomic_write_leaves_old_content_when_it_crashes_before_rename() {
    let fx = Fixture::new();
    let c = fx.confined();
    atomic::write(&c, "game.ini", b"old").unwrap();
    // A process killed mid-write: the temporary file is never committed or cleaned up.
    let mut pending = AtomicFile::create(&c, "game.ini").unwrap();
    pending.write_all(b"new content, half written").unwrap();
    std::mem::forget(pending);
    assert_eq!(fs::read(fx.root.join("game.ini")).unwrap(), b"old");
    // An abandoned (dropped) write also leaves the old content and removes its temp file.
    let mut abandoned = AtomicFile::create(&c, "other.ini").unwrap();
    abandoned.write_all(b"x").unwrap();
    drop(abandoned);
    assert_eq!(c.kind("other.ini").unwrap(), None);
    let names: Vec<_> = c
        .list_dir("")
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.iter().any(|n| n.starts_with(".gw-tmp-")), "{names:?}");
}

#[test]
fn atomic_write_verified_refuses_a_hash_mismatch() {
    let fx = Fixture::new();
    let c = fx.confined();
    atomic::write(&c, "server.jar", b"old").unwrap();
    let good = gw_common::hash::digest_reader(&b"new"[..], HashAlgorithm::Sha256).unwrap();
    let mut f = AtomicFile::create_verified(&c, "server.jar", good.clone()).unwrap();
    f.write_all(b"tampered").unwrap();
    let err = f.commit().unwrap_err();
    assert_eq!(err.code(), "hash_mismatch");
    assert_eq!(fs::read(fx.root.join("server.jar")).unwrap(), b"old");
    assert_eq!(c.list_dir("").unwrap().len(), 1, "temp file removed");
    let mut f = AtomicFile::create_verified(&c, "server.jar", good).unwrap();
    f.write_all(b"new").unwrap();
    f.commit().unwrap();
    assert_eq!(fs::read(fx.root.join("server.jar")).unwrap(), b"new");
    let sha1 = Digest::from_hex(HashAlgorithm::Sha1, &"0".repeat(40)).unwrap();
    let mut f = AtomicFile::create_verified(&c, "x.bin", sha1).unwrap();
    f.write_all(b"x").unwrap();
    assert!(f.commit().is_err());
    assert_eq!(c.kind("x.bin").unwrap(), None);
}

#[test]
fn atomic_write_replaces_a_link_instead_of_writing_through_it() {
    let fx = Fixture::new();
    if !symlink_file(
        &fx.outside.join("secret.txt"),
        &fx.root.join("cfg.ini"),
        "atomic_write_replaces_a_link_instead_of_writing_through_it",
    ) {
        return;
    }
    let c = fx.confined();
    atomic::write(&c, "cfg.ini", b"mine").unwrap();
    assert_eq!(c.kind("cfg.ini").unwrap(), Some(EntryKind::File));
    assert_eq!(fs::read(fx.root.join("cfg.ini")).unwrap(), b"mine");
    fx.outside_untouched();
}

#[cfg(unix)]
#[test]
fn atomic_write_preserves_mode_and_defaults_to_0640() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let c = fx.confined();
    atomic::write(&c, "new.ini", b"x").unwrap();
    let mode = |p: &str| fs::metadata(fx.root.join(p)).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode("new.ini"), 0o640);
    fs::set_permissions(fx.root.join("new.ini"), fs::Permissions::from_mode(0o4755)).unwrap();
    atomic::write(&c, "new.ini", b"y").unwrap();
    assert_eq!(
        mode("new.ini"),
        0o755,
        "permission bits kept, set-uid dropped"
    );
}

#[cfg(windows)]
#[test]
fn atomic_write_preserves_the_read_only_flag() {
    let fx = Fixture::new();
    let c = fx.confined();
    atomic::write(&c, "locked.ini", b"x").unwrap();
    let path = fx.root.join("locked.ini");
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&path, perms).unwrap();
    atomic::write(&c, "locked.ini", b"y").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"y");
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
    // Removal ignores the read-only flag too.
    c.remove("locked.ini").unwrap();
    assert_eq!(c.kind("locked.ini").unwrap(), None);
}

/// Runs `open` on another thread and panics when it does not come back.
#[cfg(unix)]
fn without_waiting<T: Send + 'static>(open: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(open()));
    result
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the open waits for another process")
}

#[cfg(unix)]
#[test]
fn no_open_waits_on_a_planted_fifo() {
    use std::os::unix::fs::OpenOptionsExt;

    let fx = Fixture::new();
    let fifo = fx.root.join("console.log");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    std::os::unix::fs::symlink("console.log", fx.root.join("latest.log")).unwrap();
    let untrusted = |result: Result<fs::File, FsError>, rel: &str| {
        assert!(
            matches!(
                &result,
                Err(FsError::Untrusted {
                    reason: UntrustedReason::NotRegular,
                    ..
                })
            ),
            "{rel}: {result:?}"
        );
    };
    for rel in ["console.log", "latest.log"] {
        let c = fx.confined();
        untrusted(without_waiting(move || c.open_read(rel)), rel);
    }
    let c = fx.confined();
    assert!(without_waiting(move || c.create("console.log")).is_err());
    // With a reader at the other end the open itself would succeed.
    let reader = fs::OpenOptions::new()
        .read(true)
        .custom_flags(i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap())
        .open(&fifo)
        .unwrap();
    let c = fx.confined();
    untrusted(without_waiting(move || c.create("console.log")), "create");
    drop(reader);
    // A folder is no file either.
    fs::create_dir(fx.root.join("folder")).unwrap();
    untrusted(fx.confined().open_read("folder"), "folder");
}

#[test]
fn rename_new_never_replaces_what_is_there() {
    let fx = Fixture::new();
    let c = fx.confined();
    let root = |rel: &str| fx.root.join(rel);
    fs::write(root("from"), "new").unwrap();
    fs::write(root("to"), "old").unwrap();
    fs::create_dir(root("folder")).unwrap();
    for taken in ["to", "folder"] {
        assert!(matches!(
            c.rename_new("from", taken),
            Err(FsError::Exists { path }) if path == taken
        ));
    }
    assert_eq!(fs::read(root("to")).unwrap(), b"old");
    c.rename_new("from", "free").unwrap();
    assert_eq!(fs::read(root("free")).unwrap(), b"new");
    assert!(!root("from").exists());
}
