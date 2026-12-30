//! The servers of the demo, and the order in which everything is stored.

use std::path::Path;

use anyhow::Context;
use gw_db::repo::favorites::{FavoriteRepo, SqlFavoriteRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SecretColumn, SqlGameServerRepo};
use gw_db::repo::grants::{GrantRepo, GrantRow, SqlGrantRepo};
use gw_db::repo::profiles::{ORIGIN_NATIVE, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::{Db, new_id};
use gw_protocol::event::ServerRunState;

use super::clock::DemoClock;
use super::games::{self, DemoGame};
use super::history::History;
use super::people::People;
use crate::crypto::{SecretBinding, SecretStore};
use crate::rbac::catalog::Level;
use crate::rbac::manage::{grant_owner_in, owner_row};
use crate::rbac::scope::{ScopeKey, ScopeKind};
use crate::servers::service::SECRET_TABLE;

const DAY: i64 = 24 * 60;

/// A host that went through enrollment, as far as the data needs it.
#[derive(Debug, Clone)]
pub(super) struct HostRef {
    /// Row id of the host.
    pub id: String,
    /// Which of the demo hosts it is.
    pub index: usize,
}

/// A server of the demo and what its fake host reports about it.
#[derive(Debug, Clone)]
pub(super) struct DemoServer {
    pub id: String,
    pub host_id: String,
    pub game_id: String,
    pub name: &'static str,
    pub state: ServerRunState,
    pub build: &'static str,
    pub size_gib: u64,
    pub players: Option<u32>,
    pub max_players: u32,
    /// Set for Minecraft servers, which log and keep files their own way.
    pub minecraft: bool,
    /// CPU load while running, in percent.
    pub cpu: f32,
}

impl DemoServer {
    /// Memory in use while running.
    pub(super) fn memory_bytes(&self) -> u64 {
        self.size_gib * 1024 * 1024 * 1024 / 2 + 1500 * 1024 * 1024
    }
}

/// What the fake hosts need to know about the seeded data.
pub(super) struct World {
    pub clock: DemoClock,
    pub servers: Vec<DemoServer>,
}

impl World {
    pub(super) fn servers_on(&self, host_id: &str) -> Vec<DemoServer> {
        self.servers
            .iter()
            .filter(|s| s.host_id == host_id)
            .cloned()
            .collect()
    }
}

/// How a server of the demo is laid out before ids are known.
struct ServerPlan {
    name: &'static str,
    host: usize,
    game: &'static str,
    owner: &'static str,
    state: ServerRunState,
    port: i64,
    players: Option<u32>,
    max_players: u32,
    cpu: f32,
    /// Overridden settings of the server's configuration file.
    overrides: &'static [(&'static str, &'static str)],
}

const MINECRAFT: &str = "minecraft-java";

const SERVERS: [ServerPlan; 8] = [
    ServerPlan {
        name: "Survival World",
        host: 0,
        game: MINECRAFT,
        owner: "casey.quinn",
        state: ServerRunState::Running,
        port: 25565,
        players: Some(4),
        max_players: 20,
        cpu: 34.0,
        overrides: &[("difficulty", "hard"), ("view-distance", "12")],
    },
    ServerPlan {
        name: "Creative Build",
        host: 0,
        game: MINECRAFT,
        owner: "jamie.lee",
        state: ServerRunState::Running,
        port: 25566,
        players: Some(3),
        max_players: 10,
        cpu: 19.0,
        overrides: &[("gamemode", "creative")],
    },
    ServerPlan {
        name: "Stone Keep",
        host: 1,
        game: "stonehaven",
        owner: "alex.morgan",
        state: ServerRunState::Running,
        port: 27015,
        players: Some(7),
        max_players: 16,
        cpu: 46.0,
        overrides: &[("difficulty", "hard")],
    },
    ServerPlan {
        name: "Stone Keep Test",
        host: 1,
        game: "stonehaven",
        owner: "casey.quinn",
        state: ServerRunState::Crashed,
        port: 27025,
        players: None,
        max_players: 8,
        cpu: 0.0,
        overrides: &[],
    },
    ServerPlan {
        name: "Modded Pack",
        host: 2,
        game: MINECRAFT,
        owner: "noor.haddad",
        state: ServerRunState::Updating,
        port: 25575,
        players: None,
        max_players: 12,
        cpu: 0.0,
        overrides: &[],
    },
    ServerPlan {
        name: "Hardcore Weekend",
        host: 2,
        game: MINECRAFT,
        owner: "sam.rivera",
        state: ServerRunState::Running,
        port: 25585,
        players: Some(2),
        max_players: 8,
        cpu: 27.0,
        overrides: &[("difficulty", "hard"), ("hardcore", "true")],
    },
    ServerPlan {
        name: "Arena Nights",
        host: 0,
        game: "dustline-arena",
        owner: "alex.morgan",
        state: ServerRunState::Running,
        port: 28015,
        players: Some(9),
        max_players: 16,
        cpu: 22.0,
        overrides: &[],
    },
    ServerPlan {
        name: "Salvage Run",
        host: 1,
        game: "orbit-salvage",
        owner: "jamie.lee",
        state: ServerRunState::Stopped,
        port: 28115,
        players: None,
        max_players: 6,
        cpu: 0.0,
        overrides: &[],
    },
];

const FAVORITES: [(&str, &str); 7] = [
    ("casey.quinn", "Survival World"),
    ("casey.quinn", "Stone Keep"),
    ("casey.quinn", "Arena Nights"),
    ("casey.quinn", "Creative Build"),
    ("jamie.lee", "Arena Nights"),
    ("jamie.lee", "Creative Build"),
    ("jamie.lee", "Salvage Run"),
];

/// Servers shared with someone who does not own them.
const SHARED: [(&str, &str, Level); 2] = [
    ("jamie.lee", "Arena Nights", Level::Start),
    ("noor.haddad", "Survival World", Level::Edit),
];

fn state_text(state: ServerRunState) -> &'static str {
    match state {
        ServerRunState::NotInstalled => "not_installed",
        ServerRunState::Installing => "installing",
        ServerRunState::Stopped => "stopped",
        ServerRunState::Starting => "starting",
        ServerRunState::Running => "running",
        ServerRunState::Stopping => "stopping",
        ServerRunState::Updating => "updating",
        ServerRunState::Crashed => "crashed",
        ServerRunState::Failed => "failed",
    }
}

