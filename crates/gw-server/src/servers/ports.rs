//! Port management: the per-host ranges are the single source of truth for the ports of game
//! servers.
//!
//! - Allocation. A server gets the lowest free ports of its host's ranges when it is created
//!   ([`PortAllocator`], a create effect) or when its ports change ([`ServerService::change_ports`]).
//!   The `port_allocations` table holds one row per port and transport (a spec that needs TCP
//!   and UDP on one number stores two rows), and its primary key is what rejects every
//!   conflict, so concurrent creates never receive the same port.
//! - Validation. A manual port must lie inside the host's ranges, at or above [`MIN_PORT`] (no
//!   privileged ports: game servers run without privileges) and free on the host.
//! - Reachability. [`ServerService::reachability`] asks Woven which of the server's ports are
//!   in use on the host, optionally probes the host's public addresses from the panel, and
//!   lists the firewall commands that open the ports. It never changes a firewall and only
//!   targets addresses the host reported for itself.
//!
//! A host without port ranges allocates nothing: servers created there have no ports until
//! ranges are set and the ports are assigned.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use gw_db::repo::game_servers::{DESIRED_RUNNING, GameServerRepo, GameServerRow, Ports};
use gw_db::repo::hosts::{HostTelemetryRepo, HostTelemetryRow, SqlHostRepo};
use gw_db::repo::port_allocations::{PortAllocation, PortAllocationRepo, SqlPortAllocationRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_db::{Db, DbError, Tx};
use gw_gamedef::{
    Definition, PortProtocol, PortRole, PortSpec, ProfileOverlay, QueryProtocol, QuerySpec,
};
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use gw_protocol::launch::{PortState, PortTransport};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::create::{CreateContext, CreateEffect, HookError, HookFuture, ORDER_PORT_ALLOCATION};
use super::events;
use super::host_profile::woven_too_old;
use super::service::{NO_DEFAULT_PROFILE, PatchOutcome, ServerService, scope_of};
use crate::audit::AuditEvent;
use crate::auth::{now, timestamp};
use crate::catalog::profiles::ProfileLayers;
use crate::error::ApiError;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Verb};
use crate::settings::{SettingDef, SettingsRegistry};
use crate::woven::commands::{CommandActor, NewCommand};

pub mod preview;

/// The lowest port a server may use: below it ports are privileged and game servers run
/// without privileges.
pub const MIN_PORT: u16 = 1024;
/// Setting: probe the host's public addresses from the panel in a reachability test.
pub const PROBE_SETTING: &str = "ports.reachability_probe";
/// Attempts at an allocation that loses races for its ports.
const MAX_ATTEMPTS: usize = 8;
/// How long a reachability test waits for the host's answer.
const LOCAL_CHECK_WAIT: Duration = Duration::from_secs(10);
/// How long one panel probe waits for an answer.
const PROBE_WAIT: Duration = Duration::from_secs(3);
/// Time between two panel probes for one server.
const PROBE_COOLDOWN: Duration = Duration::from_secs(10);
/// Most public addresses of a host the panel probes.
const MAX_PROBE_ADDRESSES: usize = 2;

/// Register the settings of port management.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(SettingDef::boolean(
        PROBE_SETTING,
        false,
        "Let a reachability test probe the host's public addresses and the server's ports from the panel",
    ));
}

/// Transport of an allocated port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Transport {
    /// TCP.
    Tcp,
    /// UDP.
    Udp,
}

impl Transport {
    /// The stored and shown name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "tcp" => Some(Self::Tcp),
            "udp" => Some(Self::Udp),
            _ => None,
        }
    }

    const fn wire(self) -> PortTransport {
        match self {
            Self::Tcp => PortTransport::Tcp,
            Self::Udp => PortTransport::Udp,
        }
    }
}

/// The transports a protocol covers; `both` is two rows.
pub const fn transports(protocol: PortProtocol) -> &'static [Transport] {
    match protocol {
        PortProtocol::Tcp => &[Transport::Tcp],
        PortProtocol::Udp => &[Transport::Udp],
        PortProtocol::Both => &[Transport::Tcp, Transport::Udp],
    }
}

/// The stored and shown name of a role.
pub const fn role_name(role: PortRole) -> &'static str {
    match role {
        PortRole::Game => "game",
        PortRole::Peer => "peer",
        PortRole::Query => "query",
        PortRole::Rcon => "rcon",
    }
}

/// A refusal of a port request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortError {
    /// No free ports are left in the ranges.
    Exhausted,
    /// The request breaks a rule; the code is the stable API code.
    Invalid {
        /// Stable code.
        code: &'static str,
        /// What is wrong.
        message: String,
    },
    /// The port is held by another server.
    InUse {
        /// The port.
        port: u16,
        /// Its transport.
        transport: Transport,
    },
}

fn invalid(code: &'static str, message: impl Into<String>) -> PortError {
    PortError::Invalid {
        code,
        message: message.into(),
    }
}

impl From<PortError> for ApiError {
    fn from(error: PortError) -> Self {
        match error {
            PortError::Exhausted => ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: "ports_exhausted",
                message: "no free ports are left in the host's port ranges".into(),
            },
            PortError::Invalid { code, message } => ApiError::Coded {
                status: StatusCode::BAD_REQUEST,
                code,
                message,
            },
            PortError::InUse { port, transport } => ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: "port_in_use",
                message: format!(
                    "port {port}/{} is allocated to another server on this host",
                    transport.as_str()
                ),
            },
        }
    }
}

/// Allowed ports of a host: sorted, merged, never below [`MIN_PORT`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PortRanges(Vec<(u16, u16)>);

impl PortRanges {
    /// Parse the `port_ranges` column (`27015-27050,7777`). Ranges below [`MIN_PORT`] are cut
    /// to it.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        if text.is_empty() {
            return Ok(Self::default());
        }
        let number = |s: &str| s.parse::<u16>().map_err(|_| format!("`{s}` is not a port"));
        let mut parts = Vec::new();
        for part in text.split(',') {
            let (low, high) = part.split_once('-').unwrap_or((part, part));
            let (low, high) = (number(low)?, number(high)?);
            if low > high {
                return Err(format!("`{part}` is an empty range"));
            }
            if high >= MIN_PORT {
                parts.push((low.max(MIN_PORT), high));
            }
        }
        parts.sort_unstable();
        let mut merged: Vec<(u16, u16)> = Vec::new();
        for (low, high) in parts {
            match merged.last_mut() {
                Some(last) if u32::from(low) <= u32::from(last.1) + 1 => {
                    last.1 = last.1.max(high);
                }
                _ => merged.push((low, high)),
            }
        }
        Ok(Self(merged))
    }

    /// No port is allowed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `port` is allowed.
    pub fn contains(&self, port: u16) -> bool {
        self.0
            .iter()
            .any(|(low, high)| (*low..=*high).contains(&port))
    }

    fn ports(&self) -> impl Iterator<Item = u16> + '_ {
        self.0.iter().flat_map(|(low, high)| *low..=*high)
    }
}

