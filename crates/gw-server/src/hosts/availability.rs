//! Whether a server fits on a host now: the allotment limits and the free resources.
//!
//! The create wizard asks through [`Standing`] for every host at once; the create asks
//! through [`HostAvailability`], a [`CreateGuard`] that repeats the checks inside the create
//! transaction under a lock on the host row, so concurrent creates cannot exceed
//! `max_servers`.
//!
//! The resource check compares the latest live sample of the host with the game's
//! `requires.min_ram_mb` and `requires.min_disk_gb` plus the host's reserves. Disk is
//! measured on the roomiest reported disk because the sample does not say which disk holds
//! the servers. A host without a live sample is not refused for resources: they are unknown.

use std::collections::HashMap;
use std::sync::Arc;

use axum::http::StatusCode;
use gw_db::repo::host_allotment::{
    AllotmentRow, HostAllotmentRepo, SqlHostAllotmentRepo, UsageRow, VISIBILITY_PUBLIC,
};
use gw_db::{Db, DbError, Tx};
use gw_gamedef::Definition;

use crate::error::ApiError;
use crate::rbac::Authz;
use crate::servers::create::{
    CreateContext, CreateGuard, GuardOutcome, HookError, HookFuture, ORDER_HOST_ALLOTMENT,
};
use crate::servers::ports::preview::default_definition_in;
use crate::servers::service::ServerService;
use crate::woven::WovenState;
use crate::woven::telemetry::LiveSample;

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// Why a host cannot take another server of the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The host has as many servers as `max_servers` allows.
    ServerLimit,
    /// The caller has as many servers on the host as `max_servers_per_user` allows.
    UserLimit,
    /// Free memory minus the reserve is below what the game needs.
    NotEnoughRam,
    /// Free disk minus the reserve is below what the game needs.
    NotEnoughDisk,
    /// CPU use leaves less than the reserve free.
    NotEnoughCpu,
}

impl Reason {
    /// The stable code the wizard and the create answer with.
    pub fn code(self) -> &'static str {
        match self {
            Self::ServerLimit => "server_limit",
            Self::UserLimit => "user_limit",
            Self::NotEnoughRam => "not_enough_ram",
            Self::NotEnoughDisk => "not_enough_disk",
            Self::NotEnoughCpu => "not_enough_cpu",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::ServerLimit => "the host has reached its limit of servers",
            Self::UserLimit => "you have reached the limit of your servers on this host",
            Self::NotEnoughRam => "the host does not have enough free memory for this game",
            Self::NotEnoughDisk => "the host does not have enough free disk space for this game",
            Self::NotEnoughCpu => "the host is too busy to take another server",
        }
    }

    /// The refusal of a create: 409 with [`Reason::code`] prefixed by `host_`.
    pub fn refusal(self) -> ApiError {
        let code = match self {
            Self::ServerLimit => "host_server_limit",
            Self::UserLimit => "host_user_limit",
            Self::NotEnoughRam => "host_not_enough_ram",
            Self::NotEnoughDisk => "host_not_enough_disk",
            Self::NotEnoughCpu => "host_not_enough_cpu",
        };
        ApiError::Coded {
            status: StatusCode::CONFLICT,
            code,
            message: self.message().to_owned(),
        }
    }
}

/// What a game needs a host to have free.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Need {
    /// Memory in MB.
    pub ram_mb: u64,
    /// Disk space in GB.
    pub disk_gb: u64,
}

impl Need {
    /// The minimums of `definition`; nothing without a definition.
    pub fn of(definition: Option<&Definition>) -> Self {
        let requires = definition.and_then(|d| d.requires);
        Self {
            ram_mb: requires.and_then(|r| r.min_ram_mb).map_or(0, u64::from),
            disk_gb: requires.and_then(|r| r.min_disk_gb).map_or(0, u64::from),
        }
    }
}

/// What a host has free, from its latest live sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Free {
    /// CPU use across all cores, 0 to 100.
    pub cpu_percent: f32,
    /// Memory not in use, in MB.
    pub ram_mb: u64,
    /// Free space of the roomiest disk, in GB; `None` when no disk is reported.
    pub disk_gb: Option<u64>,
}

impl Free {
    /// The figures of `sample`.
    pub fn of(sample: &LiveSample) -> Self {
        let metrics = &sample.metrics;
        Self {
            cpu_percent: metrics.cpu_percent,
            ram_mb: metrics
                .memory_total_bytes
                .saturating_sub(metrics.memory_used_bytes)
                / MIB,
            disk_gb: metrics.disks.iter().map(|d| d.free_bytes / GIB).max(),
        }
    }
}

