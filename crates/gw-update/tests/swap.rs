//! Swap and rollback round trips on the host platform.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::assert_is_empty)]

use std::fs;
use std::path::{Path, PathBuf};

use gw_update::swap::{SwapError, previous_path, rollback, swap};

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "gw-woven.exe"
    } else {
        "gw-woven"
    }
}

fn setup(dir: &Path) -> (PathBuf, PathBuf) {
    let target = dir.join(binary_name());
    fs::write(&target, b"old").unwrap();
    let staging = dir.join("staging");
    fs::create_dir(&staging).unwrap();
    let new = staging.join("gw-woven.new");
    fs::write(&new, b"new").unwrap();
    (target, new)
}

#[test]
fn swap_and_rollback_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let (target, new) = setup(dir.path());
    let previous = previous_path(&target).unwrap();

    swap(&target, &new).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new");
    assert_eq!(fs::read(&previous).unwrap(), b"old");
    assert!(!new.exists());

    rollback(&target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"old");
    assert!(!previous.exists());
    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(leftovers.len(), 2, "{leftovers:?}");
}

#[test]
fn a_stale_previous_binary_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let (target, new) = setup(dir.path());
    let previous = previous_path(&target).unwrap();
    fs::write(&previous, b"stale").unwrap();
    swap(&target, &new).unwrap();
    assert_eq!(fs::read(&previous).unwrap(), b"old");
}

#[test]
fn rollback_repairs_an_interrupted_swap_and_needs_a_previous() {
    let dir = tempfile::tempdir().unwrap();
    let (target, _new) = setup(dir.path());
    assert!(matches!(rollback(&target), Err(SwapError::NoPrevious(_))));

    // Interrupted between the two renames: only the previous binary exists.
    let previous = previous_path(&target).unwrap();
    fs::rename(&target, &previous).unwrap();
    rollback(&target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"old");
}

#[test]
fn missing_files_are_refused_without_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (target, new) = setup(dir.path());
    let missing = dir.path().join("missing");
    assert!(matches!(
        swap(&target, &missing),
        Err(SwapError::NotAFile(_))
    ));
    assert!(matches!(swap(&missing, &new), Err(SwapError::NotAFile(_))));
    assert_eq!(fs::read(&target).unwrap(), b"old");
    assert!(!previous_path(&target).unwrap().exists());
}

#[cfg(unix)]
#[test]
fn new_binary_takes_the_target_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (target, new) = setup(dir.path());
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&new, fs::Permissions::from_mode(0o600)).unwrap();
    swap(&target, &new).unwrap();
    let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
}

/// Kills the child when a test ends, passing or not.
#[cfg(windows)]
struct KillOnDrop(std::process::Child);

#[cfg(windows)]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Windows refuses to overwrite or delete a running exe but allows renaming it, which is
/// what the swap relies on.
#[cfg(windows)]
#[test]
fn a_running_exe_is_swapped_and_rolled_back() {
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("gw-test-cmd.exe");
    let system =
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    fs::copy(system.join(r"System32\cmd.exe"), &target).unwrap();
    // `pause` waits on stdin, which stays open until the child is killed.
    let _child = KillOnDrop(
        Command::new(&target)
            .args(["/d", "/c", "pause"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );

    assert!(
        fs::remove_file(&target).is_err(),
        "a running exe cannot be deleted"
    );
    let new = dir.path().join("staged.exe");
    fs::write(&new, b"new").unwrap();
    swap(&target, &new).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new");
    rollback(&target).unwrap();
    assert_ne!(fs::read(&target).unwrap(), b"new");
}