fn server_key(id: &str) -> ScopeKey {
    ScopeKey {
        kind: ScopeKind::Server,
        id: id.to_owned(),
    }
}

/// The server's own configuration layer.
fn overlay(game: &DemoGame, overrides: &[(&str, &str)]) -> String {
    if overrides.is_empty() {
        return r#"{"schema_version":1}"#.to_owned();
    }
    let resource = if game.slug == MINECRAFT {
        "server-properties"
    } else {
        "server-config"
    };
    let items: Vec<_> = overrides
        .iter()
        .map(|(key, value)| serde_json::json!({"key": key, "value": value}))
        .collect();
    serde_json::json!({"schema_version": 1, "resources": [{"key": resource, "items": items}]})
        .to_string()
}

struct Servers<'a> {
    db: &'a Db,
    clock: DemoClock,
    people: &'a People,
    hosts: &'a [HostRef],
    games: &'a [DemoGame],
    secrets: Option<&'a SecretStore>,
}

impl Servers<'_> {
    async fn insert(&self, plan: &ServerPlan) -> anyhow::Result<DemoServer> {
        let host = self
            .hosts
            .iter()
            .find(|h| h.index == plan.host)
            .context("a demo host is missing")?;
        let game = self
            .games
            .iter()
            .find(|g| g.slug == plan.game)
            .context("a demo game is missing")?;
        let running = plan.state == ServerRunState::Running;
        let at = self.clock.ago(6 * DAY);
        let id = new_id();
        let owner = self.people.id(plan.owner).to_owned();
        let override_id = new_id();
        let profile = ProfileRow {
            id: override_id.clone(),
            game_id: game.id.clone(),
            kind: "server".to_owned(),
            name: format!("{} overrides", plan.name),
            owner_id: Some(owner.clone()),
            allow_auto_delete: false,
            origin: ORIGIN_NATIVE.to_owned(),
            review_required: false,
            definition_json: overlay(game, plan.overrides),
            schema_version: 1,
            version: 1,
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let row = GameServerRow {
            id: id.clone(),
            name: plan.name.to_owned(),
            owner_id: Some(owner.clone()),
            host_id: host.id.clone(),
            game_id: game.id.clone(),
            override_profile_id: override_id,
            shared_profile_id: None,
            desired_state: if running { "running" } else { "stopped" }.to_owned(),
            actual_state: state_text(plan.state).to_owned(),
            state_reason: (plan.state == ServerRunState::Crashed)
                .then(|| "the process exited unexpectedly".to_owned()),
            state_changed_at: Some(self.clock.ago(95)),
            build_version: game.build.to_owned(),
            config_hash: String::new(),
            config_revision: 1,
            game_port: Some(plan.port),
            peer_port: None,
            query_port: Some(plan.port + 1),
            rcon_port: game.eula.then_some(plan.port + 100),
            password_secret_id: None,
            admin_password_secret_id: None,
            rcon_password_secret_id: None,
            game_token_secret_id: None,
            is_private: false,
            eula_accepted_by: game.eula.then_some(owner),
            eula_accepted_at: game.eula.then(|| at.clone()),
            max_players: Some(i64::from(plan.max_players)),
            memory_min_mb: Some(1024),
            memory_max_mb: Some(4096),
            delete_requested_at: None,
            delete_backups: false,
            delete_command_id: None,
            version: 1,
            created_at: at.clone(),
            updated_at: at,
        };
        let (repo, profiles, grants) = (
            SqlGameServerRepo::new(self.db.clone()),
            SqlProfileRepo::new(self.db.clone()),
            SqlGrantRepo::new(self.db.clone()),
        );
        let (key, holder) = (server_key(&id), self.people.id(plan.owner).to_owned());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    profiles.create_in(tx, &profile).await?;
                    repo.create_in(tx, &row).await?;
                    grant_owner_in(tx, &grants, &key, &holder).await
                })
            })
            .await
            .with_context(|| format!("cannot store the server {}", plan.name))?;
        if game.eula {
            self.set_password(&id, SecretColumn::RconPassword).await?;
        } else {
            self.set_password(&id, SecretColumn::Password).await?;
            self.set_password(&id, SecretColumn::AdminPassword).await?;
        }
        Ok(DemoServer {
            id,
            host_id: host.id.clone(),
            game_id: game.id.clone(),
            name: plan.name,
            state: plan.state,
            build: game.build,
            size_gib: if game.eula { 3 } else { 9 },
            players: plan.players,
            max_players: plan.max_players,
            minecraft: game.eula,
            cpu: plan.cpu,
        })
    }

    /// Store a generated password nobody gets to see; skipped without a key.
    async fn set_password(&self, server_id: &str, column: SecretColumn) -> anyhow::Result<()> {
        let Some(secrets) = self.secrets else {
            return Ok(());
        };
        let value = uuid::Uuid::new_v4().simple().to_string();
        let sealed = secrets
            .seal_row(
                &SecretBinding::new(SECRET_TABLE, server_id, column.column()),
                &value,
            )
            .map_err(|_| anyhow::anyhow!("cannot seal a demo password"))?;
        let (repo, secrets, id, at) = (
            SqlGameServerRepo::new(self.db.clone()),
            SecretStore::clone(secrets),
            server_id.to_owned(),
            self.clock.ago(6 * DAY),
        );
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    secrets.insert_in(tx, &sealed).await?;
                    repo.set_secret_in(tx, &id, column, Some(&sealed.id), false, &at)
                        .await
                })
            })
            .await
            .context("cannot store a demo password")
    }
}

