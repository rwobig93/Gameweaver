//! The Steam client library for Linux games that load it from the home folder of their user.
//!
//! Some servers do not ship `steamclient.so` and look for `~/.steam/sdk64/steamclient.so` (or
//! `sdk32`), where the Steam client puts it. A definition with `steam_client` gets a copy there.
//!
//! The library comes with `SteamCMD`, which renews itself. The home of a login is private to the
//! `SteamCMD` account, so the task that ran `SteamCMD` publishes both libraries next to the homes
//! (`publish`), where Woven can read them. Before each start Woven brings the copy in the
//! server's home folder up to date ([`place`]). It is a file of its own, never a link: the game
//! account cannot reach the folder of `SteamCMD`, and a link would be removed by the next update.

use std::io::{self, Read as _};
use std::path::Path;

use gw_common::fs_meta::EntryKind;
use gw_common::paths::Confined;

#[cfg(unix)]
use super::layout::SteamLayout;
use crate::exec::handlers::config_apply::OwnershipHandBack;

/// Largest library that is copied.
const MAX_LIBRARY_BYTES: u64 = 256 * 1024 * 1024;

struct Library {
    /// Below the home of a login, and below the folder of the published copies.
    source: &'static str,
    /// Below the home folder of a game.
    target: &'static str,
    /// The class byte of its ELF header: 1 for 32-bit, 2 for 64-bit.
    class: u8,
}

const LIBRARIES: [Library; 2] = [
    Library {
        source: "linux64/steamclient.so",
        target: ".steam/sdk64/steamclient.so",
        class: 2,
    },
    Library {
        source: "linux32/steamclient.so",
        target: ".steam/sdk32/steamclient.so",
        class: 1,
    },
];

/// What [`place`] found and did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Placed {
    /// Copies that were written.
    pub written: usize,
    /// Libraries that are neither published on the host nor in the home folder.
    pub missing: usize,
}

/// The library at `rel`; `None` when there is none. Anything there but a file is refused: the
/// game can write its own folder, and a link would pass for a copy.
fn read(root: &Confined, rel: &str) -> io::Result<Option<Vec<u8>>> {
    match root.kind(rel).map_err(io::Error::other)? {
        None => return Ok(None),
        Some(EntryKind::File) => {}
        Some(_) => {
            return Err(io::Error::other(format!("`{rel}` is not a regular file")));
        }
    }
    let mut bytes = Vec::new();
    root.open_read(rel)
        .map_err(io::Error::other)?
        .take(MAX_LIBRARY_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_LIBRARY_BYTES {
        return Err(io::Error::other(format!(
            "`{rel}` is too large for the library"
        )));
    }
    Ok(Some(bytes))
}

fn is_library(bytes: &[u8], class: u8) -> bool {
    bytes.starts_with(b"\x7fELF") && bytes.get(4) == Some(&class)
}

/// The library `library` that `root` holds, for a copy; without a usable one what was copied
/// before stays.
fn source_of(root: &Confined, library: &Library) -> Option<Vec<u8>> {
    match read(root, library.source) {
        Ok(Some(bytes)) if is_library(&bytes, library.class) => Some(bytes),
        Ok(None) => None,
        Ok(Some(_)) => {
            tracing::warn!(
                file = library.source,
                "not a library for this system; not copied"
            );
            None
        }
        Err(error) => {
            tracing::warn!(file = library.source, %error, "cannot read a Steam client library; not copied");
            None
        }
    }
}

/// Copies the libraries of the `SteamCMD` in `<root>/<home>` to `<root>/client`, readable for
/// Woven. Runs as the `SteamCMD` account after each run; what is there already is not written
/// again, and stays when the `SteamCMD` has nothing usable.
#[cfg(unix)]
pub fn publish(root: &Path, home: &str) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let from = Confined::open_root(root.join(home)).map_err(io::Error::other)?;
    let steam = Confined::open_root(root).map_err(io::Error::other)?;
    let open_to_all = |rel: &str, mode: u32| {
        std::fs::set_permissions(root.join(rel), std::fs::Permissions::from_mode(mode))
    };
    for library in &LIBRARIES {
        let rel = format!("{}/{}", SteamLayout::CLIENT, library.source);
        let folder = rel.rsplit_once('/').map_or("", |(folder, _)| folder);
        let there = steam.kind(&rel).map_err(io::Error::other)?;
        let bytes = source_of(&from, library);
        if bytes.is_none() && there != Some(EntryKind::File) {
            continue;
        }
        steam.create_dir_all(folder).map_err(io::Error::other)?;
        // The umask of the task closes both to Woven. A run that ended early may have left them
        // closed, so the modes are set every time.
        open_to_all(SteamLayout::CLIENT, 0o755)?;
        open_to_all(folder, 0o755)?;
        if let Some(bytes) = bytes
            && !matches!(read(&steam, &rel), Ok(Some(old)) if old == bytes)
        {
            gw_common::atomic::write(&steam, &rel, &bytes).map_err(io::Error::other)?;
        }
        open_to_all(&rel, 0o644)?;
    }
    Ok(())
}