/// One role of a game's port spec, placed relative to the root of its group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Member {
    role: PortRole,
    protocol: PortProtocol,
    /// The role this one is fixed to and the distance from it, as the definition says.
    base: Option<(PortRole, u16)>,
}

/// The ports a game needs: its roles, their protocols and which are fixed relative to
/// another (query = game + 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    members: Vec<Member>,
    query: Option<QuerySpec>,
}

impl Layout {
    /// The layout of `definition`, or `None` when the game needs no ports.
    pub fn of(definition: &Definition) -> Result<Option<Self>, PortError> {
        let spec: &PortSpec = &definition.ports;
        if spec.ports.is_empty() {
            return Ok(None);
        }
        let layout = Self {
            members: spec
                .ports
                .iter()
                .map(|p| Member {
                    role: p.role,
                    protocol: p.protocol,
                    base: p.offset_from.map(|o| (o.role, o.offset)),
                })
                .collect(),
            query: definition
                .query
                .filter(|q| q.protocol != QueryProtocol::None),
        };
        // Offsets must lead to a root in a few steps.
        for member in &layout.members {
            layout.root_of(member.role)?;
        }
        Ok(Some(layout))
    }

    fn member(&self, role: PortRole) -> Option<&Member> {
        self.members.iter().find(|m| m.role == role)
    }

    /// The root of `role`'s group and its distance from it.
    fn root_of(&self, role: PortRole) -> Result<(PortRole, u32), PortError> {
        let (mut current, mut distance) = (role, 0_u32);
        for _ in 0..=self.members.len() {
            let member = self.member(current).ok_or_else(|| {
                invalid("invalid_port_spec", "a port is fixed to an undeclared role")
            })?;
            match member.base {
                None => return Ok((current, distance)),
                Some((base, offset)) => {
                    distance += u32::from(offset);
                    current = base;
                }
            }
        }
        Err(invalid(
            "invalid_port_spec",
            "ports are fixed to each other in a loop",
        ))
    }

    /// Roles grouped by root, root first.
    fn groups(&self) -> Result<Vec<Vec<(PortRole, u32)>>, PortError> {
        let mut groups: Vec<Vec<(PortRole, u32)>> = Vec::new();
        for member in &self.members {
            let (root, distance) = self.root_of(member.role)?;
            match groups.iter_mut().find(|g| g[0].0 == root) {
                Some(group) => group.push((member.role, distance)),
                None => groups.push(vec![(member.role, distance)]),
            }
        }
        for group in &mut groups {
            group.sort_by_key(|(_, distance)| *distance);
        }
        Ok(groups)
    }

    fn protocol(&self, role: PortRole) -> PortProtocol {
        self.member(role).map_or(PortProtocol::Udp, |m| m.protocol)
    }

    /// The rows of an assignment: one per role and transport.
    fn rows(
        &self,
        host_id: &str,
        server_id: &str,
        assigned: &BTreeMap<PortRole, u16>,
    ) -> Vec<PortAllocation> {
        assigned
            .iter()
            .flat_map(|(role, port)| {
                transports(self.protocol(*role))
                    .iter()
                    .map(move |transport| PortAllocation {
                        host_id: host_id.to_owned(),
                        port: i64::from(*port),
                        protocol: transport.as_str().to_owned(),
                        server_id: server_id.to_owned(),
                        role: role_name(*role).to_owned(),
                    })
            })
            .collect()
    }
}

/// `(port, transport)` pairs held on a host.
type Taken = HashSet<(u16, Transport)>;

fn taken_of(rows: &[PortAllocation], except_server: Option<&str>) -> Taken {
    rows.iter()
        .filter(|r| except_server != Some(r.server_id.as_str()))
        .filter_map(|r| Some((u16::try_from(r.port).ok()?, Transport::parse(&r.protocol)?)))
        .collect()
}

/// Whether every transport of `role` at `port` is free.
fn free(layout: &Layout, taken: &Taken, role: PortRole, port: u16) -> bool {
    transports(layout.protocol(role))
        .iter()
        .all(|t| !taken.contains(&(port, *t)))
}

/// The lowest free ports of `ranges` for every role of `layout`. Roles fixed to another keep
/// their distance, so a group (game, query = game + 1) moves as one.
pub fn allocate(
    layout: &Layout,
    ranges: &PortRanges,
    taken: &Taken,
) -> Result<BTreeMap<PortRole, u16>, PortError> {
    let mut held = taken.clone();
    let mut assigned = BTreeMap::new();
    for group in layout.groups()? {
        let fit = ranges.ports().find(|candidate| {
            group.iter().all(|(role, distance)| {
                u16::try_from(u32::from(*candidate) + distance)
                    .is_ok_and(|port| ranges.contains(port) && free(layout, &held, *role, port))
            })
        });
        let Some(base) = fit else {
            return Err(PortError::Exhausted);
        };
        for (role, distance) in group {
            let port =
                u16::try_from(u32::from(base) + distance).map_err(|_| PortError::Exhausted)?;
            for transport in transports(layout.protocol(role)) {
                held.insert((port, *transport));
            }
            assigned.insert(role, port);
        }
    }
    Ok(assigned)
}

