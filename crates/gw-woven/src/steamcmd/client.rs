//! The Steam client library for Linux games that load it from the home folder of their user.
//!
//! Some servers do not ship `steamclient.so` and look for `~/.steam/sdk64/steamclient.so` (or
//! `sdk32`), where the Steam client puts it. A definition with `steam_client` gets a copy there.
//!
//! The library comes with `SteamCMD`, which renews itself. The home of a login is private to the
//! `SteamCMD` account, so the task that ran `SteamCMD` publishes both libraries next to the homes
//! ([`publish`]), where Woven can read them. Before each start Woven brings the copy in the
//! server's home folder up to date ([`place`]). It is a file of its own, never a link: the game
//! account cannot reach the folder of `SteamCMD`, and a link would be removed by the next update.

use std::io::{self, Read as _};
use std::path::Path;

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

/// The library at `rel`; `None` when there is none.
fn read(root: &Confined, rel: &str) -> io::Result<Option<Vec<u8>>> {
    if root.kind(rel).map_err(io::Error::other)?.is_none() {
        return Ok(None);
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

/// Copies the libraries of the `SteamCMD` in `<root>/<home>` to `<root>/client`, readable for
/// Woven. Runs as the `SteamCMD` account after each run; what is there already is not written
/// again.
#[cfg(unix)]
pub fn publish(root: &Path, home: &str) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let from = Confined::open_root(root.join(home)).map_err(io::Error::other)?;
    let steam = Confined::open_root(root).map_err(io::Error::other)?;
    let open_to_all = |rel: &str, mode: u32| {
        std::fs::set_permissions(root.join(rel), std::fs::Permissions::from_mode(mode))
    };
    for library in &LIBRARIES {
        let Some(bytes) = read(&from, library.source)? else {
            continue;
        };
        if !is_library(&bytes, library.class) {
            tracing::warn!(
                file = library.source,
                "not a library for this system; not published"
            );
            continue;
        }
        let rel = format!("{}/{}", SteamLayout::CLIENT, library.source);
        if read(&steam, &rel)?.as_ref() == Some(&bytes) {
            continue;
        }
        let folder = rel.rsplit_once('/').map_or("", |(folder, _)| folder);
        steam.create_dir_all(folder).map_err(io::Error::other)?;
        // The umask of the task closes both to Woven.
        open_to_all(SteamLayout::CLIENT, 0o755)?;
        open_to_all(folder, 0o755)?;
        gw_common::atomic::write(&steam, &rel, &bytes).map_err(io::Error::other)?;
        open_to_all(&rel, 0o644)?;
    }
    Ok(())
}

/// Brings the libraries in the home folder `home` (relative to `install_dir`, empty for the
/// folder itself) up to date with those in `published`, and gives them to the game. A link in
/// the way is refused. A library that is not published leaves the copy that is there alone.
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
    for library in &LIBRARIES {
        let target = if home.is_empty() {
            library.target.to_owned()
        } else {
            format!("{home}/{}", library.target)
        };
        let bytes = match &source {
            Some(source) => read(source, library.source)?,
            None => None,
        };
        let Some(bytes) = bytes.filter(|bytes| is_library(bytes, library.class)) else {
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