/// Where the copies are below the home folder `home`. They come back at every start, so nothing
/// has to keep them.
pub fn copies(home: &str) -> impl Iterator<Item = String> {
    LIBRARIES.iter().map(move |library| {
        if home.is_empty() {
            library.target.to_owned()
        } else {
            format!("{home}/{}", library.target)
        }
    })
}

/// Brings the libraries in the home folder `home` (relative to `install_dir`, empty for the
/// folder itself) up to date with those in `published`, and gives them to the game. A link or
/// special file in the way is refused. A library that is not published, or that Woven cannot
/// read, leaves the copy that is there alone.
pub fn place(
    published: &Path,
    install_dir: &Path,
    home: &str,
    owner: &dyn OwnershipHandBack,
) -> io::Result<Placed> {
    let source = if published.is_dir() {
        Some(Confined::open_root(published).map_err(io::Error::other)?)
    } else {
        None
    };
    let root = Confined::open_root(install_dir).map_err(io::Error::other)?;
    let mut placed = Placed::default();
    for (library, target) in LIBRARIES.iter().zip(copies(home)) {
        let bytes = source
            .as_ref()
            .and_then(|source| source_of(source, library));
        let Some(bytes) = bytes else {
            placed.missing += usize::from(root.kind(&target).map_err(io::Error::other)?.is_none());
            continue;
        };
        if read(&root, &target)?.as_ref() == Some(&bytes) {
            continue;
        }
        if let Some((folder, _)) = target.rsplit_once('/') {
            root.create_dir_all(folder).map_err(io::Error::other)?;
        }
        gw_common::atomic::write(&root, &target, &bytes).map_err(io::Error::other)?;
        owner.hand_back(&root, &target)?;
        placed.written += 1;
    }
    Ok(placed)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::runtime::isolation::GameOwnerHandBack;

    fn library(class: u8, version: &str) -> Vec<u8> {
        let mut bytes = b"\x7fELF".to_vec();
        bytes.push(class);
        bytes.extend(version.as_bytes());
        bytes
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_copy_is_placed_in_the_home_folder_and_renewed() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, server) = (tmp.path().join("client"), tmp.path().join("server"));
        std::fs::create_dir_all(&server).unwrap();
        let owner = GameOwnerHandBack::default();
        // Nothing on the host yet: the start goes on and says so.
        let placed = place(&client, &server, "", &owner).unwrap();
        assert_eq!((placed.written, placed.missing), (0, 2));

        write(&client.join("linux64/steamclient.so"), &library(2, "one"));
        write(&client.join("linux32/steamclient.so"), &library(1, "one"));
        for (home, version) in [("", "one"), ("", "two"), ("data/home", "two")] {
            write(&client.join("linux64/steamclient.so"), &library(2, version));
            let first = place(&client, &server, home, &owner).unwrap();
            assert!(first.written >= 1 && first.missing == 0, "{home} {version}");
            assert_eq!(
                place(&client, &server, home, &owner).unwrap(),
                Placed::default()
            );
            let copy = server.join(home).join(".steam/sdk64/steamclient.so");
            assert!(std::fs::symlink_metadata(&copy).unwrap().is_file());
            assert_eq!(std::fs::read(&copy).unwrap(), library(2, version));
        }

        // What is not a 64-bit library, or gone, leaves the copy alone.
        for bad in [&b"text"[..], &library(1, "x")] {
            write(&client.join("linux64/steamclient.so"), bad);
            assert_eq!(
                place(&client, &server, "", &owner).unwrap(),
                Placed::default()
            );
        }
        std::fs::remove_dir_all(&client).unwrap();
        assert_eq!(
            place(&client, &server, "", &owner).unwrap(),
            Placed::default()
        );
        let copy = server.join(".steam/sdk64/steamclient.so");
        assert_eq!(std::fs::read(copy).unwrap(), library(2, "two"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_way_is_refused_and_what_it_names_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, server) = (tmp.path().join("client"), tmp.path().join("server"));
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(server.join(".steam")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        write(&client.join("linux64/steamclient.so"), &library(2, "one"));
        std::os::unix::fs::symlink(&outside, server.join(".steam/sdk64")).unwrap();
        assert!(place(&client, &server, "", &GameOwnerHandBack::default()).is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_regular_file_counts_as_the_copy_and_nothing_waits_for_another() {
        let tmp = tempfile::tempdir().unwrap();
        let (client, server) = (tmp.path().join("client"), tmp.path().join("server"));
        write(&client.join("linux64/steamclient.so"), &library(2, "one"));
        write(&server.join("own.so"), &library(2, "one"));
        let target = server.join(".steam/sdk64/steamclient.so");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let refused = || {
            let (client, server) = (client.clone(), server.clone());
            let (done, result) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                done.send(place(&client, &server, "", &GameOwnerHandBack::default()))
            });
            let result = result
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the start waits for another process");
            result.unwrap_err().to_string()
        };
        crate::test_support::fifo(&target);
        assert!(refused().contains("not a regular file"));
        std::fs::remove_file(&target).unwrap();
        // The same bytes behind a link are no copy.
        std::os::unix::fs::symlink("../../own.so", &target).unwrap();
        assert!(refused().contains("not a regular file"));
        assert!(std::fs::symlink_metadata(&target).unwrap().is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn a_published_library_becomes_readable_again_and_survives_a_bad_source() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mode = |rel: &str| {
            let meta = std::fs::metadata(root.join(rel)).unwrap();
            meta.permissions().mode() & 0o777
        };
        let close = |rel: &str, mode: u32| {
            std::fs::set_permissions(root.join(rel), std::fs::Permissions::from_mode(mode))
                .unwrap();
        };
        let (source, copy) = (
            root.join("anonymous/linux64/steamclient.so"),
            root.join("client/linux64/steamclient.so"),
        );
        write(&source, &library(2, "one"));
        write(
            &root.join("anonymous/linux32/steamclient.so"),
            &library(1, "one"),
        );
        publish(root, "anonymous").unwrap();
        // A run that ended between the write and the modes, and then the same library again.
        close("client/linux64/steamclient.so", 0o600);
        close("client/linux64", 0o700);
        close("client", 0o700);
        publish(root, "anonymous").unwrap();
        assert_eq!(mode("client"), 0o755);
        assert_eq!(mode("client/linux64"), 0o755);
        assert_eq!(mode("client/linux64/steamclient.so"), 0o644);

        // A source that is no file keeps the copy, opens it, and does not stop the next one.
        std::fs::remove_file(&source).unwrap();
        crate::test_support::fifo(&source);
        close("client/linux64/steamclient.so", 0o600);
        write(
            &root.join("anonymous/linux32/steamclient.so"),
            &library(1, "two"),
        );
        publish(root, "anonymous").unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), library(2, "one"));
        assert_eq!(mode("client/linux64/steamclient.so"), 0o644);
        let other = std::fs::read(root.join("client/linux32/steamclient.so")).unwrap();
        assert_eq!(other, library(1, "two"));

        // Woven that cannot read the published one leaves the copy of the game alone.
        let server = root.join("server");
        write(
            &server.join(".steam/sdk64/steamclient.so"),
            &library(2, "old"),
        );
        std::fs::remove_file(&copy).unwrap();
        crate::test_support::fifo(&copy);
        let placed = place(
            &root.join("client"),
            &server,
            "",
            &GameOwnerHandBack::default(),
        );
        assert_eq!(
            (placed.as_ref().unwrap().written, placed.unwrap().missing),
            (1, 0)
        );
        let kept = std::fs::read(server.join(".steam/sdk64/steamclient.so")).unwrap();
        assert_eq!(kept, library(2, "old"));
    }

    #[cfg(unix)]
    #[test]
    fn the_libraries_of_a_login_are_published_for_woven_and_nothing_else_is() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("anonymous/config/config.vdf"), b"login");
        publish(root, "anonymous").unwrap();
        assert!(!root.join("client").exists());
        write(
            &root.join("anonymous/linux64/steamclient.so"),
            &library(2, "one"),
        );
        write(
            &root.join("anonymous/linux32/steamclient.so"),
            b"not a library",
        );
        publish(root, "anonymous").unwrap();
        let mode = |rel: &str| {
            let meta = std::fs::metadata(root.join(rel)).unwrap();
            meta.permissions().mode() & 0o777
        };
        assert_eq!(mode("client"), 0o755);
        assert_eq!(mode("client/linux64"), 0o755);
        assert_eq!(mode("client/linux64/steamclient.so"), 0o644);
        assert!(!root.join("client/linux32").exists());
        write(
            &root.join("anonymous/linux64/steamclient.so"),
            &library(2, "two"),
        );
        publish(root, "anonymous").unwrap();
        let bytes = std::fs::read(root.join("client/linux64/steamclient.so")).unwrap();
        assert_eq!(bytes, library(2, "two"));
    }
}
