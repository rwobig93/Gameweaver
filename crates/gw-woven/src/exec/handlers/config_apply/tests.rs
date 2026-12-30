use std::sync::Mutex;

use gw_common::paths::Confined;
use gw_protocol::command::Sensitive;
use gw_protocol::command::{ConfigEdit, ConfigEditItem, ConfigFile, ConfigFormat, ConfigMode};

use super::*;

fn root() -> (tempfile::TempDir, Confined) {
    let dir = tempfile::tempdir().unwrap();
    let confined = Confined::open_root(dir.path().canonicalize().unwrap()).unwrap();
    (dir, confined)
}

fn item(category: &str, key: &str, value: &str) -> ConfigEditItem {
    ConfigEditItem {
        path: String::new(),
        category: category.into(),
        key: key.into(),
        value: Sensitive::new(value.into()),
        duplicate_key: false,
        remove: false,
    }
}

fn edit(format: ConfigFormat, mode: ConfigMode, items: Vec<ConfigEditItem>) -> ConfigFile {
    ConfigFile {
        path: String::new(),
        content: Sensitive::new(String::new()),
        edit: Some(ConfigEdit {
            format,
            mode,
            items,
            max_bytes: None,
            restart_required: false,
            resource: None,
        }),
    }
}

fn ini(path: &str, items: Vec<ConfigEditItem>) -> ConfigFile {
    ConfigFile {
        path: path.into(),
        ..edit(ConfigFormat::Ini, ConfigMode::Merge, items)
    }
}

fn read(dir: &tempfile::TempDir, rel: &str) -> String {
    std::fs::read_to_string(dir.path().join(rel)).unwrap()
}

fn apply(root: &Confined, files: &[ConfigFile]) -> Result<Vec<FileOutcome>, CommandError> {
    ConfigApply::default().apply_files(root, files)
}

#[test]
fn merges_into_the_server_root_and_reports_hashes() {
    let (dir, root) = root();
    std::fs::create_dir(dir.path().join("cfg")).unwrap();
    std::fs::write(
        dir.path().join("cfg/game.ini"),
        "; keep\n[Server]\nName=Old\nUnmanaged=1\n",
    )
    .unwrap();
    let files = [
        ini("cfg/game.ini", vec![item("Server", "Name", "New")]),
        ConfigFile::whole("deep/new/server.cfg", "motd hello\n"),
    ];
    let out = apply(&root, &files).unwrap();

    assert_eq!(
        read(&dir, "cfg/game.ini"),
        "; keep\n[Server]\nName=New\nUnmanaged=1\n"
    );
    assert_eq!(read(&dir, "deep/new/server.cfg"), "motd hello\n");
    assert!(out.iter().all(|o| o.changed));
    assert_eq!(
        out[0].sha256.as_deref(),
        Some(sha256_hex(b"; keep\n[Server]\nName=New\nUnmanaged=1\n").as_str())
    );

    let again = apply(&root, &files).unwrap();
    assert!(again.iter().all(|o| !o.changed), "{again:?}");
    assert_eq!(aggregate_hash(&out), aggregate_hash(&again));
    assert_eq!(
        read(&dir, "cfg/game.ini"),
        "; keep\n[Server]\nName=New\nUnmanaged=1\n"
    );
}

