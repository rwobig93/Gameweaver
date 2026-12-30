#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use gw_common::paths::Confined;
use gw_gamedef::Definition;

use super::{
    INSTALLED_LIST, InstallError, MANIFEST, Merged, PREVIOUS_DIR, STAGING_DIR, SavePaths, discard,
    merge, recover, restore_previous,
};

thread_local! {
    /// Changes left until the test process "dies".
    static STEPS: Cell<Option<usize>> = const { Cell::new(None) };
}

pub(super) fn step() {
    let left = STEPS.get();
    assert_ne!(left, Some(0), "interrupted");
    STEPS.set(left.map(|n| n - 1));
}

/// Runs `work` and ends it before its change number `steps`. `None` when it was interrupted.
fn interrupted<T>(steps: usize, work: impl FnOnce() -> T) -> Option<T> {
    STEPS.set(Some(steps));
    let done = catch_unwind(AssertUnwindSafe(work));
    STEPS.set(None);
    done.ok()
}

struct Server {
    dir: tempfile::TempDir,
    install: Confined,
    saves: SavePaths,
}

/// Every file with its content and every folder of the server, without Woven's own.
type Files = BTreeMap<String, Option<String>>;

impl Server {
    /// A server whose definition has the save path `game/saves`.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("server")).unwrap();
        std::fs::write(dir.path().join("outside.txt"), "outside").unwrap();
        let install = Confined::open_root(dir.path().join("server")).unwrap();
        let definition: Definition = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "resources": [{ "key": "saves", "kind": "save_path_root", "content": "ignore",
                "path_windows": "game/saves", "path_linux": "game/saves" }],
        }))
        .unwrap();
        Self {
            dir,
            install,
            saves: SavePaths::of([&definition]),
        }
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.install.root().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.install.root().join(path)).ok()
    }

    fn mkdir(&self, path: &str) {
        std::fs::create_dir_all(self.install.root().join(path)).unwrap();
    }

    /// Installs `files` as version `to` over `from`; a path that ends in `/` is a folder.
    fn install(
        &self,
        from: Option<&str>,
        to: &str,
        files: &[(&str, &str)],
    ) -> Result<Merged, InstallError> {
        let recovered = recover(&self.install, from)?;
        let from = match recovered {
            Some(recovered) => recovered.version,
            None => from.map(str::to_owned),
        };
        let stage = format!("{STAGING_DIR}/{to}");
        if self.install.kind(&stage)?.is_some() {
            self.install.remove(&stage)?;
        }
        self.mkdir(&stage);
        for (path, content) in files {
            match path.strip_suffix('/') {
                Some(folder) => self.mkdir(&format!("{stage}/{folder}")),
                None => self.write(&format!("{stage}/{path}"), content),
            }
        }
        merge(&self.install, &stage, &self.saves, from, to)
    }

    fn rollback(&self) -> Result<Option<String>, InstallError> {
        let version = restore_previous(&self.install)?;
        discard(&self.install)?;
        Ok(version)
    }

    fn files(&self) -> Files {
        fn walk(root: &Path, below: &str, out: &mut Files) {
            for entry in std::fs::read_dir(root.join(below)).unwrap() {
                let entry = entry.unwrap();
                let path = super::join(below, &entry.file_name().to_string_lossy());
                if path == ".gameweaver" {
                    continue;
                }
                let content = if entry.file_type().unwrap().is_dir() {
                    walk(root, &path, out);
                    None
                } else {
                    Some(std::fs::read_to_string(entry.path()).unwrap())
                };
                out.insert(path, content);
            }
        }
        let mut out = Files::new();
        walk(self.install.root(), "", &mut out);
        out
    }

    fn outside_is_untouched(&self) {
        let outside = std::fs::read_to_string(self.dir.path().join("outside.txt")).unwrap();
        assert_eq!(outside, "outside");
        assert_eq!(std::fs::read_dir(self.dir.path()).unwrap().count(), 2);
    }
}

const V1: &[(&str, &str)] = &[
    ("game/server", "v1"),
    ("game/old/a.lib", "a1"),
    ("game/old/deep/b.lib", "b1"),
    ("game/saves/default.zip", "default 1"),
    ("game/tool", "a file in v1"),
    ("game/assets/x", "a folder in v1"),
    ("manifest.json", "of the game, v1"),
];
const V2: &[(&str, &str)] = &[
    ("game/server", "v2"),
    ("game/new/c.lib", "c2"),
    ("game/empty/", ""),
    ("game/saves/default.zip", "default 2"),
    ("game/tool/part", "a folder in v2"),
    ("game/assets", "a file in v2"),
    ("manifest.json", "of the game, v2"),
];