/// The full port set after a manual change: `current` with `requested` applied, checked
/// against the layout, the ranges and `taken` (the ports other servers hold).
pub fn plan_change(
    layout: &Layout,
    ranges: &PortRanges,
    taken: &Taken,
    current: &BTreeMap<PortRole, u16>,
    requested: &BTreeMap<PortRole, u16>,
) -> Result<BTreeMap<PortRole, u16>, PortError> {
    if requested.is_empty() {
        return Err(invalid("no_ports", "send at least one port"));
    }
    for (role, port) in requested {
        if layout.member(*role).is_none() {
            return Err(invalid(
                "port_role_unknown",
                format!("the game has no {} port", role_name(*role)),
            ));
        }
        if *port < MIN_PORT {
            return Err(invalid(
                "privileged_port",
                format!(
                    "{} port {port}: ports below {MIN_PORT} are not allowed",
                    role_name(*role)
                ),
            ));
        }
        if !ranges.contains(*port) {
            return Err(invalid(
                "port_out_of_range",
                if ranges.is_empty() {
                    format!(
                        "{} port {port}: the host has no port ranges; set them on the host first",
                        role_name(*role)
                    )
                } else {
                    format!(
                        "{} port {port} is outside the host's port ranges",
                        role_name(*role)
                    )
                },
            ));
        }
    }
    let mut next = current.clone();
    next.extend(requested.iter().map(|(r, p)| (*r, *p)));
    // Roles fixed to another follow it unless the request names them, in which case they must
    // keep the distance.
    for group in layout.groups()? {
        let root = group[0].0;
        let Some(base) = next.get(&root).copied() else {
            continue;
        };
        for (role, distance) in group.iter().skip(1) {
            let want = u16::try_from(u32::from(base) + distance).map_err(|_| {
                invalid(
                    "port_out_of_range",
                    format!("the {} port would pass 65535", role_name(*role)),
                )
            })?;
            if let Some(asked) = requested.get(role)
                && *asked != want
            {
                return Err(invalid(
                    "port_offset_mismatch",
                    format!(
                        "the {} port must be {distance} above the {} port ({want})",
                        role_name(*role),
                        role_name(root)
                    ),
                ));
            }
            if !ranges.contains(want) {
                return Err(invalid(
                    "port_out_of_range",
                    format!(
                        "the {} port {want} is outside the host's port ranges",
                        role_name(*role)
                    ),
                ));
            }
            next.insert(*role, want);
        }
    }
    let mut mine = Taken::new();
    for (role, port) in &next {
        for transport in transports(layout.protocol(*role)) {
            if !mine.insert((*port, *transport)) {
                return Err(invalid(
                    "port_duplicate",
                    format!("port {port}/{} is used by two roles", transport.as_str()),
                ));
            }
            if taken.contains(&(*port, *transport)) {
                return Err(PortError::InUse {
                    port: *port,
                    transport: *transport,
                });
            }
        }
    }
    Ok(next)
}

/// The roles of `layout` a server lacks after `before` changed to it, with free ports for them.
/// Only groups with a role that `before` did not have count: what a server lacked already is
/// for its owner to assign. Ports it has never move, and a group without a fit is left as it
/// is and answered in the second list.
fn fill(
    before: Option<&Layout>,
    layout: &Layout,
    ranges: &PortRanges,
    taken: &mut Taken,
    current: &BTreeMap<PortRole, u16>,
) -> Result<(BTreeMap<PortRole, u16>, Vec<PortRole>), PortError> {
    let (mut added, mut missing) = (BTreeMap::new(), Vec::new());
    for group in layout.groups()? {
        let is_new = |role| before.is_none_or(|before| before.member(role).is_none());
        let lacking: Vec<(PortRole, u32)> = group
            .iter()
            .copied()
            .filter(|(role, _)| !current.contains_key(role))
            .collect();
        if !lacking.iter().any(|(role, _)| is_new(*role)) {
            continue;
        }
        let place = |base: u32| {
            lacking
                .iter()
                .map(|(role, distance)| {
                    let port = u16::try_from(base + distance).ok()?;
                    (ranges.contains(port) && free(layout, taken, *role, port))
                        .then_some((*role, port))
                })
                .collect::<Option<Vec<_>>>()
        };
        // A group keeps its distances, so a port the server has decides where the rest goes.
        let fixed = group.iter().find_map(|(role, distance)| {
            current
                .get(role)
                .map(|port| u32::from(*port).checked_sub(*distance))
        });
        let fit = match fixed {
            Some(base) => base.and_then(&place),
            None => ranges.ports().find_map(|port| place(u32::from(port))),
        };
        let Some(fit) = fit else {
            missing.extend(lacking.iter().map(|(role, _)| *role));
            continue;
        };
        for (role, port) in fit {
            for transport in transports(layout.protocol(role)) {
                taken.insert((port, *transport));
            }
            added.insert(role, port);
        }
    }
    Ok((added, missing))
}

/// What the ports `server` has need for the transports `layout` gives their roles, where
/// `before` gave them others: the allocations to give back, the ones to add, and the roles whose
/// port another server holds for a new transport.
fn respeak(
    before: Option<&Layout>,
    layout: &Layout,
    server: &GameServerRow,
    rows: &[PortAllocation],
    taken: &mut Taken,
    current: &BTreeMap<PortRole, u16>,
) -> (Vec<PortAllocation>, Vec<PortAllocation>, Vec<PortRole>) {
    let changed: BTreeMap<PortRole, u16> = current
        .iter()
        .filter(|(role, _)| {
            let was = before.and_then(|b| b.member(**role)).map(|m| m.protocol);
            layout
                .member(**role)
                .is_some_and(|m| Some(m.protocol) != was)
        })
        .map(|(role, port)| (*role, *port))
        .collect();
    let wanted = layout.rows(&server.host_id, &server.id, &changed);
    let held: Vec<&PortAllocation> = rows.iter().filter(|r| r.server_id == server.id).collect();
    let key = |row: &PortAllocation| {
        Some((
            u16::try_from(row.port).ok()?,
            Transport::parse(&row.protocol)?,
        ))
    };
    let released: Vec<PortAllocation> = held
        .iter()
        .filter(|row| changed.keys().any(|role| role_name(*role) == row.role))
        .filter(|row| !wanted.contains(row))
        .map(|row| (*row).clone())
        .collect();
    for at in released.iter().filter_map(key) {
        taken.remove(&at);
    }
    let (mut added, mut missing) = (Vec::new(), Vec::new());
    for row in wanted.into_iter().filter(|row| !held.contains(&row)) {
        if key(&row).is_some_and(|at| taken.insert(at)) {
            added.push(row);
        } else {
            missing.extend(changed.keys().find(|role| role_name(**role) == row.role));
        }
    }
    missing.dedup();
    (released, added, missing)
}