/// What the data is stored into.
pub(super) struct Seed<'a> {
    pub db: &'a Db,
    pub clock: DemoClock,
    pub people: &'a People,
    pub hosts: &'a [HostRef],
    /// The server's secret store; without one no server passwords are set.
    pub secrets: Option<SecretStore<SqlSecretRepo>>,
    pub data_dir: &'a Path,
}

impl<'a> Seed<'a> {
    /// The history of `servers`.
    pub(super) fn history(&self, servers: &'a [DemoServer]) -> History<'a> {
        History::new(self.db, self.clock, self.people, self.hosts, servers)
    }

    /// Store everything except the accounts and the hosts, which exist already.
    pub(super) async fn run(&self) -> anyhow::Result<World> {
        let games = games::insert(self.db, self.clock, self.data_dir).await?;
        let builder = Servers {
            db: self.db,
            clock: self.clock,
            people: self.people,
            hosts: self.hosts,
            games: &games,
            secrets: self.secrets.as_ref(),
        };
        let mut servers = Vec::new();
        for plan in &SERVERS {
            servers.push(builder.insert(plan).await?);
        }
        let favorites = SqlFavoriteRepo::new(self.db.clone());
        for (user, name) in FAVORITES {
            let server = servers
                .iter()
                .find(|s| s.name == name)
                .context("a favorite is missing")?;
            favorites
                .add(self.people.id(user), &server.id, &self.clock.ago(3 * DAY))
                .await
                .context("cannot store a favorite")?;
        }
        for (user, name, level) in SHARED {
            let server = servers
                .iter()
                .find(|s| s.name == name)
                .context("a shared server is missing")?;
            let grant = GrantRow {
                permission: level.stored(),
                owner: false,
                ..owner_row(
                    &server_key(&server.id),
                    self.people.id(user),
                    self.people.admin(),
                )
            };
            let grants = SqlGrantRepo::new(self.db.clone());
            self.db
                .tx(move |tx| Box::pin(async move { grants.create_in(tx, &grant).await }))
                .await
                .context("cannot share a demo server")?;
        }
        self.history(&servers).insert().await?;
        Ok(World {
            clock: self.clock,
            servers,
        })
    }
}
