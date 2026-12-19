//! The untrusted-read rules hold the same way for every Woven feature that reads files the
//! game account can write: the file manager, log downloads (which open through
//! `Confined::open_read_untrusted`) and backup creation. A file with a second hard link, or
//! owned by an account Woven does not trust, is refused; a plain file of a trusted owner is
//! served. Runs on Linux and Windows.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use gw_common::fs_meta::{self, FileOwner};
use gw_common::paths::{Confined, FsError, UntrustedReason};
use gw_woven::backup::{BackupLayout, CreateRequest, OwnerId, create};
use gw_woven::files::{TrustedOwners, open_for_read};
use uuid::Uuid;

struct Tree {
    _dir: tempfile::TempDir,
    root: PathBuf,
    secret: PathBuf,
}

impl Tree {
    /// A server directory with `plain.txt` and `linked.txt`, a second name for a file outside
    /// the server directory.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("server");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("plain.txt"), b"plain").unwrap();
        let secret = base.join("secret.txt");
        fs::write(&secret, b"not for the game").unwrap();
        fs::hard_link(&secret, root.join("linked.txt")).unwrap();
        Self {
            _dir: dir,
            root,
            secret,
        }
    }

    fn confined(&self) -> Confined {
        Confined::open_root(&self.root).unwrap()
    }

    fn real_owner(&self) -> FileOwner {
        fs_meta::owner(&fs::File::open(self.root.join("plain.txt")).unwrap()).unwrap()
    }

    fn foreign_owner(&self) -> FileOwner {
        foreign(&self.real_owner())
    }
}

/// An owner that does not own the files these tests create.
fn foreign(real: &FileOwner) -> FileOwner {
    #[cfg(unix)]
    {
        FileOwner::from_uid(real.uid().wrapping_add(1))
    }
    #[cfg(windows)]
    {
        let _ = real;
        FileOwner::from_sid("S-1-5-21-1-2-3-4242").unwrap()
    }
}

fn owner_id(owner: &FileOwner) -> OwnerId {
    #[cfg(unix)]
    {
        OwnerId::Uid(owner.uid())
    }
    #[cfg(windows)]
    {
        OwnerId::Sid(owner.sid().to_owned())
    }
}

fn is_untrusted(error: &FsError, wanted: &UntrustedReason) -> bool {
    matches!(error, FsError::Untrusted { reason, .. } if std::mem::discriminant(reason) == std::mem::discriminant(wanted))
}

#[test]
fn the_file_manager_refuses_hard_linked_and_foreign_owned_files() {
    let tree = Tree::new();
    let root = tree.confined();
    let trusted = TrustedOwners::new(vec![tree.real_owner()]);

    let served = open_for_read(&root, &trusted, "plain.txt", 1024).unwrap();
    assert_eq!(served.size, 5);

    let linked = open_for_read(&root, &trusted, "linked.txt", 1024)
        .err()
        .unwrap();
    assert_eq!(linked.code, "untrusted_file", "{linked:?}");

    let distrusting = TrustedOwners::new(vec![tree.foreign_owner()]);
    let foreign = open_for_read(&root, &distrusting, "plain.txt", 1024)
        .err()
        .unwrap();
    assert_eq!(foreign.code, "untrusted_file", "{foreign:?}");

    // Any trusted owner in the list is enough; an empty list trusts nobody.
    let either = TrustedOwners::new(vec![tree.foreign_owner(), tree.real_owner()]);
    open_for_read(&root, &either, "plain.txt", 1024).unwrap();
    let nobody = TrustedOwners::new(Vec::new());
    assert!(open_for_read(&root, &nobody, "plain.txt", 1024).is_err());

    // The refused hard link leaves the outside file alone.
    assert_eq!(fs::read(&tree.secret).unwrap(), b"not for the game");
}

#[test]
fn log_reads_open_through_the_same_untrusted_check() {
    let tree = Tree::new();
    let root = tree.confined();
    let real = tree.real_owner();
    root.open_read_untrusted("plain.txt", &real).unwrap();
    let error = root.open_read_untrusted("linked.txt", &real).unwrap_err();
    assert!(
        is_untrusted(&error, &UntrustedReason::HardLinked(2)),
        "{error:?}"
    );
    let error = root
        .open_read_untrusted("plain.txt", &tree.foreign_owner())
        .unwrap_err();
    assert!(
        is_untrusted(&error, &UntrustedReason::ForeignOwner),
        "{error:?}"
    );
}

fn request(layout: &BackupLayout, server: &Path, owners: Vec<OwnerId>) -> CreateRequest {
    CreateRequest {
        layout: layout.clone(),
        server_id: Uuid::new_v4(),
        backup_id: Uuid::new_v4(),
        server_dir: server.to_path_buf(),
        include: vec!["plain.txt".to_owned(), "linked.txt".to_owned()],
        exclude: Vec::new(),
        owners,
    }
}

#[test]
fn backup_creation_skips_hard_linked_and_foreign_owned_files() {
    let tree = Tree::new();
    let layout = BackupLayout {
        backups_root: tree.root.parent().unwrap().join("backups"),
        staging_root: tree.root.parent().unwrap().join("staging"),
    };
    let reason = |report: &gw_woven::backup::CreateReport, path: &str| {
        report
            .skipped
            .iter()
            .find(|s| s.path == path)
            .map(|s| s.reason.clone())
    };

    let report = create::create(&request(
        &layout,
        &tree.root,
        vec![owner_id(&tree.real_owner())],
    ))
    .unwrap();
    assert_eq!(report.files, 1, "only plain.txt is archived");
    assert_eq!(
        reason(&report, "linked.txt").as_deref(),
        Some("hard_linked")
    );
    assert_eq!(reason(&report, "plain.txt"), None);

    let report = create::create(&request(
        &layout,
        &tree.root,
        vec![owner_id(&tree.foreign_owner())],
    ))
    .unwrap();
    assert_eq!(report.files, 0, "a tree of unknown owners is not archived");
    assert_eq!(
        reason(&report, "plain.txt").as_deref(),
        Some("foreign_owner")
    );
}