/// The ports a server gets because its game needs others.
#[derive(Debug, Clone)]
pub struct AddedPorts {
    server_id: String,
    ports: Ports,
    released: Vec<PortAllocation>,
    rows: Vec<PortAllocation>,
}

/// What is known about the ports of a host.
#[derive(Debug)]
struct HostPorts {
    ranges: PortRanges,
    taken: Taken,
    rows: Vec<PortAllocation>,
}

/// Finds ports for the servers of a game whose definition changes, host by host, and stores
/// them in the same transaction.
#[derive(Debug, Default)]
pub struct PortFiller {
    hosts: HashMap<String, HostPorts>,
}

impl PortFiller {
    /// Read the ranges and the allocated ports of `host_id` once.
    pub async fn read_host(&mut self, tx: &mut Tx, db: &Db, host_id: &str) -> Result<(), DbError> {
        if self.hosts.contains_key(host_id) {
            return Ok(());
        }
        let host = SqlHostRepo::new(db.clone())
            .telemetry_in(tx, host_id)
            .await?;
        // Ranges that cannot be read hold no port.
        let ranges = PortRanges::parse(&host.port_ranges).unwrap_or_default();
        let rows = SqlPortAllocationRepo::new(db.clone())
            .for_host_in(tx, host_id)
            .await?;
        let host = HostPorts {
            ranges,
            taken: taken_of(&rows, None),
            rows,
        };
        self.hosts.insert(host_id.to_owned(), host);
        Ok(())
    }

    /// The ports `server` gets when its definition changes from `before` to `after`, and the
    /// names of the roles that no port was found for: new ones, and those that need another
    /// transport on a port another server holds for it.
    pub fn fill(
        &mut self,
        server: &GameServerRow,
        before: &Definition,
        after: &Definition,
    ) -> Result<(Option<AddedPorts>, Vec<&'static str>), ApiError> {
        let Some(layout) = Layout::of(after)? else {
            return Ok((None, Vec::new()));
        };
        let Some(host) = self.hosts.get_mut(&server.host_id) else {
            return Ok((None, Vec::new()));
        };
        let old = Layout::of(before).unwrap_or_default();
        let mut current = current_ports(server);
        let (released, mut rows, mut missing) = respeak(
            old.as_ref(),
            &layout,
            server,
            &host.rows,
            &mut host.taken,
            &current,
        );
        let (added, lacking) = fill(
            old.as_ref(),
            &layout,
            &host.ranges,
            &mut host.taken,
            &current,
        )?;
        missing.extend(lacking);
        let missing = missing.into_iter().map(role_name).collect();
        rows.extend(layout.rows(&server.host_id, &server.id, &added));
        if rows.is_empty() && released.is_empty() {
            return Ok((None, missing));
        }
        current.extend(added);
        let added = AddedPorts {
            server_id: server.id.clone(),
            ports: ports_of(&current),
            released,
            rows,
        };
        Ok((Some(added), missing))
    }

    /// Store `added`. [`DbError::VersionConflict`] when another server got one of the ports.
    pub async fn store(tx: &mut Tx, db: &Db, added: &AddedPorts) -> Result<(), DbError> {
        let repo = SqlPortAllocationRepo::new(db.clone());
        for row in &added.released {
            repo.release_in(tx, row).await?;
        }
        for row in &added.rows {
            if !repo.insert_in(tx, row).await? {
                return Err(DbError::VersionConflict);
            }
        }
        repo.assign_in(tx, &added.server_id, added.ports).await
    }
}

fn ports_of(assigned: &BTreeMap<PortRole, u16>) -> Ports {
    let get = |role| assigned.get(&role).map(|p| i64::from(*p));
    Ports {
        game: get(PortRole::Game),
        peer: get(PortRole::Peer),
        query: get(PortRole::Query),
        rcon: get(PortRole::Rcon),
    }
}

fn current_ports(row: &GameServerRow) -> BTreeMap<PortRole, u16> {
    [
        (PortRole::Game, row.game_port),
        (PortRole::Peer, row.peer_port),
        (PortRole::Query, row.query_port),
        (PortRole::Rcon, row.rcon_port),
    ]
    .into_iter()
    .filter_map(|(role, port)| Some((role, u16::try_from(port?).ok()?)))
    .collect()
}

/// The new port numbers of the roles that moved.
fn ports_summary(
    server: &str,
    before: &BTreeMap<PortRole, u16>,
    after: &BTreeMap<PortRole, u16>,
) -> String {
    let moved: Vec<String> = after
        .iter()
        .filter(|(role, port)| before.get(role) != Some(port))
        .map(|(&role, port)| match before.get(&role) {
            Some(old) => format!("{} port {old} to {port}", role_name(role)),
            None => format!("{} port to {port}", role_name(role)),
        })
        .collect();
    if moved.is_empty() {
        format!("saved the ports of server {server} without changes")
    } else {
        format!(
            "changed {} of server {server}",
            crate::audit::summary::list(&moved)
        )
    }
}

fn db_error(error: DbError) -> ApiError {
    ApiError::internal(error)
}

/// The layout of a new `server`, from its game's default profile and its shared profile. Read
/// inside `tx`, so a create holding a connection needs no second one.
async fn layout_in(
    tx: &mut Tx,
    db: &Db,
    server: &GameServerRow,
) -> Result<Option<Layout>, ApiError> {
    let profiles = SqlProfileRepo::new(db.clone());
    let Some(default) = profiles
        .default_for_game_in(tx, &server.game_id)
        .await
        .map_err(db_error)?
    else {
        return Ok(None);
    };
    let shared = match &server.shared_profile_id {
        Some(id) => Some(profiles.get_in(tx, id).await.map_err(db_error)?),
        None => None,
    };
    let layers = ProfileLayers::parse(&default, shared.as_ref())
        .map_err(|_| ApiError::Conflict("the game definition cannot be read".into()))?;
    let effective = layers.effective(&ProfileOverlay::default());
    Ok(Layout::of(&effective.resolved.to_definition())?)
}

async fn ranges_of(db: &Db, host_id: &str) -> Result<PortRanges, ApiError> {
    let host = SqlHostRepo::new(db.clone())
        .telemetry(host_id)
        .await
        .map_err(db_error)?;
    ranges_from(&host, host_id)
}

/// [`ranges_of`] read inside `tx`.
async fn ranges_in(tx: &mut Tx, db: &Db, host_id: &str) -> Result<PortRanges, ApiError> {
    let host = SqlHostRepo::new(db.clone())
        .telemetry_in(tx, host_id)
        .await
        .map_err(db_error)?;
    ranges_from(&host, host_id)
}