/// How many servers a host and the caller have there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Servers on the host.
    pub servers: i64,
    /// Servers of the caller on the host.
    pub owned: i64,
}

/// The first reason the host cannot take a server now, or `None` when it can.
pub fn verdict(
    allotment: &AllotmentRow,
    counts: Counts,
    free: Option<&Free>,
    need: Need,
) -> Option<Reason> {
    if allotment
        .max_servers
        .is_some_and(|max| counts.servers >= max)
    {
        return Some(Reason::ServerLimit);
    }
    if allotment
        .max_servers_per_user
        .is_some_and(|max| counts.owned >= max)
    {
        return Some(Reason::UserLimit);
    }
    let free = free?;
    let short = |have: u64, need: u64, reserve: i64| {
        have < need.saturating_add(u64::try_from(reserve).unwrap_or(0))
    };
    if short(free.ram_mb, need.ram_mb, allotment.reserve_ram_mb) {
        return Some(Reason::NotEnoughRam);
    }
    if let Some(disk) = free.disk_gb
        && short(disk, need.disk_gb, allotment.reserve_disk_gb)
    {
        return Some(Reason::NotEnoughDisk);
    }
    let cpu_ceiling = u8::try_from(100 - allotment.reserve_cpu_pct).unwrap_or(0);
    if allotment.reserve_cpu_pct > 0 && free.cpu_percent > f32::from(cpu_ceiling) {
        return Some(Reason::NotEnoughCpu);
    }
    None
}

/// Whether the caller may create on a host of this allotment without a grant on it: the
/// host is public and the caller is an enabled account signed in with a session. API tokens
/// keep their scopes and never take this path.
pub fn open_to(authz: &Authz, allotment: &AllotmentRow) -> bool {
    allotment.visibility == VISIBILITY_PUBLIC
        && !authz.disabled
        && authz.session.is_some()
        && authz.account_id().is_some()
}

/// Check the caller may create on `host_id`: a create grant on it, or the host is public.
/// The refusal of a missing grant on a private host is the usual 404 or 403.
pub async fn authorize_create(db: &Db, authz: &Authz, host_id: &str) -> Result<(), ApiError> {
    let Err(refusal) = ServerService::authorize_create(authz, host_id) else {
        return Ok(());
    };
    match SqlHostAllotmentRepo::new(db.clone()).get(host_id).await {
        Ok(allotment) if open_to(authz, &allotment) => Ok(()),
        Ok(_) | Err(DbError::NotFound) => Err(refusal),
        Err(other) => Err(ApiError::internal(other)),
    }
}

/// The allotments and counts of every host, read once for a list of hosts.
#[derive(Debug, Default)]
pub struct Standing {
    allotments: HashMap<String, AllotmentRow>,
    usage: HashMap<String, UsageRow>,
    owned: HashMap<String, i64>,
}

impl Standing {
    /// Load the allotments, the server counts and the servers `creator` owns per host.
    pub async fn load(db: &Db, creator: Option<&str>) -> Result<Self, ApiError> {
        let repo = SqlHostAllotmentRepo::new(db.clone());
        let allotments = repo.list().await.map_err(ApiError::internal)?;
        let usage = repo.usage_all().await.map_err(ApiError::internal)?;
        let owned = match creator {
            Some(creator) => repo.owned_all(creator).await.map_err(ApiError::internal)?,
            None => Vec::new(),
        };
        Ok(Self {
            allotments: allotments.into_iter().map(|a| (a.id.clone(), a)).collect(),
            usage: usage.into_iter().map(|u| (u.host_id.clone(), u)).collect(),
            owned: owned.into_iter().collect(),
        })
    }

    /// The allotment of `host_id`.
    pub fn allotment(&self, host_id: &str) -> Option<&AllotmentRow> {
        self.allotments.get(host_id)
    }

    /// Why `host_id` cannot take another server, given what is free on it.
    pub fn verdict(&self, host_id: &str, free: Option<&Free>, need: Need) -> Option<Reason> {
        let allotment = self.allotments.get(host_id)?;
        let counts = Counts {
            servers: self.usage.get(host_id).map_or(0, |u| u.servers),
            owned: self.owned.get(host_id).copied().unwrap_or(0),
        };
        verdict(allotment, counts, free, need)
    }
}

/// Refuses a create the host's allotment or free resources cannot take. It runs under a
/// lock on the host row, so two creates cannot both take the last place.
#[derive(Debug, Clone)]
pub struct HostAvailability {
    db: Db,
    allotments: SqlHostAllotmentRepo,
    woven: Option<Arc<WovenState>>,
}