#[test]
fn refuses_paths_that_leave_the_root_and_writes_nothing() {
    let (dir, root) = root();
    for path in [
        "../escape.cfg",
        "a/../../escape.cfg",
        "/etc/escape.cfg",
        "C:\\escape.cfg",
        "..\\escape.cfg",
        "a/CON",
        "a:stream",
        "",
    ] {
        let err = apply(&root, &[ConfigFile::whole(path, "x")]).unwrap_err();
        assert_eq!(err.code, "invalid_path", "{path}: {err:?}");
        let err = apply(&root, &[ini(path, vec![item("S", "K", "v")])]).unwrap_err();
        assert_eq!(err.code, "invalid_path", "{path}: {err:?}");
    }
    let parent = dir.path().parent().unwrap();
    assert!(!parent.join("escape.cfg").exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn refuses_a_symlink_that_resolves_outside_the_root() {
    let (dir, root) = root();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
    let err = apply(&root, &[ConfigFile::whole("link/x.cfg", "x")]).unwrap_err();
    assert!(
        matches!(err.code.as_str(), "io" | "link_refused"),
        "{err:?}"
    );
    assert!(!outside.path().join("x.cfg").exists());

    std::fs::write(outside.path().join("target.ini"), "[S]\nK=1\n").unwrap();
    std::os::unix::fs::symlink(outside.path().join("target.ini"), dir.path().join("a.ini"))
        .unwrap();
    let err = apply(&root, &[ini("a.ini", vec![item("S", "K", "2")])]).unwrap_err();
    assert_eq!(err.code, "link_refused");
    assert_eq!(
        std::fs::read_to_string(outside.path().join("target.ini")).unwrap(),
        "[S]\nK=1\n"
    );
}

#[test]
fn deleted_files_are_removed_and_missing_ones_are_fine() {
    let (dir, root) = root();
    std::fs::write(dir.path().join("old.cfg"), "x").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let delete = |path: &str| ConfigFile {
        path: path.into(),
        ..edit(ConfigFormat::Deleted, ConfigMode::Overwrite, Vec::new())
    };
    let out = apply(&root, &[delete("old.cfg"), delete("missing.cfg")]).unwrap();
    assert!(out[0].changed && out[0].sha256.is_none());
    assert!(!out[1].changed);
    assert!(!dir.path().join("old.cfg").exists());
    assert_eq!(
        apply(&root, &[delete("sub")]).unwrap_err().code,
        "is_directory"
    );
    assert!(delete("../x").path.starts_with(".."));
    assert_eq!(
        apply(&root, &[delete("../x")]).unwrap_err().code,
        "invalid_path"
    );
}

#[test]
fn a_deleted_file_that_cannot_be_put_back_is_not_reported_as_restored() {
    let (dir, root) = root();
    let deleted = |path: &str| ConfigFile {
        path: path.into(),
        ..edit(ConfigFormat::Deleted, ConfigMode::Merge, Vec::new())
    };
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    let attempt = |first: &str| {
        ConfigApply::default()
            .apply_all(&root, &[deleted(first), deleted("folder")])
            .unwrap_err()
    };
    std::fs::write(dir.path().join("small.cfg"), "kept").unwrap();
    assert!(attempt("small.cfg").restored);
    assert_eq!(read(&dir, "small.cfg"), "kept");
    assert!(attempt("missing.cfg").restored, "nothing was deleted");

    let big = std::fs::File::create(dir.path().join("big.cfg")).unwrap();
    big.set_len(MAX_DOCUMENT_BYTES as u64 + 1).unwrap();
    drop(big);
    assert!(!attempt("big.cfg").restored);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("small.cfg", dir.path().join("link.cfg")).unwrap();
        assert!(!attempt("link.cfg").restored);
    }
}

#[test]
fn the_size_cap_applies_to_the_existing_file_and_the_result() {
    let (dir, root) = root();
    std::fs::write(dir.path().join("big.ini"), "x".repeat(200)).unwrap();
    let capped = |mut file: ConfigFile, cap| {
        if let Some(e) = &mut file.edit {
            e.max_bytes = Some(cap);
        }
        file
    };
    let err = apply(
        &root,
        &[capped(ini("big.ini", vec![item("S", "K", "v")]), 100)],
    )
    .unwrap_err();
    assert_eq!(err.code, "file_too_large");
    let err = apply(
        &root,
        &[capped(
            ini("new.ini", vec![item("S", "K", &"v".repeat(300))]),
            100,
        )],
    )
    .unwrap_err();
    assert_eq!(err.code, "file_too_large");
    assert!(!dir.path().join("new.ini").exists());
    let handler = ConfigApply::default().with_default_max_bytes(10);
    let err = handler
        .apply_files(&root, &[ConfigFile::whole("w.cfg", "x".repeat(11))])
        .unwrap_err();
    assert_eq!(err.code, "file_too_large");
}

#[test]
fn unmergeable_files_are_reported_and_left_untouched() {
    let (dir, root) = root();
    std::fs::write(dir.path().join("bin.ini"), [0xff, 0xfe, 0x00]).unwrap();
    let err = apply(&root, &[ini("bin.ini", vec![item("S", "K", "v")])]).unwrap_err();
    assert_eq!(err.code, "config_not_utf8");

    std::fs::write(dir.path().join("a.json"), "{ broken").unwrap();
    let json = ConfigFile {
        path: "a.json".into(),
        ..edit(
            ConfigFormat::Json,
            ConfigMode::Merge,
            vec![ConfigEditItem {
                path: "/x".into(),
                value: Sensitive::new("1".into()),
                ..item("", "", "")
            }],
        )
    };
    let err = apply(&root, &[json]).unwrap_err();
    assert_eq!(err.code, "config_invalid");
    assert_eq!(read(&dir, "a.json"), "{ broken");
}

#[test]
fn an_item_to_remove_leaves_the_file() {
    let (dir, root) = root();
    std::fs::write(dir.path().join("a.ini"), "[S]\nA=1\nB=2\n").unwrap();
    let gone = ConfigEditItem {
        remove: true,
        ..item("S", "A", "")
    };
    apply(&root, &[ini("a.ini", vec![gone])]).unwrap();
    assert_eq!(read(&dir, "a.ini"), "[S]\nB=2\n");
}

#[test]
fn overwrite_replaces_the_existing_file() {
    let (dir, root) = root();
    std::fs::write(dir.path().join("a.ini"), "[Old]\nX=1\n").unwrap();
    let file = ConfigFile {
        path: "a.ini".into(),
        ..edit(
            ConfigFormat::Ini,
            ConfigMode::Overwrite,
            vec![item("S", "K", "v")],
        )
    };
    apply(&root, &[file]).unwrap();
    assert_eq!(read(&dir, "a.ini"), "[S]\nK=v\n");
}

#[test]
fn restart_required_is_reported_only_for_changed_files() {
    let (_dir, root) = root();
    let mut file = ini("a.ini", vec![item("S", "K", "v")]);
    if let Some(e) = &mut file.edit {
        e.restart_required = true;
        e.resource = Some("main".into());
    }
    let first = apply(&root, std::slice::from_ref(&file)).unwrap();
    assert!(first[0].changed && first[0].restart_required);
    assert_eq!(first[0].resource.as_deref(), Some("main"));
    let second = apply(&root, std::slice::from_ref(&file)).unwrap();
    assert!(!second[0].changed);
}

struct Recorder(Mutex<Vec<String>>);

impl OwnershipHandBack for Recorder {
    fn hand_back(&self, _root: &Confined, rel: &str) -> std::io::Result<()> {
        self.0.lock().unwrap().push(rel.to_owned());
        Ok(())
    }
}

#[test]
fn written_files_are_handed_back_and_unchanged_ones_are_not() {
    let (_dir, root) = root();
    let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
    let handler = ConfigApply::default().with_hand_back(recorder.clone());
    let files = [ConfigFile::whole("sub/a.cfg", "a")];
    handler.apply_files(&root, &files).unwrap();
    handler.apply_files(&root, &files).unwrap();
    assert_eq!(*recorder.0.lock().unwrap(), vec!["sub/a.cfg".to_owned()]);
}

#[test]
fn the_aggregate_hash_ignores_order_and_tracks_content() {
    let outcome = |path: &str, content: &str| FileOutcome {
        path: path.into(),
        resource: None,
        sha256: Some(sha256_hex(content.as_bytes())),
        changed: true,
        restart_required: false,
    };
    let a = outcome("a", "1");
    let b = outcome("b", "2");
    assert_eq!(
        aggregate_hash(&[a.clone(), b.clone()]),
        aggregate_hash(&[b.clone(), a.clone()])
    );
    assert_ne!(
        aggregate_hash(&[a.clone(), b]),
        aggregate_hash(&[a, outcome("b", "3")])
    );
}

#[test]
fn the_registry_ships_the_handler() {
    assert!(
        super::super::HandlerRegistry::builtin()
            .get("config_apply")
            .is_some()
    );
}