fn ranges_from(host: &HostTelemetryRow, host_id: &str) -> Result<PortRanges, ApiError> {
    PortRanges::parse(&host.port_ranges)
        .map_err(|e| ApiError::internal(anyhow::anyhow!("the port ranges of host {host_id}: {e}")))
}

/// Allocates the ports of a new server inside the create transaction.
#[derive(Debug, Clone)]
pub struct PortAllocator {
    db: Db,
    repo: SqlPortAllocationRepo,
}

impl PortAllocator {
    /// The effect over `db`.
    pub fn new(db: Db) -> Self {
        Self {
            repo: SqlPortAllocationRepo::new(db.clone()),
            db,
        }
    }

    async fn allocate_in(&self, tx: &mut Tx, server: &GameServerRow) -> Result<(), HookError> {
        let Some(layout) = layout_in(tx, &self.db, server)
            .await
            .map_err(HookError::Reject)?
        else {
            return Ok(());
        };
        let ranges = ranges_in(tx, &self.db, &server.host_id)
            .await
            .map_err(HookError::Reject)?;
        if ranges.is_empty() {
            tracing::warn!(
                host = %server.host_id,
                server = %server.id,
                "the host has no port ranges, so the server gets no ports"
            );
            return Ok(());
        }
        for _ in 0..MAX_ATTEMPTS {
            let rows = self.repo.for_host_in(tx, &server.host_id).await?;
            let assigned = allocate(&layout, &ranges, &taken_of(&rows, None))
                .map_err(|e| HookError::Reject(e.into()))?;
            let mut won = true;
            for row in layout.rows(&server.host_id, &server.id, &assigned) {
                if !self.repo.insert_in(tx, &row).await? {
                    won = false;
                    break;
                }
            }
            if won {
                self.repo
                    .assign_in(tx, &server.id, ports_of(&assigned))
                    .await?;
                return Ok(());
            }
            // Another create took one of the ports first; start over from what it left.
            self.repo.delete_for_server_in(tx, &server.id).await?;
        }
        Err(HookError::Reject(PortError::Exhausted.into()))
    }
}

impl CreateEffect for PortAllocator {
    fn order(&self) -> u32 {
        ORDER_PORT_ALLOCATION
    }

    fn name(&self) -> &'static str {
        "port_allocation"
    }

    fn apply<'a>(
        &'a self,
        tx: &'a mut Tx,
        _ctx: &'a CreateContext,
        server: &'a GameServerRow,
    ) -> HookFuture<'a, ()> {
        Box::pin(self.allocate_in(tx, server))
    }
}

/// One allocated port of a server, with what the host and the panel found.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortReport {
    /// `game`, `peer`, `query` or `rcon`.
    pub role: String,
    /// The allocated port.
    pub port: i64,
    /// `tcp` or `udp`.
    pub transport: String,
    /// Whether something on the host holds the port; null when the host did not answer or
    /// holds a different port for the role.
    #[schema(required = true)]
    pub host_listening: Option<bool>,
    /// The port the host launches the role with; null when it holds none.
    #[schema(required = true)]
    pub host_port: Option<i64>,
    /// The host's port differs from the allocated one or is unknown.
    pub mismatch: bool,
    /// What the panel's probe found, when it ran.
    #[schema(required = true)]
    pub probe: Option<ProbeReport>,
}

/// The outcome of one panel probe.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProbeReport {
    /// `open`, `closed` or `unverified` (UDP without a query protocol cannot be confirmed).
    pub status: String,
    /// The address probed.
    pub address: String,
}

/// A command that opens ports in the host's firewall; shown, never run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FirewallRule {
    /// The tool, such as `ufw`, `firewalld` or `netsh`.
    pub tool: String,
    /// The command line; it holds only fixed words and port numbers.
    pub command: String,
}

/// The result of a reachability test.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Reachability {
    /// The server.
    pub server_id: String,
    /// Operating system of the host.
    pub host_os: String,
    /// `ok`, `host_offline` or `failed`: whether the host answered the local check.
    pub local_check: String,
    /// The panel probe: `disabled`, `no_public_address` or `done`.
    pub probe: String,
    /// The allocated ports and what was found for each.
    pub ports: Vec<PortReport>,
    /// Commands that open the ports for this host's operating system.
    pub firewall: Vec<FirewallRule>,
}

/// Commands that allow inbound traffic on `ports` for a host of `os`. Only numbers and fixed
/// words enter a command, never user text.
pub fn firewall_rules(os: &str, ports: &[(u16, Transport)]) -> Vec<FirewallRule> {
    let mut sorted: Vec<(u16, Transport)> = ports.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut rules = Vec::new();
    for (port, transport) in sorted {
        let name = transport.as_str();
        match os {
            "windows" => rules.push(FirewallRule {
                tool: "netsh".into(),
                command: format!(
                    "netsh advfirewall firewall add rule name=\"Gameweaver {port} {}\" dir=in action=allow protocol={} localport={port}",
                    name.to_uppercase(),
                    name.to_uppercase()
                ),
            }),
            "linux" => {
                rules.push(FirewallRule {
                    tool: "ufw".into(),
                    command: format!("ufw allow {port}/{name}"),
                });
                rules.push(FirewallRule {
                    tool: "firewalld".into(),
                    command: format!("firewall-cmd --permanent --add-port={port}/{name}"),
                });
            }
            _ => {}
        }
    }
    if os == "linux" && !rules.is_empty() {
        rules.push(FirewallRule {
            tool: "firewalld".into(),
            command: "firewall-cmd --reload".into(),
        });
    }
    rules
}

static LAST_PROBE: LazyLock<Mutex<std::collections::HashMap<String, Instant>>> =
    LazyLock::new(Mutex::default);

/// Refuse a second panel probe of `server_id` within [`PROBE_COOLDOWN`].
fn probe_slot(server_id: &str) -> Result<(), ApiError> {
    let mut last = LAST_PROBE.lock().unwrap_or_else(PoisonError::into_inner);
    let at = Instant::now();
    last.retain(|_, when| at.duration_since(*when) < Duration::from_secs(300));
    if let Some(when) = last.get(server_id) {
        let wait = PROBE_COOLDOWN.saturating_sub(at.duration_since(*when));
        if !wait.is_zero() {
            return Err(ApiError::RateLimited {
                retry_after_secs: Some(wait.as_secs() + 1),
            });
        }
    }
    last.insert(server_id.to_owned(), at);
    Ok(())
}

