//! A catalog repository as servers download it, the two public addresses and a custom one that
//! answer with it, and a sync that asks them.
//!
//! The files are laid out as on the branch `stable`: the entries for Minecraft Java and Valheim,
//! the list of Steam servers and the index, signed with a throwaway key.
//!
//! Declared once in `tests/it/main.rs` as `catalog_source`, next to the modules it uses.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use gw_common::net::{HostAllowlist, NetClientBuilder, SharedAllowlist};
use gw_db::Db;
use gw_server::catalog::collection::{Catalog, CatalogGame, Edition};
use gw_server::catalog::entry::Entry;
use gw_server::catalog::repo_sync::fetch::Endpoints;
use gw_server::catalog::repo_sync::keys::CatalogKeys;
use gw_server::catalog::repo_sync::store::CatalogStore;
use gw_server::catalog::repo_sync::{CatalogSync, SyncReport};
use gw_server::catalog::repository::{INDEX_FORMAT, Index, IndexFile, IndexGame};
use gw_server::jobs::registry::JobDeps;
use gw_server::notifications::Notifier;
use semver::Version;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::authz::World;
use crate::catalog_export_api::Signer;

pub const MINECRAFT: &str = include_str!("../../catalog/games/minecraft-java/game.json");
pub const VALHEIM: &str = include_str!("catalog-valheim.json");
const SERVERS: &str = include_str!("../../catalog/steam/servers.json");
pub const INDEX: &str = "index.json";
pub const SIGNATURE: &str = "index.json.minisig2";
/// The version the server of the tests has.
pub const SERVER: Version = Version::new(0, 3, 0);

pub fn document(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    gw_server::auth::hex(&Sha256::digest(bytes))
}

/// One entry of a tar archive with any name and kind.
pub fn tar_entry(name: &str, kind: u8, link: &str, content: &[u8]) -> Vec<u8> {
    let mut head = [0_u8; 512];
    let mut put = |at: usize, bytes: &[u8]| head[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, name.as_bytes());
    put(100, b"0000644\0");
    put(108, b"0000000\0");
    put(116, b"0000000\0");
    put(124, format!("{:011o}\0", content.len()).as_bytes());
    put(136, b"00000000000\0");
    put(148, b"        ");
    put(156, &[kind]);
    put(157, link.as_bytes());
    put(257, b"ustar\x0000");
    let sum: u32 = head.iter().map(|b| u32::from(*b)).sum();
    head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut out = head.to_vec();
    out.extend_from_slice(content);
    out.resize(out.len().next_multiple_of(512), 0);
    out
}

pub fn tar_gz(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    for entry in entries {
        gz.write_all(entry).unwrap();
    }
    gz.write_all(&[0; 1024]).unwrap();
    gz.finish().unwrap()
}

/// `files` as a forge packs them, below one folder.
pub fn archive(files: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let entries: Vec<_> = files
        .iter()
        .map(|(path, bytes)| tar_entry(&format!("catalog-stable/{path}"), b'0', "", bytes))
        .collect();
    tar_gz(&entries)
}

/// One publish of the catalog.
#[derive(Clone)]
pub struct Publish {
    pub sequence: u64,
    pub created_at: String,
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Publish {
    /// A small catalog of two games, whatever the built-in one holds.
    pub fn new(sequence: u64) -> Self {
        let mut files = BTreeMap::new();
        for (path, text) in [
            (
                "catalog.json",
                r#"{"format":"gameweaver-catalog-repository","schema_version":1,"min_server_version":"0.3.0"}"#,
            ),
            ("README.md", "# Catalog\n"),
            ("docs/entries.md", "# Entries\n"),
            ("steam/servers.json", SERVERS),
        ] {
            files.insert(path.to_owned(), text.as_bytes().to_vec());
        }
        Self {
            sequence,
            created_at: jiff::Timestamp::now().to_string(),
            files,
        }
        .entry(&document(MINECRAFT))
        .entry(&document(VALHEIM))
    }

    /// The same publish made `days` ago.
    #[must_use]
    pub fn days_old(mut self, days: i64) -> Self {
        let then = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days);
        self.created_at = then.to_string();
        self
    }

    #[must_use]
    pub fn entry(mut self, entry: &Value) -> Self {
        let slug = entry["id"].as_str().unwrap();
        self.files.insert(
            format!("games/{slug}/game.json"),
            entry.to_string().into_bytes(),
        );
        self
    }

