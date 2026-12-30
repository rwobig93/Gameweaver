#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use gw_common::paths::Confined;
use gw_gamedef::Definition;

use super::{
    INSTALLED_LIST, InstallError, KEPT_DIR, MANIFEST, Merged, PREVIOUS_DIR, PREVIOUS_FILES,
    STAGING_DIR, SavePaths, Staged, discard, merge, recover, restore_previous, sha256_of,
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
        let (from, undone) = match recovered {
            Some(recovered) => (recovered.version, recovered.merged),
            None => (from.map(str::to_owned), Merged::default()),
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
        // Of the others the merge takes the hash itself.
        let known = files.iter().filter(|(path, _)| !path.ends_with('/'));
        let hashes = known
            .step_by(2)
            .map(|(path, _)| {
                let sha256 = sha256_of(&self.install, &format!("{stage}/{path}")).unwrap();
                ((*path).to_owned(), sha256)
            })
            .collect();
        let staged = Staged {
            root: &stage,
            hashes,
        };
        let mut merged = merge(&self.install, &staged, &self.saves, from, to)?;
        merged.add(undone);
        Ok(merged)
    }

    fn rollback(&self) -> Result<Option<String>, InstallError> {
        Ok(self.roll_back()?.0)
    }

    fn roll_back(&self) -> Result<(Option<String>, Merged), InstallError> {
        let back = restore_previous(&self.install)?;
        discard(&self.install)?;
        Ok((back.version, back.merged))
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
            Ok(version) => {
                assert_eq!(version.as_deref(), Some("1"));
                assert_eq!(server.files(), before, "rollback after {steps} steps");
            }
            // Nothing had changed yet, and there is no version before the first install.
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
        manifest(serde_json::json!({ "hashes": { bad: "00" } }));
        assert!(server.rollback().is_err(), "hashes {bad}");
        for dir in [bad, ".gameweaver/kept/..", ".gameweaver/kept/1/../../x"] {
            manifest(serde_json::json!({ "set_aside": { "dir": dir, "files": ["game/x"] } }));
            assert!(server.rollback().is_err(), "{dir}");
        }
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

/// One file and what happens to it.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy)]
struct Case {
    number: u8,
    /// Shipped by the first version.
    old: bool,
    /// Shipped by the second version, with other content.
    new: bool,
    /// Somebody wrote it before the update; else it is as the first version placed it, if at all.
    changed: bool,
    /// The game writes it after the update, also where the update left no file.
    written: bool,
    /// In a save path.
    save: bool,
    /// Shipped by the third version, with other content again.
    third: bool,
}

const BEFORE: &str = "written before the update";
const AFTER: &str = "written after the update";

impl Case {
    const fn of(number: u8) -> Self {
        const fn bit(number: u8, bit: u8) -> bool {
            number & (1 << bit) != 0
        }
        Self {
            number,
            old: bit(number, 0),
            new: bit(number, 1),
            changed: bit(number, 2),
            written: bit(number, 3),
            save: bit(number, 4),
            third: bit(number, 5),
        }
    }

    fn path(self) -> String {
        let folder = if self.save { "game/saves" } else { "game" };
        format!("{folder}/part{:02}", self.number)
    }

    /// The update took the file away or put another one in its place.
    const fn moves(self, list: bool) -> bool {
        let own = self.old && !self.changed;
        (self.old || self.changed) && !self.save && (self.new || (own && list))
    }
}

/// A server that has one file for every combination, with what is known about its first install.
struct Scene {
    server: Server,
    cases: Vec<Case>,
    /// The first version was installed by a Woven that keeps a list.
    list: bool,
}

/// What somebody wrote and may expect to find.
type Writes = Vec<(Case, &'static str)>;

impl Scene {
    /// The first version with what was written to it.
    fn new(list: bool, cases: &[Case]) -> Self {
        let server = Server::new();
        let scene = Self {
            server,
            cases: cases.to_vec(),
            list,
        };
        scene.update(None, 1);
        if !list {
            std::fs::remove_file(scene.server.install.root().join(INSTALLED_LIST)).unwrap();
            as_first_format(&scene.server, None, &[], &["game"]);
        }
        for case in scene.cases.iter().filter(|case| case.changed) {
            scene.server.write(&case.path(), BEFORE);
        }
        scene
    }

    fn update(&self, from: Option<&str>, to: usize) -> Merged {
        let (name, content) = [("1", "v1"), ("2", "v2"), ("3", "v3")][to - 1];
        let cases = self.cases.iter();
        let shipped = cases.filter(|case| [case.old, case.new, case.third][to - 1]);
        let paths: Vec<String> = shipped.map(|case| case.path()).collect();
        let mut files = vec![("game/server", content)];
        files.extend(paths.iter().map(|path| (path.as_str(), content)));
        self.server.install(from, name, &files).unwrap()
    }

    fn holds(&self, case: Case, content: &str) -> bool {
        self.server.read(&case.path()).as_deref() == Some(content)
    }

    /// Lets the game write; returns everything written so far. What it wrote over is its own.
    fn play(&self) -> Writes {
        let mut writes = Writes::new();
        for case in self.cases.iter().copied() {
            if case.changed && !(case.written && self.holds(case, BEFORE)) {
                writes.push((case, BEFORE));
            }
            if case.written {
                self.server.write(&case.path(), AFTER);
                writes.push((case, AFTER));
            }
        }
        writes
    }

    /// The only files that may be lost, when a version ships them again: there is no list of the
    /// first version, so it is not known whether they are its own. They wait for a rollback until
    /// the next update.
    const fn is_unknown(&self, case: Case) -> bool {
        !self.list && !case.save
    }

    /// Everything written is at its place or in the folder that is never emptied, and `told`
    /// names a file that is not at its place.
    fn check(&self, when: &str, writes: &Writes, told: Option<&Merged>) {
        let kept = self.kept();
        for (case, content) in writes {
            if self.holds(*case, content) {
                continue;
            }
            let path = case.path();
            assert!(
                kept.iter()
                    .any(|(at, found)| at.ends_with(&path) && found == content),
                "{when}, list {}: `{content}` is gone: {case:?} {kept:?}",
                self.list
            );
            if let Some(told) = told {
                assert!(
                    told.moved.iter().any(|at| at.ends_with(&path)),
                    "{when}, list {}: nobody is told: {case:?} {told:?}",
                    self.list
                );
            }
        }
    }

    /// What lies in the folder for files that nobody may delete, with its content.
    fn kept(&self) -> Vec<(String, String)> {
        let install = &self.server.install;
        let mut files = Vec::new();
        if install.kind(KEPT_DIR).unwrap().is_some() {
            super::files_below(install, KEPT_DIR, "", &mut |path, kind| {
                if kind == gw_common::fs_meta::EntryKind::File {
                    let content = self.server.read(&format!("{KEPT_DIR}/{path}")).unwrap();
                    files.push((path, content));
                }
                Ok(())
            })
            .unwrap();
        }
        files
    }
}

/// Gameweaver deletes and replaces only what it can prove to be a file it placed itself and that
/// nobody changed since. Everything else stays, or moves to a folder that is never emptied and is
/// named.
#[test]
fn no_file_that_somebody_wrote_is_ever_lost() {
    let cases: Vec<Case> = (0..64).map(Case::of).collect();
    for list in [true, false] {
        // The third install empties the previous directory of the second.
        let scene = Scene::new(list, &cases);
        let told = scene.update(Some("1"), 2);
        let mut lost = 0;
        for case in cases.iter().copied().filter(|case| case.changed) {
            if scene.is_unknown(case) && case.new {
                // Still there for a rollback, and gone with the next update.
                let previous = format!("{PREVIOUS_FILES}/{}", case.path());
                let waits = scene.server.read(&previous);
                assert_eq!(waits.as_deref(), Some(BEFORE), "{case:?}");
                lost += 1;
            } else {
                scene.check("update", &vec![(case, BEFORE)], Some(&told));
            }
            // In the saves what somebody wrote wins, elsewhere the file of the new version.
            assert_eq!(
                scene.holds(case, BEFORE),
                case.save || !case.new,
                "{case:?}"
            );
        }
        assert_eq!(lost, if list { 0 } else { 8 }, "changed and shipped again");
        let mut writes = scene.play();
        writes
            .retain(|(case, content)| !(scene.is_unknown(*case) && case.new && *content == BEFORE));
        scene.update(Some("2"), 3);
        scene.update(Some("3"), 3);
        scene.check("second update", &writes, None);

        // A rollback gives exactly what was there, apart from what was written since.
        let scene = Scene::new(list, &cases);
        let first = scene.server.files();
        scene.update(Some("1"), 2);
        let mut writes = scene.play();
        let (version, told) = scene.server.roll_back().unwrap();
        assert_eq!(version.as_deref(), Some("1"));
        scene.check("rollback", &writes, Some(&told));
        let after = scene.server.files();
        for case in cases.iter().copied() {
            if case.written {
                assert_eq!(scene.holds(case, AFTER), !case.moves(list), "{case:?}");
            } else {
                let path = case.path();
                assert_eq!(after.get(&path), first.get(&path), "{case:?}");
            }
        }
        // And neither does the update after it lose anything.
        scene.update(Some("1"), 2);
        scene.update(Some("2"), 3);
        scene.update(Some("3"), 3);
        writes.retain(|(case, _)| !(scene.is_unknown(*case) && (case.new || case.third)));
        scene.check("update after a rollback", &writes, None);

        // The update that nobody recorded is undone by the next one.
        let scene = Scene::new(list, &cases);
        scene.update(Some("1"), 2);
        let mut writes = scene.play();
        writes.retain(|(case, content)| {
            // What the undone update moved for the game to write is known not to be its own.
            let back = *content == BEFORE || !case.moves(list);
            !(scene.is_unknown(*case) && case.third && back)
        });
        let told = scene.update(Some("1"), 3);
        scene.check("undone update", &writes, Some(&told));
    }
}

/// The same when Woven dies before any step of an update or a rollback.
#[test]
fn an_interruption_loses_no_file_that_somebody_wrote() {
    /// Everything that can end after `steps` changes; false when nothing did.
    fn end_after(steps: usize, list: bool) -> bool {
        let cases: Vec<Case> = (0..32).map(Case::of).collect();
        let roll_back = |scene: &Scene| match scene.server.rollback() {
            Ok(version) => assert_eq!(version.as_deref(), Some("1")),
            Err(error) => assert_eq!(error.code(), "no_previous"),
        };

        let scene = Scene::new(list, &cases);
        let updated = interrupted(steps, || scene.update(Some("1"), 2)).is_some();
        let mut writes = scene.play();
        scene.update(Some("1"), 2);
        writes.retain(|(case, _)| !(scene.is_unknown(*case) && case.new));
        scene.check("update again", &writes, None);

        let scene = Scene::new(list, &cases);
        interrupted(steps, || scene.update(Some("1"), 2));
        let writes = scene.play();
        roll_back(&scene);
        scene.check("rollback of a part", &writes, None);

        let scene = Scene::new(list, &cases);
        scene.update(Some("1"), 2);
        let writes = scene.play();
        let undone = interrupted(steps, || roll_back(&scene)).is_some();
        roll_back(&scene);
        scene.check("rollback again", &writes, None);
        !(updated && undone)
    }

    const THREADS: usize = 8;
    const MOST: usize = 200;
    for list in [true, false] {
        std::thread::scope(|scope| {
            for first in 0..THREADS {
                scope.spawn(move || {
                    let mut steps = (first..MOST).step_by(THREADS);
                    assert!(steps.any(|steps| !end_after(steps, list)), "it never ends");
                });
            }
        });
    }
}

#[test]
fn a_changed_file_where_a_folder_was_makes_room_for_a_rollback() {
    let server = played();
    let before = server.files();
    server.install(Some("1"), "2", V2).unwrap();
    server.write("game/assets", "mine");
    let (_, merged) = server.roll_back().unwrap();
    assert_eq!(merged.moved, [".gameweaver/kept/1/game/assets"]);
    assert_eq!(server.read(&merged.moved[0]).as_deref(), Some("mine"));
    assert_eq!(server.files(), before);
}

#[test]
fn there_is_no_rollback_of_a_first_install() {
    let server = played();
    let before = server.files();
    for _ in 0..2 {
        let error = server.rollback().unwrap_err();
        assert_eq!(error.code(), "no_previous");
        assert_eq!(server.files(), before);
    }
    // Nor of one by an older Woven.
    as_first_format(&server, None, &[], &["game", "manifest.json"]);
    assert_eq!(server.rollback().unwrap_err().code(), "no_previous");
    assert_eq!(server.files(), before);
}

/// Without a list that can be read nothing counts as installed, so nothing is deleted.
#[test]
fn a_broken_list_proves_nothing() {
    let server = played();
    server.write(INSTALLED_LIST, "{");
    let merged = server.install(Some("1"), "2", &V2[..1]).unwrap();
    assert_eq!(merged.moved, [".gameweaver/kept/1/game/server"]);
    let old = server.read(&merged.moved[0]);
    assert_eq!(old.as_deref(), Some("v1"));
    assert_eq!(server.read("game/old/a.lib").as_deref(), Some("a1"));
}

/// The first install puts nothing of its own over files that are there already.
#[test]
fn a_first_install_keeps_what_it_finds() {
    let server = Server::new();
    server.write("game/server", "found");
    let merged = server.install(None, "1", V1).unwrap();
    assert_eq!(merged.moved, [".gameweaver/kept/1/game/server"]);
    assert_eq!(server.read(&merged.moved[0]).as_deref(), Some("found"));
    server.install(Some("1"), "2", V2).unwrap();
    assert_eq!(server.read(&merged.moved[0]).as_deref(), Some("found"));
}