/// The globally routable addresses in a host's inventory.
fn public_addresses(inventory_json: Option<&str>) -> Vec<IpAddr> {
    let Some(inventory) = inventory_json
        .and_then(|json| serde_json::from_str::<gw_protocol::inventory::Inventory>(json).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for nic in &inventory.nics {
        for address in &nic.addresses {
            let text = address.split('/').next().unwrap_or_default();
            if let Ok(ip) = text.parse::<IpAddr>()
                && gw_common::net::ssrf::classify(ip) == gw_common::net::ssrf::AddressClass::Public
                && !out.contains(&ip)
            {
                out.push(ip);
            }
        }
    }
    out.truncate(MAX_PROBE_ADDRESSES);
    out
}

async fn probe_port(
    ip: IpAddr,
    port: u16,
    transport: Transport,
    query: Option<(QueryProtocol, u16)>,
) -> &'static str {
    let addr = SocketAddr::new(ip, port);
    match transport {
        Transport::Tcp => {
            match tokio::time::timeout(PROBE_WAIT, tokio::net::TcpStream::connect(addr)).await {
                Ok(Ok(_)) => "open",
                _ => "closed",
            }
        }
        Transport::Udp => match query {
            Some((QueryProtocol::A2s, query_port)) if query_port == port => {
                let client = gw_query::a2s::A2sClient::new(addr)
                    .map(|c| c.with_timeout(PROBE_WAIT).with_retries(0));
                match client {
                    Ok(client) => match client.info().await {
                        Ok(_) => "open",
                        Err(_) => "closed",
                    },
                    Err(_) => "unverified",
                }
            }
            _ => "unverified",
        },
    }
}

/// Nothing runs on the host and nothing is about to.
fn is_stopped(row: &GameServerRow) -> bool {
    row.desired_state != DESIRED_RUNNING
        && matches!(row.actual_state.as_str(), "stopped" | "crashed" | "failed")
}