/// Version 1 with what a game and its user add.
fn played() -> Server {
    let server = Server::new();
    server.install(None, "1", V1).unwrap();
    server.write("game/saves/world.zip", "world");
    server.write("game/old/deep/notes.txt", "mine");
    server.write("mods/m.jar", "mod");
    server
}

#[test]
fn an_update_replaces_what_installs_wrote_and_a_rollback_restores_it_exactly() {
    let server = played();
    let before = server.files();
    let list = server.read(INSTALLED_LIST);

    let merged = server.install(Some("1"), "2", V2).unwrap();

    assert!(merged.kept.is_empty(), "{merged:?}");
    let expected: Files = [
        ("game", None),
        ("game/assets", Some("a file in v2")),
        ("game/empty", None),
        ("game/new", None),
        ("game/new/c.lib", Some("c2")),
        ("game/old", None),
        ("game/old/deep", None),
        ("game/old/deep/notes.txt", Some("mine")),
        ("game/saves", None),
        ("game/saves/default.zip", Some("default 2")),
        ("game/saves/world.zip", Some("world")),
        ("game/server", Some("v2")),
        ("game/tool", None),
        ("game/tool/part", Some("a folder in v2")),
        ("manifest.json", Some("of the game, v2")),
        ("mods", None),
        ("mods/m.jar", Some("mod")),
    ]
    .map(|(path, content)| (path.to_owned(), content.map(str::to_owned)))
    .into();
    assert_eq!(server.files(), expected);

    server.write("game/new/log.txt", "since");
    assert_eq!(server.rollback().unwrap().as_deref(), Some("1"));
    let mut restored = before;
    restored.insert("game/new".into(), None);
    restored.insert("game/new/log.txt".into(), Some("since".into()));
    assert_eq!(server.files(), restored);
    assert_eq!(server.read(INSTALLED_LIST), list);
    let again = server.rollback().unwrap_err();
    assert_eq!(again.code(), "no_previous");
}

#[test]
fn an_interruption_at_any_step_is_undone_by_a_rollback_and_by_the_next_update() {
    let clean = played();
    let before = clean.files();
    clean.install(Some("1"), "2", V2).unwrap();
    let after = clean.files();
    let mut finished = false;
    for steps in 0..200 {
        let server = played();
        if interrupted(steps, || server.install(Some("1"), "2", V2).unwrap()).is_some() {
            finished = true;
            break;
        }
        match server.rollback() {
            // The update had not begun, so this is the rollback of the first install.
            Ok(None) => assert_eq!(server.read("game/server"), None),
            Ok(version) => {
                assert_eq!(version.as_deref(), Some("1"));
                assert_eq!(server.files(), before, "rollback after {steps} steps");
            }
            // The files of the version before were gone already, and nothing had changed yet.
            Err(error) => {
                assert_eq!(error.code(), "no_previous");
                assert_eq!(server.files(), before, "no rollback after {steps} steps");
            }
        }

        let server = played();
        interrupted(steps, || server.install(Some("1"), "2", V2).unwrap());
        let merged = server.install(Some("1"), "2", V2).unwrap();
        assert!(merged.set_aside.is_none(), "{steps}: {merged:?}");
        assert_eq!(server.files(), after, "update after {steps} steps");
        server.rollback().unwrap();
        assert_eq!(server.files(), before, "both after {steps} steps");
    }
    assert!(finished);
}

#[test]
fn an_interrupted_rollback_can_be_repeated_and_the_next_update_ends_it() {
    let updated = || {
        let server = played();
        server.install(Some("1"), "2", V2).unwrap();
        server
    };
    let before = played().files();
    let after = updated().files();
    let mut finished = false;
    for steps in 0..200 {
        let server = updated();
        if interrupted(steps, || server.rollback().unwrap()).is_some() {
            finished = true;
            break;
        }
        match server.rollback() {
            Ok(version) => assert_eq!(version.as_deref(), Some("1")),
            Err(error) => assert_eq!(error.code(), "no_previous"),
        }
        assert_eq!(server.files(), before, "after {steps} steps");

        // The recorded version is still the second one.
        let server = updated();
        interrupted(steps, || server.rollback().unwrap());
        server.install(Some("2"), "2", V2).unwrap();
        assert_eq!(server.files(), after, "update after {steps} steps");
    }
    assert!(finished);
}

#[test]
fn an_update_that_was_not_recorded_is_undone_first() {
    let server = played();
    let before = server.files();
    server.install(Some("1"), "2", V2).unwrap();
    server.install(Some("1"), "3", V2).unwrap();
    assert_eq!(server.rollback().unwrap().as_deref(), Some("1"));
    assert_eq!(server.files(), before);
}

