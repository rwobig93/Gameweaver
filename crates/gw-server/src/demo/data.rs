//! The rows of the demo: games with versions and files, profiles, servers, backups, activity,
//! notifications, audit entries and metric history.

use anyhow::Context;
use gw_db::repo::audit::{AuditRepo, AuditRow, SqlAuditRepo};
use gw_db::repo::backups::{BackupRepo, BackupRow, SqlBackupRepo};
use gw_db::repo::commands::{CommandRepo, CommandRow, SqlCommandRepo};
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, GameVersionRow, SqlGameRepo};
use gw_db::repo::host_metrics::{HostMetricsRepo, HostMetricsRow, SqlHostMetricsRepo};
use gw_db::repo::notifications::{NotificationRepo, NotificationRow, SqlNotificationRepo};
use gw_db::repo::profiles::{KIND_DEFAULT, ORIGIN_NATIVE, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::repo::server_metrics::{ServerMetricsRepo, ServerMetricsRow, SqlServerMetricsRepo};
use gw_db::{Db, new_id};
use gw_protocol::command::CommandKind;
use gw_protocol::event::ServerRunState;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::woven::EnrolledHost;
use crate::auth::{now, timestamp};
use crate::catalogue::builtin::Builtins;
use crate::catalogue::profiles::ProfileRules;

const MINUTES_OF_HISTORY: i64 = 6 * 60;
const PROFILE_LIMIT_BYTES: i64 = 1024 * 1024;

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
}

/// What the fake hosts need to know about the seeded data.
pub(super) struct World {
    servers: Vec<DemoServer>,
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
    minecraft: bool,
    state: ServerRunState,
    port: i64,
    players: Option<u32>,
    max_players: u32,
}

const SERVERS: [ServerPlan; 6] = [
    ServerPlan {
        name: "Survival World",
        host: 0,
        minecraft: true,
        state: ServerRunState::Running,
        port: 25565,
        players: Some(4),
        max_players: 20,
    },
    ServerPlan {
        name: "Creative Build",
        host: 0,
        minecraft: true,
        state: ServerRunState::Stopped,
        port: 25566,
        players: None,
        max_players: 10,
    },
    ServerPlan {
        name: "Stone Keep",
        host: 1,
        minecraft: false,
        state: ServerRunState::Running,
        port: 27015,
        players: Some(7),
        max_players: 16,
    },
    ServerPlan {
        name: "Stone Keep Test",
        host: 1,
        minecraft: false,
        state: ServerRunState::Crashed,
        port: 27025,
        players: None,
        max_players: 8,
    },
    ServerPlan {
        name: "Modded Pack",
        host: 2,
        minecraft: true,
        state: ServerRunState::Updating,
        port: 25575,
        players: None,
        max_players: 12,
    },
    ServerPlan {
        name: "Hardcore Weekend",
        host: 2,
        minecraft: true,
        state: ServerRunState::Running,
        port: 25585,
        players: Some(2),
        max_players: 8,
    },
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

fn ago(minutes: i64) -> String {
    timestamp(now() - Duration::minutes(minutes))
}

struct GameIds {
    minecraft: String,
    steam: String,
}

struct GameSeed<'a> {
    name: &'a str,
    slug: &'a str,
    description: &'a str,
    steam: Option<(i64, i64)>,
    latest: &'a str,
    developers: &'a str,
    genres: &'a str,
    versions: &'a [(&'a str, &'a str)],
}

