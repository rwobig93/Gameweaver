//! The catalog repository: every rule of `catalog validate`, the same verdict as the server's
//! import, a reproducible index, the schemas, `catalog compare` and the commands themselves.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::{Command, Output};

use gw_server::catalog::collection::Catalog as GameCatalog;
use gw_server::catalog::export::{Importer, RawBundle};
use gw_server::catalog::games::ImagePolicy;
use gw_server::catalog::profiles::ProfileRules;
use gw_server::catalog::repository::{IndexStamp, Repository, Scan};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::harness::with_each_backend;

const MINECRAFT: &str = include_str!("../../catalog/games/minecraft-java/game.json");
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const ENTRY: &str = "games/minecraft-java/game.json";

fn minecraft() -> Value {
    serde_json::from_str(MINECRAFT).unwrap()
}

/// A catalog repository in a temporary directory.
struct Catalog(TempDir);

impl Catalog {
    fn new() -> Self {
        let catalog = Self(TempDir::new().unwrap());
        catalog.put_json(
            "catalog.json",
            &json!({"format": "gameweaver-catalog-repository", "schema_version": 1,
                    "min_server_version": "0.3.0"}),
        );
        catalog.put("README.md", "# Catalog\n");
        catalog.put("games/minecraft-java/README.md", "Sources\n");
        catalog.put(ENTRY, MINECRAFT);
        catalog
    }