#[test]
fn a_shipped_save_that_changed_stays() {
    let server = played();
    server.write("game/saves/default.zip", "played");
    let merged = server.install(Some("1"), "2", V2).unwrap();
    assert_eq!(merged.kept, ["game/saves/default.zip"]);
    let save = || server.read("game/saves/default.zip");
    assert_eq!(save().as_deref(), Some("played"));

    // Neither a version without the file nor a rollback takes it.
    server
        .install(Some("2"), "3", &[("game/server", "v3")])
        .unwrap();
    assert_eq!(save().as_deref(), Some("played"));
    server.rollback().unwrap();
    assert_eq!(save().as_deref(), Some("played"));

    // One that is placed and then played on is not rolled back either.
    let server = played();
    server.install(Some("1"), "2", V2).unwrap();
    server.write("game/saves/default.zip", "played on v2");
    server.rollback().unwrap();
    let save = server.read("game/saves/default.zip");
    assert_eq!(save.as_deref(), Some("played on v2"));

    // Gone from the new version, but played on.
    let server = played();
    server.write("game/saves/default.zip", "played");
    let merged = server.install(Some("1"), "2", &V2[..2]).unwrap();
    assert_eq!(merged.kept, ["game/saves/default.zip"]);
}

/// What the version before this one left after `files` were installed over `replaced`.
fn as_first_format(server: &Server, version: Option<&str>, replaced: &[&str], added: &[&str]) {
    let manifest = serde_json::json!({
        "version": version, "replaced": replaced, "added": added,
    });
    server.write(MANIFEST, &manifest.to_string());
}

#[test]
fn without_a_list_nothing_is_deleted() {
    let server = Server::new();
    for (path, content) in V1.iter().filter(|(path, _)| !path.contains("/assets")) {
        server.write(path, content);
    }
    server.write("game/saves/world.zip", "world");
    as_first_format(&server, None, &[], &["game", "manifest.json"]);
    let before = server.files();

    let merged = server.install(Some("1"), "2", V2).unwrap();

    assert_eq!(merged.kept, ["game/saves/default.zip"]);
    assert!(merged.set_aside.is_none(), "it held no files");
    let after = server.files();
    for path in [
        "game/old/a.lib",
        "game/old/deep/b.lib",
        "game/saves/default.zip",
    ] {
        assert_eq!(after[path], before[path], "{path}");
    }
    assert_eq!(after["game/server"].as_deref(), Some("v2"));
    server.rollback().unwrap();
    assert_eq!(server.files(), before);
}

#[test]
fn folders_an_older_woven_replaced_are_never_deleted() {
    let updated = || {
        let server = Server::new();
        server.write("game/server", "v2");
        server.write("game/saves/new.zip", "since the update");
        server.write(&format!("{PREVIOUS_DIR}/game/server"), "v1");
        server.write(&format!("{PREVIOUS_DIR}/game/saves/world.zip"), "world");
        as_first_format(&server, Some("1"), &["game"], &["extra"]);
        server.write("extra/x", "v2");
        // Left by a newer Woven before the older one took over: it no longer matches.
        server.write(
            INSTALLED_LIST,
            r#"{"files":{"game/saves/new.zip":null,"extra/x":null}}"#,
        );
        server
    };
    let server = updated();
    let merged = server
        .install(Some("2"), "3", &[("game/server", "v3")])
        .unwrap();
    let kept = merged.set_aside.unwrap();
    assert_eq!(kept, ".gameweaver/kept/1");
    let world = server.read(&format!("{kept}/game/saves/world.zip"));
    assert_eq!(world.as_deref(), Some("world"));
    assert_eq!(server.read("extra/x").as_deref(), Some("v2"));

    let server = updated();
    assert_eq!(server.rollback().unwrap().as_deref(), Some("1"));
    assert_eq!(server.read("game/server").as_deref(), Some("v1"));
    assert_eq!(
        server.read("game/saves/world.zip").as_deref(),
        Some("world")
    );
    let since = server.read(".gameweaver/kept/1/game/saves/new.zip");
    assert_eq!(since.as_deref(), Some("since the update"));
    assert!(server.read("extra/x").is_none());
}

#[test]
fn a_file_of_the_user_in_the_way_stops_the_update_before_a_change() {
    // The new version has a file where the user keeps files in a folder.
    let server = played();
    server.write("game/assets/mine", "mine");
    let before = server.files();
    let error = server.install(Some("1"), "2", V2).unwrap_err();
    assert_eq!(error.code(), "install_path_conflict");
    assert!(error.to_string().contains("game/assets/mine"), "{error}");
    assert_eq!(server.files(), before);

    // A save is where the new version has a folder.
    let server = played();
    server.write("game/saves/slot", "save");
    let before = server.files();
    let error = server
        .install(Some("1"), "2", &[("game/saves/slot/a", "")])
        .unwrap_err();
    assert_eq!(error.code(), "install_path_conflict");
    assert_eq!(server.files(), before);

    // A rollback that needs the place of a newer file does not begin.
    let server = played();
    server.install(Some("1"), "2", V2).unwrap();
    server.write("game/tool/mine", "mine");
    let before = server.files();
    let error = server.rollback().unwrap_err();
    assert_eq!(error.code(), "install_path_conflict");
    assert_eq!(server.files(), before);
}

