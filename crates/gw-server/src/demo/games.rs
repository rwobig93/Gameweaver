//! The games of the demo: one built-in definition and invented games, each with versions,
//! files and our own drawn images.

use anyhow::Context;
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::games::{GameRepo, GameRow, GameVersionRow, SqlGameRepo};
use gw_db::repo::profiles::{KIND_DEFAULT, ORIGIN_NATIVE, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::{Db, new_id};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::art::Scene;
use super::clock::DemoClock;
use crate::auth::hex;
use crate::catalog::collection::Catalog;
use crate::catalog::images::{GameImages, ImageKind};
use crate::catalog::profiles::ProfileRules;

const PROFILE_LIMIT_BYTES: i64 = 1024 * 1024;
const DAY: i64 = 24 * 60;

/// A game of the demo before it has an id.
struct GameSeed {
    name: &'static str,
    slug: &'static str,
    description: &'static str,
    /// Made-up Steam app ids of the client and the server.
    steam: Option<(i64, i64)>,
    developer: &'static str,
    genre: &'static str,
    /// Oldest first; the last one is current.
    versions: &'static [&'static str],
    scene: Scene,
}

/// The built-in game, whose name and definition come with the server.
const BUILTIN: GameSeed = GameSeed {
    name: "",
    slug: "minecraft-java",
    description: "",
    steam: None,
    developer: "Mojang Studios",
    genre: "Sandbox",
    versions: &["1.20.6", "1.21.1", "1.21.4"],
    scene: Scene::Meadow,
};

const INVENTED: [GameSeed; 5] = [
    GameSeed {
        name: "Stonehaven",
        slug: "stonehaven",
        description: "A cooperative building and survival game with a dedicated server from Steam.",
        steam: Some((999_001, 999_002)),
        developer: "Example Studio",
        genre: "Survival",
        versions: &["build 15100", "build 15432"],
        scene: Scene::Keep,
    },
    GameSeed {
        name: "Dustline Arena",
        slug: "dustline-arena",
        description: "A small arena shooter with a self-hosted server archive.",
        steam: None,
        developer: "Example Studio",
        genre: "Shooter",
        versions: &["0.9.1", "0.9.2"],
        scene: Scene::Arena,
    },
    GameSeed {
        name: "Tidewater Frontier",
        slug: "tidewater-frontier",
        description: "Sail, trade and settle a chain of islands with friends.",
        steam: Some((999_011, 999_012)),
        developer: "Lantern Works",
        genre: "Adventure",
        versions: &["build 8801", "build 8917"],
        scene: Scene::Sea,
    },
    GameSeed {
        name: "Orbit Salvage",
        slug: "orbit-salvage",
        description: "Crew a salvage tug and strip derelict stations before they fall.",
        steam: None,
        developer: "Lantern Works",
        genre: "Simulation",
        versions: &["2.3.0", "2.4.1"],
        scene: Scene::Orbit,
    },
    GameSeed {
        name: "Emberfall Valley",
        slug: "emberfall-valley",
        description: "Hold a mountain village through a long volcanic winter.",
        steam: None,
        developer: "Example Studio",
        genre: "Strategy",
        versions: &["1.0.3", "1.1.0"],
        scene: Scene::Embers,
    },
];

/// A stored game of the demo.
#[derive(Debug, Clone)]
pub(super) struct DemoGame {
    pub id: String,
    pub slug: &'static str,
    /// The current version.
    pub build: &'static str,
    /// Set for the games that need a license accepted per server.
    pub eula: bool,
}

/// The definition of the invented games: a plain dedicated server with one settings file.
fn definition(slug: &str) -> Value {
    let executable = format!("{slug}-server");
    let item = |key: &str, value: &str, name: &str| json!({"key": key, "value": value, "friendly_name": name});
    json!({
        "schema_version": 1,
        "resources": [
            {"key": "server", "kind": "executable", "content": "binary",
             "path_windows": format!("{executable}.exe"), "path_linux": executable},
            {"key": "server-config", "kind": "config_file", "content": "ini",
             "path_windows": "server.cfg", "path_linux": "server.cfg", "restart_required": true,
             "items": [
                item("name", "{{gw.server_name}}", "Server name"),
                item("port", "{{gw.game_port}}", "Game port"),
                item("max-players", "{{gw.max_players}}", "Player limit"),
                item("difficulty", "normal", "Difficulty"),
                item("autosave-minutes", "10", "Autosave interval (minutes)"),
                item("friendly-fire", "false", "Friendly fire"),
                item("welcome", "Welcome aboard", "Welcome message")
             ]},
            {"key": "latest-log", "kind": "log_file", "content": "ignore",
             "path_windows": "logs/server.log", "path_linux": "logs/server.log"},
            {"key": "saves", "kind": "save_path_root", "content": "ignore",
             "path_windows": "saves", "path_linux": "saves"},
            {"key": "backup-saves", "kind": "backup_path", "content": "ignore",
             "path_windows": "saves", "path_linux": "saves"}
        ],
        "launch": [{"key": "server", "executable": "server", "args": ["-dedicated"]}],
        "stop": {"method": "stdin", "command": "quit", "graceful_timeout_secs": 30},
        "ports": {"ports": [
            {"role": "game", "protocol": "udp"},
            {"role": "query", "protocol": "udp"}
        ]}
    })
}

struct GameStore<'a> {
    db: &'a Db,
    clock: DemoClock,
    images: GameImages,
}