impl ServerService {
    /// The port layout of `row`, from its effective configuration; `None` when its game needs no
    /// ports or has no default profile.
    async fn port_layout(&self, row: &GameServerRow) -> Result<Option<Layout>, ApiError> {
        match self.effective_config(row).await {
            Ok(effective) => Ok(Layout::of(&effective.resolved.to_definition())?),
            Err(ApiError::Coded { code, .. }) if code == NO_DEFAULT_PROFILE => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Move `row` to the ports in `requested` (by role; roles left out keep their port) when
    /// its version is still `expected`.
    pub async fn change_ports(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        requested: BTreeMap<PortRole, u16>,
        expected: i64,
        ip: IpAddr,
    ) -> Result<PatchOutcome, ApiError> {
        authz.authorize(Verb::ServerEdit, Some(&scope_of(row)))?;
        if row.version != expected {
            return Ok(PatchOutcome::Stale(row.clone()));
        }
        if row.delete_requested_at.is_some() {
            return Err(ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: "server_deleting",
                message: "the server is being deleted".into(),
            });
        }
        // The host would keep the old ports, which another server could get meanwhile. A start
        // that brings the whole profile brings the new ports too.
        if Self::has_files(row)
            && let Ok(state) = self.host_state(row).await
            && state.is_held()
            && state.host.host_configured
            && !(state.applies_at_start() && is_stopped(row))
        {
            if let Some(wanted) = &state.woven_wanted {
                let host = self.host(&row.host_id).await?;
                return Err(woven_too_old(&host, wanted, "the game"));
            }
            return Err(ApiError::Coded {
                status: StatusCode::CONFLICT,
                code: "profile_update_needed",
                message: if state.applies_at_start() {
                    "the server's profile changed how it starts; stop or restart the server, then \
                     change its ports"
                } else {
                    "the server's profile changed how it starts; update the server, then change \
                     its ports"
                }
                .into(),
            });
        }
        let layout = self.port_layout(row).await?.ok_or_else(|| {
            ApiError::from(invalid("port_role_unknown", "the game needs no ports"))
        })?;
        let ranges = ranges_of(&self.db, &row.host_id).await?;
        let repo = SqlPortAllocationRepo::new(self.db.clone());
        let others = taken_of(
            &repo.for_host(&row.host_id).await.map_err(db_error)?,
            Some(&row.id),
        );
        let assigned = plan_change(&layout, &ranges, &others, &current_ports(row), &requested)?;

        let at = timestamp(now());
        let mut next = row.clone();
        let ports = ports_of(&assigned);
        (
            next.game_port,
            next.peer_port,
            next.query_port,
            next.rcon_port,
        ) = (ports.game, ports.peer, ports.query, ports.rcon);
        next.updated_at.clone_from(&at);
        // An installed server gets the new ports in its configuration files at once.
        let push = if Self::has_files(&next) {
            self.pushed_config(authz, &next, None, row.config_revision + 1)
                .await
        } else {
            None
        };

        let failure: Arc<Mutex<Option<ApiError>>> = Arc::default();
        let (servers, allocations, commands, rows, queued, slot, id, expected_version) = (
            self.repo.clone(),
            repo,
            Arc::clone(self.commands()),
            layout.rows(&row.host_id, &row.id, &assigned),
            push.clone(),
            Arc::clone(&failure),
            row.id.clone(),
            row.version,
        );
        let saved = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    allocations.delete_for_server_in(tx, &id).await?;
                    for allocation in &rows {
                        if !allocations.insert_in(tx, allocation).await? {
                            let transport =
                                Transport::parse(&allocation.protocol).unwrap_or(Transport::Udp);
                            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(
                                PortError::InUse {
                                    port: u16::try_from(allocation.port).unwrap_or(0),
                                    transport,
                                }
                                .into(),
                            );
                            return Err(DbError::Conflict);
                        }
                    }
                    allocations
                        .set_ports_in(tx, &id, ports, expected_version, &at)
                        .await?;
                    servers.bump_config_revision_in(tx, &id, &at).await?;
                    if let Some(command) = &queued {
                        commands.insert_in(tx, command).await?;
                    }
                    Ok(())
                })
            })
            .await;
        match saved {
            Ok(()) => {}
            Err(DbError::VersionConflict) => {
                return Ok(PatchOutcome::Stale(self.find(&row.id).await?));
            }
            Err(DbError::Conflict) => {
                if let Some(error) = failure
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                {
                    return Err(error);
                }
                return Err(ApiError::Conflict(
                    "the ports conflict with existing data".into(),
                ));
            }
            Err(other) => return Err(db_error(other)),
        }
        if let Some(command) = &push {
            self.commands().enqueued(command);
        }
        self.desired_changed(&row.host_id).await;
        let after = self.find(&row.id).await?;
        self.push_launch_values(authz, &after).await;
        self.auth.audit(
            AuditEvent::new("server.ports", audit_actor(authz))
                .target("server", &row.id)
                .ip(ip)
                .summary(ports_summary(
                    &crate::audit::summary::label(&after.name),
                    &current_ports(row),
                    &current_ports(&after),
                )),
        );
        events::publish(&self.events, &after);
        Ok(PatchOutcome::Saved(after))
    }

    /// Test whether the ports of `row` are in use on its host and reachable, and list the
    /// firewall commands that open them.
    pub async fn reachability(
        &self,
        authz: &Authz,
        row: &GameServerRow,
    ) -> Result<Reachability, ApiError> {
        authz.authorize(Verb::ServerEdit, Some(&scope_of(row)))?;
        let host = self.host(&row.host_id).await?;
        let allocations = SqlPortAllocationRepo::new(self.db.clone())
            .for_server(&row.id)
            .await
            .map_err(db_error)?;
        let (local_check, reported) = self.local_check(authz, row).await;
        let probing = self
            .settings
            .as_deref()
            .and_then(|s| s.get::<bool>(PROBE_SETTING).ok())
            .unwrap_or(false);
        let layout = self.port_layout(row).await.ok().flatten();
        let query = layout
            .as_ref()
            .and_then(|l| l.query)
            .map(|q| (q.protocol, role_port(row, q.port_role)));
        let mut probe = "disabled";
        let mut addresses = Vec::new();
        if probing {
            probe_slot(&row.id)?;
            let telemetry = SqlHostRepo::new(self.db.clone())
                .telemetry(&row.host_id)
                .await
                .map_err(db_error)?;
            addresses = public_addresses(telemetry.inventory_json.as_deref());
            probe = if addresses.is_empty() {
                "no_public_address"
            } else {
                "done"
            };
        }

        let mut ports = Vec::new();
        for allocation in &allocations {
            let Some(transport) = Transport::parse(&allocation.protocol) else {
                continue;
            };
            let Ok(port) = u16::try_from(allocation.port) else {
                continue;
            };
            let host_side = reported.as_ref().map(|states| {
                states
                    .iter()
                    .find(|s| s.role == allocation.role && s.transport == transport.wire())
            });
            let (host_port, listening, mismatch) = match host_side {
                Some(Some(state)) => (
                    Some(i64::from(state.port)),
                    (state.port == port).then_some(state.listening),
                    state.port != port,
                ),
                Some(None) => (None, None, true),
                None => (None, None, false),
            };
            let probe_report = match addresses.first() {
                Some(address) => {
                    let query = query.map(|(p, q)| (p, q.unwrap_or(0)));
                    Some(ProbeReport {
                        status: probe_port(*address, port, transport, query).await.into(),
                        address: address.to_string(),
                    })
                }
                None => None,
            };
            ports.push(PortReport {
                role: allocation.role.clone(),
                port: allocation.port,
                transport: allocation.protocol.clone(),
                host_listening: listening,
                host_port,
                mismatch,
                probe: probe_report,
            });
        }
        let wanted: Vec<(u16, Transport)> = allocations
            .iter()
            .filter_map(|a| Some((u16::try_from(a.port).ok()?, Transport::parse(&a.protocol)?)))
            .collect();
        Ok(Reachability {
            server_id: row.id.clone(),
            host_os: host.os.clone(),
            local_check: local_check.into(),
            probe: probe.into(),
            ports,
            firewall: firewall_rules(&host.os, &wanted),
        })
    }

    /// Ask the host which ports it holds for `row` and whether they are in use.
    async fn local_check(
        &self,
        authz: &Authz,
        row: &GameServerRow,
    ) -> (&'static str, Option<Vec<PortState>>) {
        if !self.woven.hub().is_online(&row.host_id) {
            return ("host_offline", None);
        }
        let Ok(server_id) = Uuid::parse_str(&row.id) else {
            return ("failed", None);
        };
        let mut finished = self.commands().subscribe_finished();
        let command = match self
            .commands()
            .enqueue(NewCommand::new(
                row.host_id.clone(),
                CommandKind::PortStatus { server_id },
                CommandActor::of(authz),
            ))
            .await
        {
            Ok(command) => command,
            Err(error) => {
                tracing::warn!(%error, server = %row.id, "the port status is not requested");
                return ("failed", None);
            }
        };
        let wait = async {
            loop {
                match finished.recv().await {
                    Ok(done) if done.command_id == command.id => return Some(done),
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        };
        match tokio::time::timeout(LOCAL_CHECK_WAIT, wait).await {
            Ok(Some(done)) => match &done.data {
                Some(ResultData::PortStatus { ports }) => ("ok", Some(ports.clone())),
                _ => ("failed", None),
            },
            _ => ("failed", None),
        }
    }
}

fn role_port(row: &GameServerRow, role: PortRole) -> Option<u16> {
    current_ports(row).get(&role).copied()
}

#[cfg(test)]
#[allow(
    clippy::assert_is_empty,
    clippy::ignored_unit_patterns,
    clippy::needless_pass_by_value
)]
mod tests {
    use gw_gamedef::Definition;

    use super::*;

    fn layout(ports: serde_json::Value) -> Layout {
        let definition = Definition::from_json(
            &serde_json::json!({
                "schema_version": gw_gamedef::SCHEMA_VERSION,
                "ports": {"ports": ports},
            })
            .to_string(),
        )
        .expect("definition");
        Layout::of(&definition).expect("layout").expect("ports")
    }

    fn ranges(text: &str) -> PortRanges {
        PortRanges::parse(text).expect("ranges")
    }