async fn insert_game(
    db: &Db,
    seed: &GameSeed<'_>,
    definition: &serde_json::Value,
) -> anyhow::Result<String> {
    let id = new_id();
    let at = ago(60 * 24 * 9);
    let checked = ProfileRules::with_limit(PROFILE_LIMIT_BYTES)
        .check_default(definition)
        .map_err(|e| anyhow::anyhow!("the demo profile is invalid: {e:?}"))?;
    let game = GameRow {
        id: id.clone(),
        name: seed.name.to_owned(),
        slug: seed.slug.to_owned(),
        description: seed.description.to_owned(),
        source_kind: if seed.steam.is_some() {
            "steam"
        } else {
            "manual"
        }
        .to_owned(),
        steam_app_id: seed.steam.map(|s| s.0),
        steam_server_app_id: seed.steam.map(|s| s.1),
        supports_windows: true,
        supports_linux: true,
        latest_version: seed.latest.to_owned(),
        latest_version_checked_at: Some(ago(25)),
        default_profile_id: None,
        cover_image_url: String::new(),
        header_image_url: String::new(),
        store_url: String::new(),
        created_at: at.clone(),
        updated_at: at.clone(),
        developers: serde_json::to_string(&[seed.developers])?,
        publishers: serde_json::to_string(&[seed.developers])?,
        genres: serde_json::to_string(&[seed.genres])?,
    };
    let profile = ProfileRow {
        id: new_id(),
        game_id: id.clone(),
        kind: KIND_DEFAULT.to_owned(),
        name: format!("{} default", seed.name),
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
    let versions: Vec<GameVersionRow> = seed
        .versions
        .iter()
        .zip(0_i64..)
        .map(|((version, notes), index)| GameVersionRow {
            id: new_id(),
            game_id: id.clone(),
            version: (*version).to_owned(),
            build_id: String::new(),
            detected_at: ago(60 * 24 * (8 - 3 * index)),
            source: if seed.steam.is_some() {
                "steam"
            } else {
                "manual"
            }
            .to_owned(),
            notes: (*notes).to_owned(),
            is_current: *version == seed.latest,
        })
        .collect();
    let files: Vec<GameFileRow> = if seed.steam.is_some() {
        Vec::new()
    } else {
        seed.versions
            .iter()
            .map(|(version, notes)| {
                let file = new_id();
                GameFileRow {
                    id: file.clone(),
                    game_id: id.clone(),
                    version: (*version).to_owned(),
                    filename: format!("server-{version}.jar"),
                    format: "binary".into(),
                    size: 52_428_800,
                    sha256: "5a".repeat(32),
                    storage_path: format!("files/{id}/{file}"),
                    uploaded_by: None,
                    created_at: ago(60 * 24 * 7),
                    is_current: *version == seed.latest,
                    notes: (*notes).to_owned(),
                }
            })
            .collect()
    };
    let (games, profiles, game_files) = (
        SqlGameRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
        SqlGameFileRepo::new(db.clone()),
    );
    db.tx(move |tx| {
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
    .with_context(|| format!("cannot store the game {}", seed.name))?;
    Ok(id)
}

async fn insert_games(db: &Db) -> anyhow::Result<GameIds> {
    let builtins = Builtins::load().context("cannot load the built-in games")?;
    let minecraft = builtins
        .get("minecraft-java")
        .context("the Minecraft definition is missing")?;
    let definition = minecraft.definition();
    let info = minecraft.info();
    let minecraft_id = insert_game(
        db,
        &GameSeed {
            name: &info.name,
            slug: &info.slug,
            description: &info.description,
            steam: None,
            latest: "1.21.4",
            developers: "Mojang Studios",
            genres: "Sandbox",
            versions: &[
                ("1.20.6", "Previous release"),
                ("1.21.1", "Maintenance release"),
                ("1.21.4", "Current release"),
            ],
        },
        definition,
    )
    .await?;
    let steam_id = insert_game(
        db,
        &GameSeed {
            name: "Stonehaven",
            slug: "stonehaven",
            description: "A cooperative building and survival game with a dedicated server from Steam.",
            steam: Some((999_001, 999_002)),
            latest: "build 15432",
            developers: "Example Studio",
            genres: "Survival",
            versions: &[("build 15100", "Previous build"), ("build 15432", "Current build")],
        },
        definition,
    )
    .await?;
    insert_game(
        db,
        &GameSeed {
            name: "Dustline Arena",
            slug: "dustline-arena",
            description: "A small arena shooter with a self-hosted server archive.",
            steam: None,
            latest: "0.9.2",
            developers: "Example Studio",
            genres: "Shooter",
            versions: &[("0.9.1", "Previous release"), ("0.9.2", "Current release")],
        },
        definition,
    )
    .await?;
    Ok(GameIds {
        minecraft: minecraft_id,
        steam: steam_id,
    })
}

async fn insert_servers(
    db: &Db,
    admin_id: &str,
    hosts: &[EnrolledHost],
    games: &GameIds,
) -> anyhow::Result<Vec<DemoServer>> {
    let (servers_repo, profiles) = (
        SqlGameServerRepo::new(db.clone()),
        SqlProfileRepo::new(db.clone()),
    );
    let at = ago(60 * 24 * 6);
    let mut made = Vec::new();
    for plan in &SERVERS {
        let host = hosts
            .iter()
            .find(|h| h.index == plan.host)
            .context("a demo host is missing")?;
        let game_id = if plan.minecraft {
            &games.minecraft
        } else {
            &games.steam
        };
        let build = if plan.minecraft {
            "1.21.4"
        } else {
            "build 15432"
        };
        let running = plan.state == ServerRunState::Running;
        let id = new_id();
        let override_id = new_id();
        let overlay = ProfileRow {
            id: override_id.clone(),
            game_id: game_id.clone(),
            kind: "server".to_owned(),
            name: format!("{} overrides", plan.name),
            owner_id: Some(admin_id.to_owned()),
            allow_auto_delete: false,
            origin: ORIGIN_NATIVE.to_owned(),
            review_required: false,
            definition_json: r#"{"schema_version":1}"#.to_owned(),
            schema_version: 1,
            version: 1,
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let row = GameServerRow {
            id: id.clone(),
            name: plan.name.to_owned(),
            owner_id: Some(admin_id.to_owned()),
            host_id: host.id.clone(),
            game_id: game_id.clone(),
            override_profile_id: override_id,
            shared_profile_id: None,
            desired_state: if running { "running" } else { "stopped" }.to_owned(),
            actual_state: state_text(plan.state).to_owned(),
            state_reason: (plan.state == ServerRunState::Crashed)
                .then(|| "the process exited unexpectedly".to_owned()),
            state_changed_at: Some(ago(95)),
            build_version: build.to_owned(),
            config_hash: String::new(),
            config_revision: 1,
            game_port: Some(plan.port),
            peer_port: None,
            query_port: Some(plan.port + 1),
            rcon_port: None,
            password_secret_id: None,
            admin_password_secret_id: None,
            rcon_password_secret_id: None,
            is_private: false,
            eula_accepted_by: plan.minecraft.then(|| admin_id.to_owned()),
            eula_accepted_at: plan.minecraft.then(|| at.clone()),
            max_players: Some(i64::from(plan.max_players)),
            memory_min_mb: Some(1024),
            memory_max_mb: Some(4096),
            delete_requested_at: None,
            delete_backups: false,
            delete_command_id: None,
            version: 1,
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let (repo, profile_repo) = (servers_repo.clone(), profiles.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                profile_repo.create_in(tx, &overlay).await?;
                repo.create_in(tx, &row).await
            })
        })
        .await
        .with_context(|| format!("cannot store the server {}", plan.name))?;
        made.push(DemoServer {
            id,
            host_id: host.id.clone(),
            game_id: game_id.clone(),
            name: plan.name,
            state: plan.state,
            build,
            size_gib: if plan.minecraft { 3 } else { 14 },
            players: plan.players,
            max_players: plan.max_players,
        });
    }
    Ok(made)
}

async fn insert_backups(db: &Db, admin_id: &str, server: &DemoServer) -> anyhow::Result<()> {
    let repo = SqlBackupRepo::new(db.clone());
    let kinds = [
        ("manual", 40_i64, "Before the weekend event"),
        ("scheduled", 600, ""),
        ("pre_update", 60 * 30, "Taken before updating to 1.21.4"),
    ];
    for (kind, minutes, note) in kinds {
        let id = new_id();
        let at = ago(minutes);
        let row = BackupRow {
            id: id.clone(),
            server_id: Some(server.id.clone()),
            source_server_id: server.id.clone(),
            owner_id: Some(admin_id.to_owned()),
            server_name_snapshot: server.name.to_owned(),
            host_id: server.host_id.clone(),
            game_id: server.game_id.clone(),
            kind: kind.to_owned(),
            status: "ready".to_owned(),
            size: 188_743_680,
            sha256: "c3".repeat(32),
            path_on_woven: format!("{}/{id}.tar.gz", server.id),
            include_json: r#"["world","server.properties"]"#.to_owned(),
            files: 412,
            skipped_json: "[]".to_owned(),
            skipped_total: 0,
            note: note.to_owned(),
            error: None,
            command_id: None,
            created_at: at.clone(),
            updated_at: at,
        };
        let repo = repo.clone();
        db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
            .await
            .context("cannot store a backup")?;
    }
    Ok(())
}

async fn insert_activity(db: &Db, admin_id: &str, servers: &[DemoServer]) -> anyhow::Result<()> {
    let repo = SqlCommandRepo::new(db.clone());
    for (index, server) in servers.iter().enumerate() {
        let server_id = Uuid::parse_str(&server.id)?;
        let (kind, name, state, error) = match index {
            3 => (
                CommandKind::ServerStart { server_id },
                "server_start",
                "failed",
                Some("start_failed"),
            ),
            1 => (
                CommandKind::ServerStop {
                    server_id,
                    graceful_timeout_secs: 30,
                },
                "server_stop",
                "succeeded",
                None,
            ),
            _ => (
                CommandKind::ServerStart { server_id },
                "server_start",
                "succeeded",
                None,
            ),
        };
        let at = ago(30 + i64::try_from(index)? * 90);
        let finished = timestamp(now() - Duration::minutes(29 + i64::try_from(index)? * 90));
        let row = CommandRow {
            id: new_id(),
            host_id: server.host_id.clone(),
            server_id: Some(server.id.clone()),
            kind: name.to_owned(),
            mutating: true,
            payload_json: serde_json::to_string(&kind)?,
            actor_id: Some(admin_id.to_owned()),
            target_id: None,
            state: state.to_owned(),
            attempt: 1,
            max_attempts: 1,
            lease_until: None,
            expires_at: None,
            expect_version: None,
            phase: None,
            percent: None,
            message: error.map(|_| "the process exited during start".to_owned()),
            error_code: error.map(str::to_owned),
            result_json: None,
            completed_after_expiry: false,
            created_at: at.clone(),
            started_at: Some(at.clone()),
            finished_at: Some(finished.clone()),
            updated_at: finished,
        };
        let repo = repo.clone();
        db.tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
            .await
            .context("cannot store an activity")?;
    }
    Ok(())
}

async fn insert_notifications(
    db: &Db,
    admin_id: &str,
    servers: &[DemoServer],
) -> anyhow::Result<()> {
    let repo = SqlNotificationRepo::new(db.clone());
    let crashed = servers
        .iter()
        .find(|s| s.state == ServerRunState::Crashed)
        .context("no crashed demo server")?;
    let items = [
        (
            "error",
            "Server crashed",
            "Stone Keep Test exited unexpectedly",
            Some(format!("/servers/{}", crashed.id)),
            12_i64,
            false,
        ),
        (
            "warning",
            "Update available",
            "A newer Minecraft Java Edition release is available",
            Some("/games".to_owned()),
            120,
            false,
        ),
        (
            "success",
            "Backup finished",
            "Survival World was backed up",
            None,
            40,
            true,
        ),
        (
            "info",
            "Host enrolled",
            "Garage Box joined as a new host",
            Some("/hosts".to_owned()),
            60 * 24 * 6,
            true,
        ),
    ];
    for (level, title, body, link, minutes, read) in items {
        let at = ago(minutes);
        let row = NotificationRow {
            id: new_id(),
            user_id: admin_id.to_owned(),
            level: level.to_owned(),
            title: title.to_owned(),
            body: body.to_owned(),
            link,
            created_at: at.clone(),
            read_at: read.then_some(at),
        };
        repo.insert(&row)
            .await
            .context("cannot store a notification")?;
    }
    Ok(())
}

async fn insert_audit(db: &Db, admin_id: &str, servers: &[DemoServer]) -> anyhow::Result<()> {
    let repo = SqlAuditRepo::new(db.clone());
    let actions = [
        ("auth.login", "user", "signed in"),
        ("game.create", "game", "added a game"),
        ("server.create", "server", "created a server"),
        ("server.start", "server", "started a server"),
        ("host.enroll", "host", "enrolled a host"),
        ("backup.create", "backup", "created a backup"),
    ];
    let mut rows = Vec::new();
    for (index, (action, target, summary)) in actions.iter().enumerate() {
        let target_id = servers.get(index).map(|s| s.id.clone());
        rows.push(AuditRow {
            id: new_id(),
            at: ago(20 + i64::try_from(index)? * 45),
            actor_type: "user".to_owned(),
            actor_id: Some(admin_id.to_owned()),
            actor_display: "demo-admin".to_owned(),
            action: (*action).to_owned(),
            target_type: Some((*target).to_owned()),
            target_id,
            outcome: "success".to_owned(),
            ip: Some("192.0.2.50".to_owned()),
            request_id: None,
            summary: (*summary).to_owned(),
            changes: None,
        });
    }
    repo.insert_batch(&rows)
        .await
        .context("cannot store audit entries")?;
    Ok(())
}

fn start_of_minute() -> OffsetDateTime {
    let at = now();
    at.replace_second(0)
        .and_then(|t| t.replace_nanosecond(0))
        .unwrap_or(at)
}

#[allow(clippy::cast_precision_loss)]
fn wave(minute: i64, period: f64, scale: f64, offset: f64) -> f64 {
    ((minute as f64 / period).sin() * 0.5 + 0.5) * scale + offset
}

/// A whole number of `unit`s following the same wave.
#[allow(clippy::cast_possible_truncation)]
fn counted(minute: i64, period: f64, scale: f64, unit: f64) -> i64 {
    (wave(minute, period, scale, 0.0) * unit) as i64
}

async fn insert_history(
    db: &Db,
    hosts: &[EnrolledHost],
    servers: &[DemoServer],
) -> anyhow::Result<()> {
    let end = start_of_minute();
    let host_repo = SqlHostMetricsRepo::new(db.clone());
    for (number, host) in (0_i64..).zip(hosts) {
        let rows: Vec<HostMetricsRow> = (1..=MINUTES_OF_HISTORY)
            .map(|back| {
                let minute = MINUTES_OF_HISTORY - back;
                HostMetricsRow {
                    host_id: host.id.clone(),
                    minute: timestamp(end - Duration::minutes(back)),
                    cpu_avg: wave(minute + number * 17, 23.0, 30.0, 12.0),
                    ram_avg: 12_000_000_000 + counted(minute, 41.0, 4.0, 1e9),
                    rx_avg: 150_000 + counted(minute + 5, 9.0, 120.0, 1000.0),
                    tx_avg: 300_000 + counted(minute + 9, 11.0, 240.0, 1000.0),
                }
            })
            .collect();
        host_repo
            .upsert(&rows)
            .await
            .context("cannot store host history")?;
    }
    let server_repo = SqlServerMetricsRepo::new(db.clone());
    for (number, server) in (0_i64..).zip(servers) {
        if server.state != ServerRunState::Running {
            continue;
        }
        let rows: Vec<ServerMetricsRow> = (1..=MINUTES_OF_HISTORY)
            .map(|back| {
                let minute = MINUTES_OF_HISTORY - back;
                ServerMetricsRow {
                    server_id: server.id.clone(),
                    minute: timestamp(end - Duration::minutes(back)),
                    cpu_avg: wave(minute + number * 11, 19.0, 55.0, 8.0),
                    ram_avg: 2_000_000_000 + counted(minute, 37.0, 900.0, 1e6),
                    players_avg: Some(wave(minute + number * 7, 27.0, 6.0, 0.0).floor()),
                    rx_avg: None,
                    tx_avg: None,
                }
            })
            .collect();
        server_repo
            .upsert(&rows)
            .await
            .context("cannot store server history")?;
    }
    Ok(())
}

/// Store everything except the hosts, which enrollment created.
pub(super) async fn seed(db: &Db, admin_id: &str, hosts: &[EnrolledHost]) -> anyhow::Result<World> {
    let games = insert_games(db).await?;
    let servers = insert_servers(db, admin_id, hosts, &games).await?;
    let survival = servers.first().context("no demo server")?;
    insert_backups(db, admin_id, survival).await?;
    insert_activity(db, admin_id, &servers).await?;
    insert_notifications(db, admin_id, &servers).await?;
    insert_audit(db, admin_id, &servers).await?;
    insert_history(db, hosts, &servers).await?;
    Ok(World { servers })
}