#[test]
fn a_hostile_list_reaches_nothing_outside() {
    for bad in ["../outside.txt", "/etc/passwd", ".gameweaver/x", "C:/x"] {
        let server = played();
        let list = serde_json::json!({ "files": { "game/server": null, bad: null } });
        server.write(INSTALLED_LIST, &list.to_string());
        server.write(".gameweaver/x", "woven");
        server
            .install(Some("1"), "2", &[("game/other", "v2")])
            .unwrap();
        // The whole list is dropped, so nothing counts as installed.
        assert_eq!(server.read("game/server").as_deref(), Some("v1"), "{bad}");
        assert_eq!(server.read(".gameweaver/x").as_deref(), Some("woven"));
        server.outside_is_untouched();

        let manifest = |lists: serde_json::Value| {
            let mut manifest = serde_json::json!({
                "format": 2, "version": "1", "placed": true, "replaced": [], "added": [],
            });
            let lists = lists.as_object().unwrap().clone();
            manifest.as_object_mut().unwrap().extend(lists);
            server.write(MANIFEST, &manifest.to_string());
        };
        for field in ["replaced", "added", "folders", "emptied"] {
            manifest(serde_json::json!({ field: [bad] }));
            assert!(server.rollback().is_err(), "{field} {bad}");
            server.outside_is_untouched();
        }
    }
}

/// Makes `link` a link to the folder `target`; false where the system does not allow it.
fn link_dir(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .args([link, target].map(|path| path.to_string_lossy().replace('/', "\\")))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }
    true
}

#[test]
fn a_linked_folder_is_never_entered() {
    for inside in [true, false] {
        let server = played();
        let root = server.install.root().to_owned();
        let target = if inside {
            root.join("elsewhere")
        } else {
            server.dir.path().join("elsewhere")
        };
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("default.zip"), "world elsewhere").unwrap();
        std::fs::write(target.join("server"), "not a server").unwrap();
        let same = || {
            let read = |name: &str| std::fs::read_to_string(target.join(name)).unwrap();
            assert_eq!(read("default.zip"), "world elsewhere");
            assert_eq!(read("server"), "not a server");
            assert_eq!(std::fs::read_dir(&target).unwrap().count(), 2);
        };

        // Saves kept elsewhere stay there; the version does not add to them.
        std::fs::remove_dir_all(root.join("game/saves")).unwrap();
        assert!(link_dir(&target, &root.join("game/saves")));
        let merged = server.install(Some("1"), "2", V2).unwrap();
        assert_eq!(merged.kept, ["game/saves/default.zip"]);
        same();
        server.rollback().unwrap();
        same();

        // A program folder that is a link stops the update.
        std::fs::rename(root.join("game"), root.join("real")).unwrap();
        assert!(link_dir(&target, &root.join("game")));
        let error = server.install(Some("1"), "2", V2).unwrap_err();
        assert_eq!(error.code(), "install_linked_folder");
        // The files of the last install below the link are not looked for there.
        server.install(Some("1"), "2", &[("other", "")]).unwrap();
        same();
    }
}

#[cfg(windows)]
#[test]
fn other_spellings_are_the_same_files_and_a_rollback_restores_the_names() {
    let server = played();
    server.write("game/saves/default.zip", "played");
    let before = server.files();
    let v2 = [
        ("Game/SERVER", "v2"),
        ("Game/Saves/Default.zip", "default 2"),
        ("GAME/Old/a.LIB", "a2"),
    ];
    let merged = server.install(Some("1"), "2", &v2).unwrap();
    assert_eq!(merged.kept, ["game/saves/default.zip"]);
    let after = server.files();
    assert_eq!(after["game/SERVER"].as_deref(), Some("v2"));
    assert_eq!(after["game/old/a.LIB"].as_deref(), Some("a2"));
    assert_eq!(after["game/saves/world.zip"].as_deref(), Some("world"));
    assert!(!after.contains_key("game/server"));
    server.rollback().unwrap();
    assert_eq!(server.files(), before);
}

#[cfg(unix)]
#[test]
fn a_linked_file_is_replaced_as_a_link() {
    let server = played();
    let outside = server.dir.path().join("outside.txt");
    let link = server.install.root().join("game/server");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    server.install(Some("1"), "2", V2).unwrap();
    assert_eq!(server.read("game/server").as_deref(), Some("v2"));
    server.outside_is_untouched();
    server.rollback().unwrap();
    assert_eq!(std::fs::read_link(&link).unwrap(), outside);
    server.outside_is_untouched();
}