    #[must_use]
    pub fn edit(self, slug: &str, change: impl FnOnce(&mut Value)) -> Self {
        let mut entry: Value =
            serde_json::from_slice(&self.files[&format!("games/{slug}/game.json")]).unwrap();
        change(&mut entry);
        self.entry(&entry)
    }

    #[must_use]
    pub fn file(mut self, path: &str, bytes: &[u8]) -> Self {
        self.files.insert(path.to_owned(), bytes.to_vec());
        self
    }

    pub fn index(&self) -> Index {
        let slugs: Vec<&str> = self
            .files
            .keys()
            .filter_map(|p| p.strip_prefix("games/")?.strip_suffix("/game.json"))
            .collect();
        Index {
            format: INDEX_FORMAT.to_owned(),
            sequence: self.sequence,
            created_at: self.created_at.clone(),
            commit: "a".repeat(40),
            min_server_version: "0.3.0".to_owned(),
            files: self
                .files
                .iter()
                .map(|(path, bytes)| IndexFile {
                    path: path.clone(),
                    size: bytes.len() as u64,
                    sha256: sha256(bytes),
                })
                .collect(),
            games: slugs
                .into_iter()
                .map(|slug| IndexGame {
                    slug: slug.to_owned(),
                    path: format!("games/{slug}/game.json"),
                    min_server_version: "0.3.0".to_owned(),
                    min_woven_version: "0.1.0".to_owned(),
                })
                .collect(),
        }
    }

    /// Its files with `index`, signed with `signer`.
    pub fn with_index(&self, index: &Index, signer: &Signer) -> BTreeMap<String, Vec<u8>> {
        let index = serde_json::to_vec(index).unwrap();
        let mut files = self.files.clone();
        files.insert(SIGNATURE.to_owned(), signer.sign(&index).into_bytes());
        files.insert(INDEX.to_owned(), index);
        files
    }

    pub fn signed(&self, signer: &Signer) -> BTreeMap<String, Vec<u8>> {
        self.with_index(&self.index(), signer)
    }

    pub fn pack(&self, signer: &Signer) -> Vec<u8> {
        archive(&self.signed(signer))
    }
}

/// What an address answers and what it was asked.
#[derive(Default)]
struct Place {
    status: Option<StatusCode>,
    body: Vec<u8>,
    location: Option<String>,
    asked: usize,
    unchanged: usize,
}

type Places = Arc<Mutex<BTreeMap<String, Place>>>;

async fn answer(
    State(places): State<Places>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let mut places = places.lock().unwrap();
    let place = places.entry(name).or_default();
    place.asked += 1;
    if let Some(location) = &place.location {
        return (StatusCode::FOUND, [(header::LOCATION, location.clone())]).into_response();
    }
    if let Some(status) = place.status {
        return status.into_response();
    }
    if place.body.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let etag = format!("\"{}\"", sha256(&place.body));
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| *v == *etag)
    {
        place.unchanged += 1;
        return StatusCode::NOT_MODIFIED.into_response();
    }
    ([(header::ETAG, etag)], place.body.clone()).into_response()
}

/// The addresses `github`, `gitlab` and `custom` on this machine.
#[derive(Clone)]
pub struct Forge {
    places: Places,
    base: String,
}

impl Forge {
    pub async fn start() -> Self {
        let places = Places::default();
        let app = Router::new()
            .route("/{name}", get(answer))
            .with_state(Arc::clone(&places));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { places, base }
    }

    fn set(&self, name: &str, change: impl FnOnce(&mut Place)) {
        let mut places = self.places.lock().unwrap();
        let place = places.entry(name.to_owned()).or_default();
        (place.status, place.location) = (None, None);
        change(place);
    }

    pub fn serve(&self, name: &str, archive: Vec<u8>) {
        self.set(name, |place| place.body = archive);
    }

    pub fn fail(&self, name: &str, status: u16) {
        let status = StatusCode::from_u16(status).unwrap();
        self.set(name, |place| place.status = Some(status));
    }

    pub fn redirect(&self, name: &str, to: &str) {
        let to = format!("{}/{to}", self.base);
        self.set(name, |place| place.location = Some(to));
    }

    /// How often `name` was asked, and how often it answered that nothing changed.
    pub fn asked(&self, name: &str) -> (usize, usize) {
        let places = self.places.lock().unwrap();
        places
            .get(name)
            .map_or((0, 0), |place| (place.asked, place.unchanged))
    }

    pub fn endpoints(&self) -> Endpoints {
        Endpoints {
            github: format!("{}/github", self.base),
            gitlab: format!("{}/gitlab", self.base),
            custom: Some(format!("{}/custom", self.base)),
        }
    }
}