    #[test]
    fn ranges_are_parsed_merged_and_kept_off_privileged_ports() {
        assert_eq!(
            ranges("27015-27020, 27021,7777").0,
            [(7777, 7777), (27015, 27021)]
        );
        assert_eq!(ranges("1-2000").0, [(1024, 2000)]);
        assert!(ranges("80").is_empty());
        assert!(ranges("").is_empty());
        for bad in ["a", "5-1", "1,,2", "70000"] {
            assert!(PortRanges::parse(bad).is_err(), "{bad}");
        }
        let r = ranges("27015-27016");
        assert!(r.contains(27016) && !r.contains(27017));
    }

    #[test]
    fn the_lowest_free_ports_are_taken_and_a_group_moves_together() {
        let spec = layout(serde_json::json!([
            {"role": "game", "protocol": "udp"},
            {"role": "query", "protocol": "udp", "offset_from": {"role": "game", "offset": 1}},
            {"role": "rcon", "protocol": "tcp"},
        ]));
        let r = ranges("27015-27030");
        let first = allocate(&spec, &r, &Taken::new()).expect("first");
        assert_eq!(first[&PortRole::Game], 27015);
        assert_eq!(first[&PortRole::Query], 27016);
        assert_eq!(
            first[&PortRole::Rcon],
            27015,
            "tcp is free where udp is used"
        );

        // A taken query port pushes the whole game and query group up.
        let taken: Taken = [(27016, Transport::Udp)].into();
        let second = allocate(&spec, &r, &taken).expect("second");
        assert_eq!(second[&PortRole::Game], 27017);
        assert_eq!(second[&PortRole::Query], 27018);

        assert_eq!(
            allocate(&spec, &ranges("27015"), &Taken::new()),
            Err(PortError::Exhausted)
        );
    }

    #[test]
    fn a_both_spec_conflicts_with_either_transport() {
        let spec = layout(serde_json::json!([{"role": "game", "protocol": "both"}]));
        let r = ranges("27015-27016");
        let taken: Taken = [(27015, Transport::Udp)].into();
        assert_eq!(
            allocate(&spec, &r, &taken).expect("alloc")[&PortRole::Game],
            27016
        );
        let rows = spec.rows("h", "s", &BTreeMap::from([(PortRole::Game, 27016)]));
        let kinds: Vec<_> = rows.iter().map(|r| r.protocol.as_str()).collect();
        assert_eq!(kinds, ["tcp", "udp"]);
    }

    #[test]
    fn manual_ports_are_checked_against_ranges_roles_and_other_servers() {
        let spec = layout(serde_json::json!([
            {"role": "game", "protocol": "udp"},
            {"role": "query", "protocol": "udp", "offset_from": {"role": "game", "offset": 1}},
        ]));
        let r = ranges("27015-27040");
        let current = BTreeMap::from([(PortRole::Game, 27015), (PortRole::Query, 27016)]);
        let ask = |role, port| BTreeMap::from([(role, port)]);
        let code = |result: Result<_, PortError>| match result {
            Err(PortError::Invalid { code, .. }) => code,
            Err(PortError::InUse { .. }) => "in_use",
            Err(PortError::Exhausted) => "exhausted",
            Ok(_) => "ok",
        };
        let plan = |taken: &Taken, requested| plan_change(&spec, &r, taken, &current, &requested);

        // The query port follows the game port.
        let moved = plan(&Taken::new(), ask(PortRole::Game, 27030)).expect("moved");
        assert_eq!(moved[&PortRole::Query], 27031);
        assert_eq!(
            code(plan(&Taken::new(), ask(PortRole::Game, 27039)).map(drop)),
            "ok"
        );
        assert_eq!(
            code(plan(&Taken::new(), ask(PortRole::Game, 27040)).map(drop)),
            "port_out_of_range"
        );
        assert_eq!(
            code(plan(&Taken::new(), ask(PortRole::Query, 27030)).map(drop)),
            "port_offset_mismatch"
        );
        assert_eq!(
            code(plan(&Taken::new(), ask(PortRole::Game, 80)).map(drop)),
            "privileged_port"
        );
        assert_eq!(
            code(plan(&Taken::new(), ask(PortRole::Game, 9000)).map(drop)),
            "port_out_of_range"
        );
        assert_eq!(
            code(plan(&Taken::new(), ask(PortRole::Rcon, 27030)).map(drop)),
            "port_role_unknown"
        );
        assert_eq!(
            code(plan(&Taken::new(), BTreeMap::new()).map(drop)),
            "no_ports"
        );
        let held: Taken = [(27031, Transport::Udp)].into();
        assert_eq!(
            code(plan(&held, ask(PortRole::Game, 27030)).map(drop)),
            "in_use"
        );
    }

    #[test]
    fn firewall_commands_match_the_host_system_and_hold_only_numbers() {
        let ports = [
            (27015, Transport::Udp),
            (27015, Transport::Udp),
            (27020, Transport::Tcp),
        ];
        let linux = firewall_rules("linux", &ports);
        let lines: Vec<_> = linux.iter().map(|r| r.command.as_str()).collect();
        assert_eq!(
            lines,
            [
                "ufw allow 27015/udp",
                "firewall-cmd --permanent --add-port=27015/udp",
                "ufw allow 27020/tcp",
                "firewall-cmd --permanent --add-port=27020/tcp",
                "firewall-cmd --reload",
            ]
        );
        let windows = firewall_rules("windows", &ports);
        assert_eq!(windows.len(), 2);
        assert!(windows.iter().all(|r| r.tool == "netsh"));
        assert!(
            windows[0]
                .command
                .starts_with("netsh advfirewall firewall add rule")
        );
        assert!(windows[0].command.contains("protocol=UDP localport=27015"));
        assert!(firewall_rules("plan9", &ports).is_empty());
    }

    #[test]
    fn only_public_inventory_addresses_are_probed() {
        let inventory = serde_json::json!({
            "cpu_cores": 1, "cpu_model": "x", "memory_total_bytes": 1,
            "disks": [], "servers": [],
            "nics": [
                {"name": "lo", "addresses": ["127.0.0.1/8"]},
                {"name": "eth0", "addresses": ["10.0.0.5/24", "8.8.8.8/32", "169.254.1.1/16", "fe80::1/64"]},
            ],
        })
        .to_string();
        let found = public_addresses(Some(&inventory));
        assert_eq!(found, ["8.8.8.8".parse::<IpAddr>().expect("ip")]);
        assert!(public_addresses(Some("not json")).is_empty());
        assert!(public_addresses(None).is_empty());
    }
}