impl HostAvailability {
    /// The guard over `db`; `woven` supplies the live samples.
    pub fn new(db: Db, woven: Option<Arc<WovenState>>) -> Self {
        Self {
            allotments: SqlHostAllotmentRepo::new(db.clone()),
            db,
            woven,
        }
    }

    fn live(&self, host_id: &str) -> Option<LiveSample> {
        self.woven
            .as_ref()?
            .telemetry()
            .and_then(|t| t.live(host_id))
    }
}

impl CreateGuard for HostAvailability {
    fn order(&self) -> u32 {
        ORDER_HOST_ALLOTMENT
    }

    fn name(&self) -> &'static str {
        "host_availability"
    }

    fn check<'a>(&'a self, tx: &'a mut Tx, ctx: &'a CreateContext) -> HookFuture<'a, GuardOutcome> {
        Box::pin(async move {
            let host_id = &ctx.request.host_id;
            let Some(creator) = ctx.actor_id() else {
                return Ok(GuardOutcome::Proceed);
            };
            let gone = |e: DbError| match e {
                DbError::NotFound => HookError::Reject(ApiError::not_found("not found")),
                other => HookError::Db(other),
            };
            self.allotments.lock_in(tx, host_id).await.map_err(gone)?;
            let allotment = self.allotments.get_in(tx, host_id).await.map_err(gone)?;
            let usage = self.allotments.usage_in(tx, host_id).await?;
            let owned = self.allotments.owned_in(tx, host_id, creator).await?;
            let definition = default_definition_in(tx, &self.db, &ctx.request.game_id)
                .await
                .map_err(HookError::Reject)?;
            let free = self.live(host_id).as_ref().map(Free::of);
            let counts = Counts {
                servers: usage.servers,
                owned,
            };
            match verdict(
                &allotment,
                counts,
                free.as_ref(),
                Need::of(definition.as_ref()),
            ) {
                Some(reason) => Err(HookError::Reject(reason.refusal())),
                None => Ok(GuardOutcome::Proceed),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allotment() -> AllotmentRow {
        AllotmentRow {
            id: "h".into(),
            visibility: VISIBILITY_PUBLIC.into(),
            max_servers: None,
            max_servers_per_user: None,
            reserve_cpu_pct: 0,
            reserve_ram_mb: 0,
            reserve_disk_gb: 0,
        }
    }

    fn free() -> Free {
        Free {
            cpu_percent: 20.0,
            ram_mb: 4096,
            disk_gb: Some(100),
        }
    }

    const NONE: Need = Need {
        ram_mb: 0,
        disk_gb: 0,
    };

    #[test]
    fn limits_count_servers_and_the_callers_servers() {
        let mut a = allotment();
        a.max_servers = Some(2);
        a.max_servers_per_user = Some(1);
        let at = |servers, owned| verdict(&a, Counts { servers, owned }, None, NONE);
        assert_eq!(at(1, 0), None);
        assert_eq!(at(2, 0), Some(Reason::ServerLimit));
        assert_eq!(at(1, 1), Some(Reason::UserLimit));
        assert_eq!(at(2, 1), Some(Reason::ServerLimit));
    }

    #[test]
    fn memory_and_disk_need_the_game_minimum_and_the_reserve() {
        let mut a = allotment();
        a.reserve_ram_mb = 1024;
        a.reserve_disk_gb = 10;
        let need = |ram_mb, disk_gb| Need { ram_mb, disk_gb };
        let at = |need| verdict(&a, Counts::default(), Some(&free()), need);
        assert_eq!(at(need(3072, 90)), None);
        assert_eq!(at(need(3073, 0)), Some(Reason::NotEnoughRam));
        assert_eq!(at(need(0, 91)), Some(Reason::NotEnoughDisk));
        assert_eq!(at(NONE), None);
    }

    #[test]
    fn the_cpu_reserve_refuses_a_busy_host() {
        let mut a = allotment();
        a.reserve_cpu_pct = 30;
        let busy = Free {
            cpu_percent: 71.0,
            ..free()
        };
        assert_eq!(
            verdict(&a, Counts::default(), Some(&busy), NONE),
            Some(Reason::NotEnoughCpu)
        );
        assert_eq!(verdict(&a, Counts::default(), Some(&free()), NONE), None);
    }

    #[test]
    fn unknown_resources_do_not_refuse() {
        let mut a = allotment();
        a.reserve_ram_mb = 1_000_000;
        assert_eq!(
            verdict(
                &a,
                Counts::default(),
                None,
                Need {
                    ram_mb: 1,
                    disk_gb: 1
                }
            ),
            None
        );
    }
}