/// A catalog compiled into a server, as `sequence`.
pub fn built_in(sequence: u64, entries: &[Value]) -> Catalog {
    let games = entries
        .iter()
        .map(|entry| {
            let entry: Entry = serde_json::from_value(entry.clone()).unwrap();
            CatalogGame::new(entry).unwrap()
        })
        .collect();
    let edition = Edition {
        sequence,
        ..Edition::default()
    };
    Catalog::new(games, Vec::new(), None, edition)
}

/// A server with the sync, its keys and the addresses it asks.
pub struct Source {
    pub db: Db,
    pub world: World,
    pub forge: Forge,
    pub current: Signer,
    pub next: Signer,
    pub allow: SharedAllowlist,
}

impl Source {
    /// Give the server of `world` other catalog keys and local addresses.
    pub async fn new(world: World) -> Self {
        let (list, _) = HostAllowlist::parse(&["127.0.0.0/8"]);
        let mut source = Self {
            db: world.db().clone(),
            world,
            forge: Forge::start().await,
            current: Signer::new(7),
            next: Signer::new(8),
            allow: SharedAllowlist::new(list),
        };
        let local = json!(["127.0.0.0/8"]);
        Box::pin(source.set("net.allowed_private_hosts", local)).await;
        // Most tests look at the games they made.
        Box::pin(source.set("catalog.auto_add", json!(false))).await;
        source.restart(built_in(0, &[document(MINECRAFT)]));
        source
    }

    fn keys(&self) -> CatalogKeys {
        CatalogKeys::for_tests(&[&self.current.public_key(), &self.next.public_key()]).unwrap()
    }

    /// The server starts again with `catalog` compiled in.
    pub fn restart(&mut self, catalog: Catalog) {
        let store = CatalogStore::new(self.world.app.dir.path())
            .with_keys(self.keys())
            .with_build(SERVER, catalog);
        self.world.app.state.catalog = Arc::new(store);
    }

    pub async fn set(&self, key: &str, value: Value) {
        let settings = self.world.app.state.settings.as_ref().unwrap();
        let change = BTreeMap::from([(key.to_owned(), value)]);
        let prepared = settings.prepare(&change).map_err(|_| ()).unwrap();
        settings.apply(prepared, None).await.unwrap();
    }

    /// Whether the settings take `value` for `key`.
    pub fn takes(&self, key: &str, value: Value) -> bool {
        let settings = self.world.app.state.settings.as_ref().unwrap();
        settings
            .prepare(&BTreeMap::from([(key.to_owned(), value)]))
            .is_ok()
    }

    pub fn publish(&self, name: &str, publish: &Publish) {
        self.forge.serve(name, publish.pack(&self.current));
    }

    pub fn sync(&self) -> CatalogSync {
        let state = &self.world.app.state;
        let deps = JobDeps::new(
            self.db.clone(),
            Arc::clone(&state.config),
            Arc::clone(&state.auth),
        )
        .unwrap()
        .with_settings(state.settings.clone())
        .with_events(Some(Arc::clone(&state.events)))
        .with_catalog(Some(Arc::clone(&state.catalog)));
        CatalogSync::new(&deps).with_network(
            self.forge.endpoints(),
            NetClientBuilder::new(self.allow.clone()),
            self.allow.clone(),
        )
    }

    pub async fn run(&self) -> SyncReport {
        self.sync().run().await.unwrap()
    }

    /// Run a sync that finds no usable catalog and answer with the reason.
    pub async fn fails(&self) -> String {
        self.sync().run().await.unwrap_err().to_string()
    }

    /// The catalog in use.
    pub async fn catalog(&self) -> Arc<Catalog> {
        self.world.app.state.current_catalog().await.unwrap()
    }

    pub async fn sequence(&self) -> u64 {
        self.catalog().await.edition().sequence
    }

    /// Change the database behind the server's back.
    pub async fn sql(&self, statement: &'static str) {
        match &self.db {
            Db::Sqlite(p) => {
                sqlx::query(statement).execute(&p.writer).await.unwrap();
            }
            Db::Postgres(p) => {
                sqlx::query(statement).execute(&p.pool).await.unwrap();
            }
        }
    }

    /// Titles of what the admin was told, the newest first.
    pub async fn notices(&self) -> Vec<String> {
        let notes = Notifier::new(self.db.clone(), Arc::clone(&self.world.app.state.events))
            .list(&self.world.admin.0.id, false, None, None)
            .await
            .unwrap();
        notes.items.into_iter().map(|n| n.title).collect()
    }
}