impl GameStore<'_> {
    async fn insert(
        &self,
        seed: &GameSeed,
        name: &str,
        description: &str,
        definition: &Value,
    ) -> anyhow::Result<String> {
        let id = new_id();
        let at = self.clock.ago(9 * DAY);
        let checked = ProfileRules::with_limit(PROFILE_LIMIT_BYTES)
            .check_default(definition)
            .map_err(|e| anyhow::anyhow!("the demo profile of {name} is invalid: {e:?}"))?;
        let latest = seed.versions.last().copied().unwrap_or_default();
        let game = GameRow {
            id: id.clone(),
            name: name.to_owned(),
            slug: seed.slug.to_owned(),
            description: description.to_owned(),
            source_kind: Self::source(seed),
            steam_app_id: seed.steam.map(|s| s.0),
            steam_server_app_id: seed.steam.map(|s| s.1),
            supports_windows: true,
            supports_linux: true,
            latest_version: latest.to_owned(),
            latest_version_checked_at: Some(self.clock.ago(25)),
            default_profile_id: None,
            cover_image_url: String::new(),
            header_image_url: String::new(),
            store_url: String::new(),
            created_at: at.clone(),
            updated_at: at.clone(),
            developers: serde_json::to_string(&[seed.developer])?,
            publishers: serde_json::to_string(&[seed.developer])?,
            genres: serde_json::to_string(&[seed.genre])?,
        };
        let profile = ProfileRow {
            id: new_id(),
            game_id: id.clone(),
            kind: KIND_DEFAULT.to_owned(),
            name: format!("{name} default"),
            owner_id: None,
            allow_auto_delete: false,
            origin: ORIGIN_NATIVE.to_owned(),
            review_required: false,
            definition_json: checked.json,
            schema_version: checked.schema_version,
            version: 1,
            created_at: at.clone(),
            updated_at: at,
        };
        let (versions, files) = self.versions(seed, &id);
        let (games, profiles, game_files) = (
            SqlGameRepo::new(self.db.clone()),
            SqlProfileRepo::new(self.db.clone()),
            SqlGameFileRepo::new(self.db.clone()),
        );
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    games.create_in(tx, &game).await?;
                    profiles.create_in(tx, &profile).await?;
                    for version in &versions {
                        games.record_version_in(tx, version).await?;
                    }
                    for file in &files {
                        game_files.create_in(tx, file).await?;
                    }
                    Ok(())
                })
            })
            .await
            .with_context(|| format!("cannot store the game {name}"))?;
        for kind in ImageKind::ALL {
            self.images
                .upload(self.db, &id, kind, seed.scene.png(kind)?)
                .await
                .context("cannot store a demo image")?
                .map_err(|e| anyhow::anyhow!("a demo image was refused: {e:?}"))?;
        }
        Ok(id)
    }

    fn source(seed: &GameSeed) -> String {
        if seed.steam.is_some() {
            "steam"
        } else {
            "manual"
        }
        .to_owned()
    }

    /// The version history of a game and, for manual games, one uploaded file per version.
    fn versions(&self, seed: &GameSeed, id: &str) -> (Vec<GameVersionRow>, Vec<GameFileRow>) {
        let count = i64::try_from(seed.versions.len()).unwrap_or_default();
        let mut versions = Vec::new();
        let mut files = Vec::new();
        for (version, index) in seed.versions.iter().zip(0_i64..) {
            let current = index == count - 1;
            let notes = if current {
                "Current release"
            } else {
                "Previous release"
            };
            let at = self.clock.ago(DAY * (2 + 9 * (count - 1 - index)));
            versions.push(GameVersionRow {
                id: new_id(),
                game_id: id.to_owned(),
                version: (*version).to_owned(),
                build_id: String::new(),
                detected_at: at.clone(),
                source: Self::source(seed),
                notes: notes.to_owned(),
                is_current: current,
            });
            if seed.steam.is_none() {
                let file = new_id();
                let extension = if seed.slug == BUILTIN.slug {
                    "jar"
                } else {
                    "tar.gz"
                };
                files.push(GameFileRow {
                    id: file.clone(),
                    game_id: id.to_owned(),
                    version: (*version).to_owned(),
                    os: String::new(),
                    filename: format!("{}-{version}.{extension}", seed.slug),
                    format: if extension == "jar" {
                        "binary"
                    } else {
                        "tar_gz"
                    }
                    .into(),
                    size: 52_428_800 + index * 3_145_728,
                    sha256: hex(&Sha256::digest(format!("{}-{version}", seed.slug))),
                    storage_path: format!("files/{id}/{file}"),
                    uploaded_by: None,
                    created_at: at,
                    is_current: current,
                    notes: notes.to_owned(),
                });
            }
        }
        (versions, files)
    }
}

/// Store every game with its images; `data_dir` is only needed to construct the image
/// service, uploads live in the database.
pub(super) async fn insert(
    db: &Db,
    clock: DemoClock,
    data_dir: &std::path::Path,
) -> anyhow::Result<Vec<DemoGame>> {
    let store = GameStore {
        db,
        clock,
        images: GameImages::new(data_dir),
    };
    let catalog = Catalog::built_in().context("cannot load the built-in games")?;
    let minecraft = catalog
        .get(BUILTIN.slug)
        .context("the Minecraft definition is missing")?;
    let info = minecraft.info();
    let id = store
        .insert(
            &BUILTIN,
            &info.name,
            &info.description,
            minecraft.definition(),
        )
        .await?;
    let mut made = vec![DemoGame {
        id,
        slug: BUILTIN.slug,
        build: "1.21.4",
        eula: true,
    }];
    for seed in &INVENTED {
        let id = store
            .insert(seed, seed.name, seed.description, &definition(seed.slug))
            .await?;
        made.push(DemoGame {
            id,
            slug: seed.slug,
            build: seed.versions.last().copied().unwrap_or_default(),
            eula: false,
        });
    }
    Ok(made)
}