    fn with(edit: impl FnOnce(&mut Value)) -> Self {
        let catalog = Self::new();
        let mut entry = minecraft();
        edit(&mut entry);
        catalog.put_json(ENTRY, &entry);
        catalog
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn put(&self, file: &str, text: &str) {
        let path = self.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn put_json(&self, file: &str, value: &Value) {
        self.put(file, &value.to_string());
    }

    fn open(&self) -> Repository {
        Repository::open(self.path()).unwrap()
    }

    fn findings(&self) -> Vec<String> {
        lines(&self.open().validate().unwrap())
    }
}

fn lines(scan: &Scan) -> Vec<String> {
    scan.problems
        .list()
        .iter()
        .map(|p| format!("{}: {}", p.file, p.message))
        .collect()
}

fn assert_finding(found: &[String], file: &str, part: &str) {
    assert!(
        found
            .iter()
            .any(|line| line.starts_with(&format!("{file}: ")) && line.contains(part)),
        "no `{file}: ..{part}..` in {found:#?}"
    );
}

fn set(entry: &mut Value, pointer: &str, value: Value) {
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    let parent = entry.pointer_mut(parent).unwrap();
    match parent {
        Value::Array(items) => items[key.parse::<usize>().unwrap()] = value,
        other => other[key] = value,
    }
}

#[test]
fn the_built_in_entry_is_a_valid_catalog() {
    assert_eq!(Catalog::new().findings(), Vec::<String>::new());
    let catalog = GameCatalog::built_in().unwrap();
    let check = catalog
        .get("minecraft-java")
        .unwrap()
        .version_check()
        .unwrap();
    assert!(check.auto_fetch);
}

#[test]
fn every_entry_rule_has_a_failing_case() {
    let tested = |os: &str, date: &str| json!([{"game_version": "1.0", "os": os, "date": date}]);
    let cases: Vec<(&str, Value, &str)> = vec![
        ("/id", json!("other"), "id: must equal game.slug"),
        ("/game/slug", json!("Bad Slug"), "slug:"),
        ("/game/name", json!(" "), "name:"),
        ("/game/description", json!("a\u{7}b"), "description:"),
        (
            "/game/cover_image_url",
            json!("https://example.com/a.jpg"),
            "cover_image_url:",
        ),
        (
            "/game/header_image_url",
            json!("http://example.com/a.jpg"),
            "header_image_url:",
        ),
        (
            "/game/store_url",
            json!("http://www.minecraft.net/"),
            "store_url:",
        ),
        ("/game/developers", json!([""]), "developers:"),
        ("/game/publishers", json!(vec!["x"; 17]), "publishers:"),
        ("/game/genres", json!(["a\nb"]), "genres:"),
        ("/steam_app_id", json!(0), "steam_app_id:"),
        (
            "/steam_server_app_id",
            json!(5),
            "a Steam game is checked through Steam",
        ),
        ("/eula/url", json!("http://example.com/eula"), "eula.url:"),
        ("/eula/placeholder", json!("other"), "eula.placeholder:"),
        (
            "/version_check/config/url",
            json!("http://piston-meta.mojang.com/v"),
            "must be https",
        ),
        (
            "/version_check/config/hash_selector",
            Value::Null,
            "auto_fetch:",
        ),
        (
            "/version_check/allowed_download_hosts",
            json!(["example.com"]),
            "allowed_download_hosts",
        ),
        (
            "/version_check/config/hash_file",
            json!({"url_template": "https://piston-data.mojang.com/{version}.sha1"}),
            "config.hash_file: not together with hash_selector",
        ),
        (
            "/version_check/config/download_url_template",
            json!("https://piston-data.mojang.com/{version}.jar"),
            "not together with download_url_selector",
        ),
        (
            "/version_check/config/values",
            json!({"Build": "$.b"}),
            "config.values",
        ),
        (
            "/definition/launch/0/extra_args",
            json!(["-x"]),
            "extra_args are not allowed",
        ),
        (
            "/definition/launch/0/executable",
            json!("../server.jar"),
            "definition:",
        ),
        ("/tested", tested("linux", "01.02.2026"), "tested[0].date"),
        (
            "/tested",
            json!([{"game_version": "", "os": "linux", "date": "2026-01-02"}]),
            "game_version",
        ),
        (
            "/changes",
            json!({"renamed": [{"type": "resource", "key": "nope", "renamed_from": "old"}]}),
            "does not exist",
        ),
        (
            "/changes",
            json!({"renamed": [{"type": "resource", "key": "world", "renamed_from": "eula"}]}),
            "still exists",
        ),
        (
            "/changes",
            json!({"removed": [{"type": "step", "key": "server"}]}),
            "still exists",
        ),
        ("/surprise", json!(1), "unknown field"),
    ];
    for (pointer, value, part) in cases {
        let catalog = Catalog::with(|e| set(e, pointer, value.clone()));
        assert_finding(&catalog.findings(), ENTRY, part);
    }
    let systems = Catalog::with(|e| {
        set(e, "/game/supports_windows", json!(false));
        set(e, "/game/supports_linux", json!(false));
        set(e, "/tested", tested("linux", "2026-01-02"));
    });
    assert_finding(&systems.findings(), ENTRY, "game: ");
    assert_finding(&systems.findings(), ENTRY, "tested[0].os");
}

#[test]
fn a_built_download_address_follows_the_same_rules() {
    let hosts = json!(["factorio.com", "dl.factorio.com"]);
    let config = json!({
        "url": "https://factorio.com/api/latest-releases",
        "version_selector": "$.stable.headless",
        "download_url_template": "https://factorio.com/get-download/{version}/headless/linux64",
        "file_name_template": "factorio-headless_linux_{version}.tar.xz",
        "hash_file": {"url_template": "https://factorio.com/download/sha256sums/"},
    });
    let catalog = |edit: &dyn Fn(&mut Value)| {
        Catalog::with(|e| {
            let mut config = config.clone();
            edit(&mut config);
            e["version_check"] =
                json!({"allowed_download_hosts": hosts, "auto_fetch": true, "config": config});
        })
    };
    assert_eq!(catalog(&|_| ()).findings(), Vec::<String>::new());
    for (field, value, part) in [
        (
            "download_url_template",
            json!("http://factorio.com/get-download/{version}/headless/linux64"),
            "https",
        ),
        (
            "download_url_template",
            json!("https://example.com/{version}"),
            "its host is not in allowed_download_hosts",
        ),
        (
            "download_url_template",
            json!("https://{version}.factorio.com/a"),
            "download_url_template",
        ),
        (
            "hash_file",
            json!({"url_template": "http://factorio.com/download/sha256sums/"}),
            "https",
        ),
        ("hash_file", Value::Null, "auto_fetch: "),
        ("file_name_template", json!("../{version}.zip"), "file_name"),
    ] {
        let found = catalog(&|c| c[field] = value.clone()).findings();
        assert_finding(&found, ENTRY, part);
    }
    let notify_only = Catalog::with(|e| {
        let mut config = config.clone();
        config.as_object_mut().unwrap().remove("hash_file");
        e["version_check"] = json!({"allowed_download_hosts": hosts, "config": config});
    });
    assert_eq!(notify_only.findings(), Vec::<String>::new());
    // Only a newer Woven unpacks a tar.xz.
    assert_eq!(lowest_woven(&notify_only), "0.3.0");
    let other = catalog(&|c| c["file_name_template"] = json!("factorio-{version}.tar.gz"));
    assert_eq!(lowest_woven(&other), "0.1.0");
}

#[test]
fn layout_duplicates_and_limits_are_checked() {
    let catalog = Catalog::new();
    catalog.put("notes.txt", "x");
    catalog.put("extra/file", "x");
    catalog.put("games/minecraft-java/run.sh", "x");
    catalog.put("games/empty/README.md", "x");
    let mut copy = minecraft();
    copy["steam_server_app_id"] = json!(10);
    copy.as_object_mut().unwrap().remove("version_check");
    catalog.put_json("games/first/game.json", &copy);
    catalog.put_json("games/second/game.json", &copy);
    catalog.put("steam/servers.json", "{}");
    catalog.put("steam/overrides.json", "nope");
    catalog.put("schemas/big.json", &" ".repeat(4 * 1024 * 1024 + 1));
    catalog.put("games/huge/game.json", &" ".repeat(1024 * 1024 + 1));
    let found = catalog.findings();
    for (file, part) in [
        ("notes.txt", "unknown file"),
        ("extra", "unknown directory"),
        ("games/minecraft-java/run.sh", "unknown file"),
        ("games/empty", "has no game.json"),
        ("games/first/game.json", "must equal the folder name"),
        ("games/second/game.json", "game.slug: games/"),
        ("games/second/game.json", "steam_server_app_id: games/first"),
        ("steam/servers.json", "unusable"),
        ("steam/overrides.json", "expected"),
        ("schemas/big.json", "larger than"),
        ("games/huge/game.json", "larger than"),
    ] {
        assert_finding(&found, file, part);
    }

    std::fs::remove_file(catalog.path().join("catalog.json")).unwrap();
    assert_finding(&catalog.findings(), "catalog.json", "is missing");
    catalog.put_json(
        "catalog.json",
        &json!({"format": "other", "schema_version": 2, "min_server_version": "new"}),
    );
    let found = catalog.findings();
    for part in ["format:", "schema_version:", "min_server_version:"] {
        assert_finding(&found, "catalog.json", part);
    }
}

#[cfg(unix)]
#[test]
fn links_are_refused_and_not_followed() {
    let outside = TempDir::new().unwrap();
    std::fs::write(outside.path().join("game.json"), MINECRAFT).unwrap();
    let catalog = Catalog::new();
    std::os::unix::fs::symlink(outside.path(), catalog.path().join("games/linked")).unwrap();
    std::os::unix::fs::symlink(outside.path(), catalog.path().join("schemas")).unwrap();
    let found = catalog.findings();
    assert_finding(&found, "games/linked", "links are not allowed");
    assert!(
        !catalog
            .open()
            .validate()
            .unwrap()
            .entries
            .contains_key("linked")
    );
    assert!(catalog.open().write_schemas().is_err());
    assert!(!outside.path().join("game.schema.json").exists());
}

#[test]
fn the_index_is_reproducible_and_lists_every_file() {
    let catalog = Catalog::new();
    catalog.put(".gitignore", "temp/\n");
    catalog.put("scripts/lint.sh", "true\n");
    catalog.put(".git/config", "not content");
    let stamp = IndexStamp::new(7, "2026-12-29T10:00:00Z", COMMIT).unwrap();
    let write = || {
        let scan = catalog.open().write_index(&stamp).unwrap();
        assert_eq!(lines(&scan), Vec::<String>::new());
        std::fs::read(catalog.path().join("index.json")).unwrap()
    };
    let first = write();
    catalog.put("index.json.minisig2", "signature");
    assert_eq!(first, write());

    let index: Value = serde_json::from_slice(&first).unwrap();
    let paths: Vec<&str> = index["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            ".gitignore",
            "README.md",
            "catalog.json",
            "games/minecraft-java/README.md",
            ENTRY,
            "scripts/lint.sh",
        ]
    );
    assert_eq!(index["sequence"], 7);
    assert_eq!(index["commit"], COMMIT);
    assert_eq!(index["files"][4]["size"], MINECRAFT.len());
    assert_eq!(
        index["games"][0],
        json!({"slug": "minecraft-java", "path": ENTRY,
               "min_server_version": "0.3.0", "min_woven_version": "0.1.0"})
    );

    for (sequence, at, commit) in [
        (0, "2026-12-29T10:00:00Z", COMMIT),
        (1, "today", COMMIT),
        (1, "2026-12-29T10:00:00Z", "abc"),
    ] {
        assert!(IndexStamp::new(sequence, at, commit).is_err());
    }
    let broken = Catalog::with(|e| set(e, "/game/name", json!("")));
    assert!(
        !broken
            .open()
            .write_index(&stamp)
            .unwrap()
            .problems
            .is_empty()
    );
    assert!(!broken.path().join("index.json").exists());
}

/// The lowest Woven version the index names for the entry of `catalog`. The server version says
/// nothing yet: every feature so far came with the first server that reads a catalog.
fn lowest_woven(catalog: &Catalog) -> String {
    let stamp = IndexStamp::new(1, "2026-12-29T10:00:00Z", COMMIT).unwrap();
    let scan = catalog.open().write_index(&stamp).unwrap();
    assert_eq!(lines(&scan), Vec::<String>::new());
    let index = std::fs::read(catalog.path().join("index.json")).unwrap();
    let game = &serde_json::from_slice::<Value>(&index).unwrap()["games"][0];
    assert_eq!(game["min_server_version"], "0.3.0");
    game["min_woven_version"].as_str().unwrap().to_owned()
}

fn xml_resource(path: &str) -> Value {
    json!({"key": "config", "kind": "config_file", "content": "xml",
           "path_linux": "serverconfig.xml",
           "items": [{"path": path, "value": "{{gw.game_port}}"}]})
}

#[test]
fn an_xml_selector_is_checked_and_needs_a_newer_woven() {
    let catalog = |path: &str| {
        Catalog::with(|e| {
            let resources = e["definition"]["resources"].as_array_mut().unwrap();
            resources.push(xml_resource(path));
        })
    };
    let plain = catalog("ServerSettings/port/@value");
    assert_eq!(lowest_woven(&plain), "0.1.0");
    let selector = catalog("ServerSettings/property[@name='ServerPort']/@value");
    assert_eq!(lowest_woven(&selector), "0.3.0");
    assert_finding(
        &catalog("ServerSettings/property[@name=ServerPort]/@value").findings(),
        ENTRY,
        "definition: resource `config`",
    );
}

#[test]
fn a_dotnet_step_is_checked_and_needs_a_newer_woven() {
    let catalog = |args: Value| {
        Catalog::with(|e| {
            // The game keeps its environment and settings; only the program changes.
            let step = &mut e["definition"]["launch"][0];
            step["executable"] = json!("tModLoader.dll");
            step["interpreter"] = json!("dotnet");
            step["interpreter_args"] = args.clone();
        })
    };
    assert_eq!(
        lowest_woven(&catalog(json!(["--roll-forward", "Major"]))),
        "0.3.0"
    );
    assert_finding(
        &catalog(json!(["--additionalprobingpath", "mods"])).findings(),
        ENTRY,
        "dotnet takes only",
    );
}

#[test]
fn a_working_folder_needs_a_newer_woven() {
    let catalog =
        |dir: &str| Catalog::with(|e| e["definition"]["launch"][0]["working_dir"] = json!(dir));
    assert_eq!(lowest_woven(&catalog("bin64")), "0.3.0");
    assert_finding(&catalog("../other").findings(), ENTRY, "working_dir");
}

#[test]
fn a_profile_folder_stays_in_the_server_folder_and_needs_a_newer_woven() {
    let catalog = |folder: &str| {
        Catalog::with(|e| e["definition"]["profile_folder"] = json!({"windows": folder}))
    };
    assert_eq!(lowest_woven(&catalog("profile")), "0.3.0");
    for outside in ["../profile", "C:/Users/x", "%LOCALAPPDATA%/../.."] {
        assert_finding(
            &catalog(outside).findings(),
            ENTRY,
            "profile_folder.windows",
        );
    }
}

#[test]
fn a_steam_branch_is_for_steam_games_and_works_with_every_woven() {
    let catalog = |app: Option<i64>, branch: &str| {
        Catalog::with(|e| {
            e["definition"]["steam_branch"] = json!({"windows": branch});
            if let Some(app) = app {
                e["steam_server_app_id"] = json!(app);
                e.as_object_mut().unwrap().remove("version_check");
            }
        })
    };
    assert_eq!(lowest_woven(&catalog(Some(412_680), "evrima")), "0.1.0");
    assert_finding(
        &catalog(Some(412_680), "a b").findings(),
        ENTRY,
        "steam_branch.windows",
    );
    assert_finding(
        &catalog(None, "evrima").findings(),
        ENTRY,
        "only for Steam games",
    );
}

#[test]
fn the_steam_client_library_is_for_steam_games_and_a_newer_woven() {
    let manual = Catalog::with(|e| e["definition"]["steam_client"] = json!(true));
    assert_finding(
        &manual.findings(),
        ENTRY,
        "steam_client: only for Steam games",
    );
    let steam = Catalog::with(|e| {
        e["definition"]["steam_client"] = json!(true);
        e["steam_server_app_id"] = json!(101);
        e.as_object_mut().unwrap().remove("version_check");
    });
    assert_eq!(steam.findings(), Vec::<String>::new());
    assert_eq!(lowest_woven(&steam), "0.3.0");
}

#[test]
fn another_stop_signal_needs_a_newer_woven() {
    let catalog = |signal: &str| {
        Catalog::with(|e| {
            e["definition"]["stop"] = json!({"method": "signal", "signal": signal});
        })
    };
    assert_eq!(lowest_woven(&catalog("sigterm")), "0.1.0");
    assert_eq!(lowest_woven(&catalog("sigint")), "0.3.0");
    assert_finding(&catalog("sigkill").findings(), ENTRY, "sigkill");
}

#[test]
fn stop_commands_and_steps_that_stop_or_save_need_a_newer_woven() {
    let catalog = |change: fn(&mut Value)| {
        Catalog::with(|e| {
            let definition = &mut e["definition"];
            definition["stop"] = json!({"method": "stdin", "command": "stop"});
            let game = definition["launch"][0].clone();
            let mut caves = game.clone();
            caves["key"] = json!("caves");
            definition["launch"] = json!([caves, game]);
            change(definition);
        })
    };
    assert_eq!(lowest_woven(&catalog(|_| ())), "0.1.0");
    let own = catalog(|d| d["launch"][0]["stop"] = json!({"signal": "sigint"}));
    assert_eq!(lowest_woven(&own), "0.3.0");
    let before = catalog(|d| d["stop"]["before"] = json!(["save"]));
    assert_eq!(lowest_woven(&before), "0.3.0");
    let saves = catalog(|d| {
        d["backup"] = json!({"quiesce": {"before": ["save"], "steps": ["caves"]}});
    });
    assert_eq!(lowest_woven(&saves), "0.3.0");
    let primary = catalog(|d| d["launch"][1]["stop"] = json!({"signal": "sigint"}));
    assert_finding(&primary.findings(), ENTRY, "launch[1].stop");
}

#[test]
fn a_file_of_numbered_lines_needs_a_newer_woven() {
    let lowest = |lines: &[usize], load_existing: bool| {
        lowest_woven(&Catalog::with(|e| {
            let items: Vec<Value> = lines
                .iter()
                .map(|n| json!({"path": format!("line:{n}"), "value": format!("key{n} 1")}))
                .collect();
            let resources = e["definition"]["resources"].as_array_mut().unwrap();
            resources.push(json!({
                "key": "lines", "kind": "config_file", "content": "raw", "items": items,
                "path_linux": "Server.cfg", "load_existing": load_existing,
            }));
        }))
    };
    assert_eq!(lowest(&[1, 2], false), "0.3.0");
    assert_eq!(lowest(&[1], false), "0.1.0");
    // The file may be missing or end before the first of them.
    assert_eq!(lowest(&[2, 1], true), "0.3.0");
    assert_eq!(lowest(&[7, 8], true), "0.3.0");
    // One line past the end was always possible.
    assert_eq!(lowest(&[1, 4], true), "0.1.0");
}

#[test]
fn needed_values_are_checked_and_need_a_newer_woven() {
    let catalog = |arg: &str, spec: serde_json::Value| {
        Catalog::with(|e| {
            e["definition"]["values"] = json!({ "admin_password": spec });
            let args = &mut e["definition"]["launch"][0]["args"];
            let mut all = args.as_array().cloned().unwrap_or_default();
            all.push(json!(arg));
            *args = json!(all);
        })
    };
    let needed = json!({ "required": true, "generate": true });
    let used = catalog("{{gw.admin_password}}", needed.clone());
    assert_eq!(used.findings(), Vec::<String>::new());
    assert_eq!(lowest_woven(&used), "0.3.0");
    assert_finding(
        &catalog("x", needed).findings(),
        ENTRY,
        "values.admin_password",
    );
    let unknown = json!({ "need": true });
    assert_finding(
        &catalog("{{gw.admin_password}}", unknown).findings(),
        ENTRY,
        "need",
    );
}

#[test]
fn a_required_variable_says_what_it_is_and_works_with_every_woven() {
    let asked = |spec: serde_json::Value| {
        Catalog::with(|e| {
            e["definition"]["variables"] = json!({ "address": spec });
            e["definition"]["launch"][0]["args"] = json!(["{{gw.var.address}}"]);
        })
    };
    let bare = asked(json!({ "required": true }));
    assert_finding(&bare.findings(), ENTRY, "needs `label` and `help`");
    let told = asked(json!({ "required": true, "label": "Address", "help": "Of the host" }));
    assert_eq!(told.findings(), Vec::<String>::new());
    assert_eq!(lowest_woven(&told), "0.1.0");
}

#[test]
fn an_optional_variable_works_with_every_woven() {
    let catalog = Catalog::with(|e| {
        e["definition"]["variables"] = json!({ "collection": { "optional": true } });
        e["definition"]["launch"][0]["options"] = json!([{
            "key": "workshop", "args": ["{{gw.var.collection}}"], "omit_when_empty": true,
        }]);
    });
    assert_eq!(catalog.findings(), Vec::<String>::new());
    assert_eq!(lowest_woven(&catalog), "0.1.0");
}

#[test]
fn variables_work_with_every_woven_and_a_default_needs_a_newer_one() {
    let chosen = |argument: &str| {
        Catalog::with(|e| {
            e["definition"]["variables"] = json!({ "map": { "default": "Island" } });
            e["definition"]["launch"][0]["args"] = json!([argument]);
        })
    };
    let entry = chosen("-map={{gw.var.map}}");
    assert_eq!(entry.findings(), Vec::<String>::new());
    assert_eq!(lowest_woven(&entry), "0.1.0");
    assert_finding(&chosen("-x").findings(), ENTRY, "variables.map");
    let limit = Catalog::with(|e| {
        e["definition"]["values"] = json!({ "max_players": { "default": 20 } });
        e["definition"]["launch"][0]["args"] = json!(["-players={{gw.max_players}}"]);
    });
    assert_eq!(limit.findings(), Vec::<String>::new());
    assert_eq!(lowest_woven(&limit), "0.3.0");
}

#[test]
fn a_game_token_needs_a_page_to_get_it_and_a_newer_woven() {
    let catalog = |values: serde_json::Value| {
        Catalog::with(|e| {
            e["definition"]["values"] = values;
            e["definition"]["launch"][0]["args"] = json!(["-token={{gw.game_token}}"]);
        })
    };
    let told = json!({ "help": "Create one per server", "url": "https://example.com/tokens" });
    let entry = catalog(json!({ "game_token": told }));
    assert_eq!(entry.findings(), Vec::<String>::new());
    assert_eq!(lowest_woven(&entry), "0.3.0");
    for silent in [json!({}), json!({ "game_token": { "required": true } })] {
        assert_finding(&catalog(silent).findings(), ENTRY, "values.game_token");
    }
}

#[test]
fn an_option_left_out_while_empty_needs_a_newer_woven() {
    let catalog = |argument: &str| {
        Catalog::with(|e| {
            e["definition"]["launch"][0]["options"] = json!([{
                "key": "join", "enabled": true, "omit_when_empty": true, "args": [argument],
            }]);
        })
    };
    let used = catalog("{{gw.password}}");
    assert_eq!(used.findings(), Vec::<String>::new());
    assert_eq!(lowest_woven(&used), "0.3.0");
    assert_finding(&catalog("-x").findings(), ENTRY, "omit_when_empty");
}

#[test]
fn an_archive_folder_is_checked_and_needs_a_newer_woven() {
    let catalog = |folder: &str| {
        Catalog::with(|e| e["definition"]["archive_folder"] = json!({"linux": folder}))
    };
    assert_eq!(lowest_woven(&catalog("*/Linux")), "0.3.0");
    assert_finding(&catalog("../x").findings(), ENTRY, "archive_folder.linux");
}

#[test]
fn schemas_are_written_and_stay_valid_content() {
    let catalog = Catalog::new();
    let written = catalog.open().write_schemas().unwrap();
    assert_eq!(written.len(), 3);
    catalog.open().write_schemas().unwrap();
    assert_eq!(catalog.findings(), Vec::<String>::new());
    let schema = std::fs::read_to_string(catalog.path().join("schemas/game.schema.json")).unwrap();
    assert!(schema.contains("\"launch\""), "the definition is described");
}

#[test]
fn compare_keeps_what_servers_depend_on() {
    let compare = |old: &Catalog, new: &Catalog| lines(&new.open().compare(&old.open()).unwrap());
    let old = Catalog::with(|e| {
        e["definition"]["launch"][0]["options"] = json!([{"key": "gui", "args": ["--gui"]}]);
    });
    assert_eq!(compare(&old, &old), Vec::<String>::new());

    // The entry loses its option, one item and renames a resource.
    let changed = |changes: Value, paths_revision: u32| {
        Catalog::with(|e| {
            e["definition"]["resources"][2]["key"] = json!("properties");
            e["definition"]["resources"][2]["items"]
                .as_array_mut()
                .unwrap()
                .remove(0);
            e["changes"] = changes;
            e["paths_revision"] = json!(paths_revision);
        })
    };
    let silent = compare(&old, &changed(json!({}), 0));
    for part in [
        "resource `server-properties` is gone",
        "`[]server-port` of resource `server-properties`",
        "option `gui`",
    ] {
        assert_finding(&silent, ENTRY, part);
    }
    let recorded = json!({
        "renamed": [{"type": "resource", "key": "properties",
                     "renamed_from": "server-properties"}],
        "removed": [
            {"type": "item", "resource": "properties", "item": {"key": "server-port"}},
            {"type": "option", "step": "server", "key": "gui"},
        ],
    });
    let new = changed(recorded, 0);
    assert_eq!(compare(&old, &new), Vec::<String>::new());
    assert_finding(&compare(&new, &changed(json!({}), 0)), ENTRY, "must stay");

    let moved = |revision: u32| {
        Catalog::with(|e| {
            e["definition"]["resources"][4]["path_linux"] = json!("universe");
            e["paths_revision"] = json!(revision);
        })
    };
    assert_finding(
        &compare(&Catalog::new(), &moved(0)),
        ENTRY,
        "raise paths_revision",
    );
    assert_eq!(compare(&Catalog::new(), &moved(1)), Vec::<String>::new());
    let unpacked = |revision: u32| {
        Catalog::with(|e| {
            e["definition"]["archive_folder"] = json!({"linux": "server"});
            e["paths_revision"] = json!(revision);
        })
    };
    assert_finding(
        &compare(&Catalog::new(), &unpacked(0)),
        ENTRY,
        "raise paths_revision",
    );
    assert_eq!(compare(&Catalog::new(), &unpacked(1)), Vec::<String>::new());
    let profile = |revision: u32| {
        Catalog::with(|e| {
            e["definition"]["profile_folder"] = json!({"windows": "profile"});
            e["paths_revision"] = json!(revision);
        })
    };
    assert_finding(
        &compare(&Catalog::new(), &profile(0)),
        ENTRY,
        "raise paths_revision",
    );
    assert_eq!(compare(&Catalog::new(), &profile(1)), Vec::<String>::new());
    assert_finding(&compare(&moved(2), &moved(1)), ENTRY, "must not go down");
    let started_in = |folder: Option<&str>, revision: u32| {
        Catalog::with(|e| {
            e["definition"]["launch"][0]["working_dir"] = json!(folder);
            e["paths_revision"] = json!(revision);
        })
    };
    let on_branch = |branch: Option<&str>, revision: u32| {
        Catalog::with(|e| {
            e["steam_server_app_id"] = json!(412_680);
            e.as_object_mut().unwrap().remove("version_check");
            e["definition"]["steam_branch"] = json!({"windows": branch});
            e["paths_revision"] = json!(revision);
        })
    };
    for (old, silent, said) in [
        (
            started_in(None, 0),
            started_in(Some("bin"), 0),
            started_in(Some("bin"), 1),
        ),
        (
            started_in(Some("bin"), 1),
            started_in(None, 1),
            started_in(None, 2),
        ),
        (
            on_branch(None, 0),
            on_branch(Some("evrima"), 0),
            on_branch(Some("evrima"), 1),
        ),
        (
            on_branch(Some("evrima"), 1),
            on_branch(Some("other"), 1),
            on_branch(Some("other"), 2),
        ),
    ] {
        assert_finding(&compare(&old, &silent), ENTRY, "raise paths_revision");
        assert_eq!(compare(&old, &said), Vec::<String>::new());
    }
    // The name of the default branch says nothing new.
    let named = on_branch(Some("public"), 0);
    assert_eq!(compare(&on_branch(None, 0), &named), Vec::<String>::new());
    // A helper that comes later moves nothing.
    let helper = Catalog::with(|e| {
        let mut step = e["definition"]["launch"][0].clone();
        step["key"] = json!("helper");
        step["working_dir"] = json!("bin");
        e["definition"]["launch"][0]["primary"] = json!(true);
        e["definition"]["launch"].as_array_mut().unwrap().push(step);
    });
    assert_eq!(compare(&Catalog::new(), &helper), Vec::<String>::new());
    // A world that is made for a server that has one under another name.
    let first = |creates: Option<&str>, revision: u32| {
        Catalog::with(|e| {
            e["paths_revision"] = json!(revision);
            if let Some(creates) = creates {
                let mut step = e["definition"]["launch"][0].clone();
                step["key"] = json!("create");
                step["first_start"] = json!({ "creates": creates });
                e["definition"]["launch"].as_array_mut().unwrap().push(step);
            }
        })
    };
    let one = first(Some("saves/one.zip"), 0);
    for old in [first(None, 0), first(Some("saves/world.zip"), 0)] {
        assert_finding(&compare(&old, &one), ENTRY, "first start");
        let said = first(Some("saves/one.zip"), 1);
        assert_eq!(compare(&old, &said), Vec::<String>::new());
    }
    // Or for one whose world has counted instead until now.
    let unless = |unless: Option<&str>, revision: u32| {
        Catalog::with(|e| {
            e["paths_revision"] = json!(revision);
            let mut step = e["definition"]["launch"][0].clone();
            step["key"] = json!("create");
            step["first_start"] = json!({ "creates": "saves/one.zip" });
            if let Some(unless) = unless {
                step["first_start"]["unless"] = json!(unless);
            }
            e["definition"]["launch"].as_array_mut().unwrap().push(step);
        })
    };
    let zips = unless(Some("saves/*.zip"), 0);
    assert_eq!(compare(&one, &zips), Vec::<String>::new());
    for other in [None, Some("saves/a*.zip")] {
        assert_finding(&compare(&zips, &unless(other, 0)), ENTRY, "unnecessary");
        assert_eq!(compare(&zips, &unless(other, 1)), Vec::<String>::new());
    }
    // Without the step no world is made.
    let gone = Catalog::with(|e| {
        e["changes"] = json!({ "removed": [{ "type": "step", "key": "create" }] });
    });
    assert_eq!(compare(&zips, &gone), Vec::<String>::new());

    let empty = Catalog::new();
    std::fs::remove_dir_all(empty.path().join("games")).unwrap();
    assert_finding(&compare(&Catalog::new(), &empty), ENTRY, "never removed");
    assert_eq!(compare(&empty, &Catalog::new()), Vec::<String>::new());
}

/// The files on the hosts keep the old format, and a start could not change them.
#[test]
fn compare_refuses_another_format_of_a_file_that_exists() {
    let compare = |old: &Catalog, new: &Catalog| lines(&new.open().compare(&old.open()).unwrap());
    let config = |key: &str, content: &str, path: &str, merges: bool| {
        let path_item = match content {
            "json" => "/port",
            "xml" => "a/port",
            _ => "",
        };
        let mut item = json!({"path": path_item, "value": "{{gw.game_port}}"});
        if content == "ini" {
            item["key"] = json!("port");
        }
        let resource = json!({
            "key": key, "kind": "config_file", "content": content, "load_existing": merges,
            "path_linux": path, "items": [item],
        });
        let removed = if key == "settings" {
            "second"
        } else {
            "settings"
        };
        Catalog::with(|e| {
            let resources = e["definition"]["resources"].as_array_mut().unwrap();
            resources.push(resource);
            let mut gone = vec![json!({"type": "resource", "key": removed})];
            if key == "settings" && content != "ini" {
                let item = json!({"key": "port"});
                gone.push(json!({"type": "item", "resource": key, "item": item}));
            }
            e["changes"] = json!({"removed": gone});
            e["paths_revision"] = json!(1);
        })
    };
    let ini = config("settings", "ini", "settings.cfg", true);
    for refused in [
        config("settings", "json", "settings.cfg", true),
        config("settings", "xml", "Settings.cfg", true),
        // Another resource, but the same file.
        config("second", "json", "settings.cfg", true),
    ] {
        let found = compare(&ini, &refused);
        assert_finding(&found, ENTRY, "settings.cfg` on Linux is ini and becomes");
    }
    for accepted in [
        config("settings", "ini", "settings.cfg", true),
        config("settings", "json", "settings.json", true),
        // Written anew at every start, whatever is there.
        config("settings", "json", "settings.cfg", false),
    ] {
        assert_eq!(compare(&ini, &accepted), Vec::<String>::new());
    }
}

/// Inputs both the importer and the command judge: a field of the game, its value and whether
/// it is accepted.
fn shared_cases() -> Vec<(&'static str, Value, bool)> {
    let steam = "https://cdn.cloudflare.steamstatic.com/a.jpg";
    vec![
        ("name", json!("  Minecraft  "), true),
        ("name", json!(""), false),
        ("name", json!("x".repeat(129)), false),
        ("slug", json!("minecraft-2"), true),
        ("slug", json!("Minecraft"), false),
        ("slug", json!("a--b"), false),
        ("description", json!("two\nlines"), true),
        ("description", json!("a\u{1b}b"), false),
        ("cover_image_url", json!(steam), true),
        ("cover_image_url", json!("https://example.com/a.jpg"), false),
        ("header_image_url", json!("javascript:alert(1)"), false),
        ("store_url", json!(""), true),
        ("store_url", json!("https://user@example.com/"), false),
        ("developers", json!([]), true),
        ("developers", json!([" "]), false),
        ("publishers", json!(["x".repeat(101)]), false),
        ("genres", json!(vec!["x"; 17]), false),
        ("steam_app_id", json!(1), true),
        ("steam_app_id", json!(-1), false),
        ("steam_server_app_id", json!(0), false),
        ("supports_linux", json!(false), true),
        ("definition", json!({"schema_version": 1}), true),
        ("definition", json!({"schema_version": 2}), false),
        (
            "definition",
            json!({"schema_version": 1, "surprise": true}),
            false,
        ),
        (
            "definition",
            json!({"schema_version": 1, "launch": [{"key": "a", "executable": "/bin/sh"}]}),
            false,
        ),
    ]
}

#[tokio::test]
async fn the_import_and_the_command_agree() {
    with_each_backend(|db, _| async move {
        let importer = Importer::new(
            db,
            ImagePolicy::steam(),
            ProfileRules::with_limit(1024 * 1024),
            false,
        );
        for (field, value, accepted) in shared_cases() {
            let mut entry = minecraft();
            entry.as_object_mut().unwrap().remove("version_check");
            let mut game = entry["game"].clone();
            let slug = game.as_object_mut().unwrap().remove("slug").unwrap();
            let name = game.as_object_mut().unwrap().remove("name").unwrap();
            let mut bundled = json!({
                "slug": slug, "name": name, "source_kind": "manual", "metadata": game,
                "default_profile": entry["definition"],
            });
            match field {
                "definition" => {
                    entry["definition"] = value.clone();
                    bundled["default_profile"] = value.clone();
                }
                "steam_app_id" | "steam_server_app_id" => {
                    entry[field] = value.clone();
                    bundled[field] = value.clone();
                    if field == "steam_server_app_id" {
                        bundled["source_kind"] = json!("steam");
                    }
                }
                "name" | "slug" => {
                    entry["game"][field] = value.clone();
                    bundled[field] = value.clone();
                    if field == "slug" {
                        entry["id"] = value.clone();
                    }
                }
                _ => {
                    entry["game"][field] = value.clone();
                    bundled["metadata"][field] = value.clone();
                }
            }
            let bundle = json!({"format": "gameweaver-catalog", "schema_version": 1,
                                "games": [bundled]});
            let bundle = RawBundle::parse(bundle.to_string().as_bytes(), 1 << 20).unwrap();
            let report = importer.import(bundle, true).await.unwrap();
            assert_eq!(
                report.rejected.is_empty(),
                accepted,
                "import, {field} = {value}: {:?}",
                report.rejected
            );
            let folder = entry["id"].as_str().unwrap().to_owned();
            let folder = if field == "slug" && !accepted {
                "minecraft-java".to_owned()
            } else {
                folder
            };
            let catalog = Catalog::new();
            std::fs::remove_dir_all(catalog.path().join("games")).unwrap();
            catalog.put_json(&format!("games/{folder}/game.json"), &entry);
            let found = catalog.findings();
            assert_eq!(
                found.is_empty(),
                accepted,
                "validate, {field} = {value}: {found:?}"
            );
        }
    })
    .await;
}

/// Run the built program with a configuration that would fail if it were read.
fn command(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gw-server"))
        .arg("catalog")
        .args(args)
        .env("GW_CONFIG", "does-not-exist.toml")
        .output()
        .unwrap()
}

#[test]
fn the_commands_need_only_the_directory() {
    let catalog = Catalog::new();
    let dir = catalog.path().to_str().unwrap();
    let ok = command(&["validate", dir]);
    assert!(ok.status.success(), "{ok:?}");
    assert_eq!(String::from_utf8_lossy(&ok.stdout).trim(), "ok: 1 entries");
    assert!(command(&["schema", dir]).status.success());
    assert!(command(&["compare", dir, dir]).status.success());
    let index = command(&[
        "index",
        dir,
        "--sequence",
        "1",
        "--created-at",
        "2026-12-29T00:00:00Z",
        "--commit",
        COMMIT,
    ]);
    assert!(index.status.success(), "{index:?}");

    catalog.put_json(ENTRY, &json!({"\u{1b}[31mred\u{202e}": 1}));
    let text = command(&["validate", dir]);
    assert_eq!(text.status.code(), Some(1));
    let stdout = String::from_utf8(text.stdout).unwrap();
    assert!(
        stdout.starts_with(&format!("{ENTRY}: unknown field")),
        "{stdout}"
    );
    assert!(!stdout.contains(['\u{1b}', '\u{202e}']), "{stdout:?}");

    let parsed = command(&["validate", dir, "--format", "json"]);
    assert_eq!(parsed.status.code(), Some(1));
    let parsed: Value = serde_json::from_slice(&parsed.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["problems"][0]["file"], ENTRY);
}
