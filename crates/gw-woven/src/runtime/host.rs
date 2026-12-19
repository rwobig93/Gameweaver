//! [`IsolatedHost`]: the [`ServerHost`] of a real host, over the isolation launcher. Linux
//! drives the `gw-game@<id>.service` template through `systemctl`; Windows uses the named
//! per-server job and the shim process.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use gw_common::fs_meta::FileOwner;
use uuid::Uuid;

use super::attach::Identity;
use super::isolation::{
    GameAccount, Instance, IsolationError, IsolationLauncher, IsolationMode, ServerLaunch,
};
use super::native::ServerHost;
use super::{Orphan, RuntimeError};
use crate::state::{RuntimeRecord, RuntimeRepo};

/// The OS side of a real host.
#[derive(Debug, Clone)]
pub struct IsolatedHost {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    launcher: IsolationLauncher,
    owner: Option<FileOwner>,
    #[cfg_attr(windows, allow(dead_code))]
    repo: RuntimeRepo,
    #[cfg(unix)]
    units: super::isolation::SystemdUnits,
}

impl IsolatedHost {
    /// A host over `launcher`; `repo` receives unit identities found on attach.
    pub fn new(launcher: IsolationLauncher, repo: RuntimeRepo) -> Result<Self, IsolationError> {
        let owner = match launcher.config().mode {
            IsolationMode::Dedicated => Some(game_owner()?),
            IsolationMode::None => None,
        };
        Ok(Self {
            inner: Arc::new(Inner {
                launcher,
                owner,
                repo,
                #[cfg(unix)]
                units: super::isolation::SystemdUnits::default(),
            }),
        })
    }
}

#[cfg(unix)]
fn game_owner() -> Result<FileOwner, IsolationError> {
    Ok(GameAccount::lookup()?.owner())
}

#[cfg(windows)]
fn game_owner() -> Result<FileOwner, IsolationError> {
    GameAccount::lookup()?.owner()
}

fn instance_of(record: &RuntimeRecord) -> Result<Instance, RuntimeError> {
    Instance::of_record(record)
        .ok_or_else(|| RuntimeError::Failed("malformed server id in a runtime record".to_owned()))
}

impl Inner {
    /// Stores the record, lets the shim run, and removes the record again when the start
    /// fails, so a failed launch leaves nothing behind.
    async fn launch(
        &self,
        launch: ServerLaunch,
        repo: &RuntimeRepo,
    ) -> Result<RuntimeRecord, RuntimeError> {
        let secret = launch.secret.clone();
        let pending = self.launcher.prepare_server(launch).await?;
        let channel = pending.record().channel().to_owned();
        repo.register_launch(pending.record(), &secret).await?;
        match pending.start().await {
            Ok(record) => {
                if let (Some(invocation), Some(pid)) = (&record.invocation_id, record.main_pid) {
                    repo.set_unit_identity(record.channel(), invocation, pid)
                        .await?;
                }
                Ok(record)
            }
            Err(error) => {
                if let Err(clear) = repo.remove_channel(&channel).await {
                    tracing::warn!(error = %clear, channel = %channel, "cannot clear the record of a failed launch");
                }
                Err(error.into())
            }
        }
    }
}

#[cfg(unix)]
impl Inner {
    async fn identity(&self, record: &RuntimeRecord) -> Identity {
        let Some(instance) = Instance::of_record(record) else {
            return Identity::Different("malformed server id".to_owned());
        };
        let server_id = instance.server_id;
        let show = match self.units.show(instance).await {
            Ok(show) => show,
            Err(error) => return Identity::Unknown(error.to_string()),
        };
        let active = show.get("ActiveState").map_or("", String::as_str);
        if !matches!(
            active,
            "active" | "activating" | "deactivating" | "reloading"
        ) {
            return Identity::Gone;
        }
        let invocation = show
            .get("InvocationID")
            .map(String::as_str)
            .filter(|s| !s.is_empty());
        let pid = show
            .get("MainPID")
            .and_then(|p| p.parse::<i64>().ok())
            .filter(|p| *p > 0);
        match (&record.invocation_id, invocation) {
            // Woven stopped between storing the record and reading the unit identity: the
            // active unit is this launch, so its identity is stored now.
            (None, Some(invocation)) => {
                if let Some(pid) = pid
                    && let Err(error) = self
                        .repo
                        .set_unit_identity(record.channel(), invocation, pid)
                        .await
                {
                    tracing::warn!(%error, server = %server_id, "cannot store the unit identity");
                }
                Identity::Alive
            }
            (Some(recorded), Some(current)) if recorded != current => {
                Identity::Different("the unit runs another invocation".to_owned())
            }
            (Some(_), None) => Identity::Unknown("the unit reports no invocation id".to_owned()),
            _ => match (record.main_pid, pid) {
                (Some(recorded), Some(current)) if recorded != current => {
                    Identity::Different("the unit's main process changed".to_owned())
                }
                _ => Identity::Alive,
            },
        }
    }

    async fn stop(&self, record: &RuntimeRecord) -> Result<bool, RuntimeError> {
        self.units.stop(instance_of(record)?).await?;
        Ok(true)
    }

    async fn kill(&self, record: &RuntimeRecord) -> Result<(), RuntimeError> {
        Ok(self.units.kill(instance_of(record)?).await?)
    }

    async fn orphans(
        &self,
        records: &[RuntimeRecord],
        _managed: &[Uuid],
    ) -> Result<Vec<Orphan>, RuntimeError> {
        let known: Vec<Instance> = records.iter().filter_map(Instance::of_record).collect();
        Ok(self
            .units
            .list_active()
            .await?
            .into_iter()
            .filter(|instance| !known.contains(instance))
            .map(|instance| Orphan {
                server_id: Some(instance.server_id),
                pid: None,
                detail: format!(
                    "{} runs without a runtime record; Woven leaves it alone",
                    instance.unit_name()
                ),
            })
            .collect())
    }
}

#[cfg(windows)]
mod windows {
    use super::{Identity, Instance, Orphan, RuntimeError, RuntimeRecord, Uuid, instance_of};
    use crate::runtime::isolation::ServerJob;
    use crate::runtime::isolation_windows_ffi as ffi;
    use crate::runtime::launch::MAX_EXTRA_STEPS;

    pub fn identity(record: &RuntimeRecord) -> Identity {
        let Some(instance) = Instance::of_record(record) else {
            return Identity::Different("malformed server id".to_owned());
        };
        let Some(pid) = record.shim_pid.and_then(|p| u32::try_from(p).ok()) else {
            return Identity::Unknown("the record has no shim process id".to_owned());
        };
        let process = match ffi::open_process_query(pid) {
            Ok(process) => process,
            // ERROR_INVALID_PARAMETER: no process has this id.
            Err(error) if error.raw_os_error() == Some(87) => return Identity::Gone,
            Err(error) => {
                return Identity::Unknown(format!("cannot open the shim process: {error}"));
            }
        };
        match ffi::wait_process(&process, 0) {
            Ok(Some(_)) => return Identity::Gone,
            Ok(None) => {}
            Err(error) => return Identity::Unknown(format!("cannot wait for the shim: {error}")),
        }
        match ffi::created_at(&process) {
            Ok(created) if Some(created) == record.shim_created_at => {}
            Ok(_) => {
                return Identity::Different(
                    "the shim's process id belongs to another process".to_owned(),
                );
            }
            Err(error) => {
                return Identity::Unknown(format!("cannot read the shim's start time: {error}"));
            }
        }
        let job = match ServerJob::open(instance) {
            Ok(job) => job,
            Err(error) => return Identity::Unknown(format!("cannot open the server job: {error}")),
        };
        match job.contains(&process) {
            Ok(true) => Identity::Alive,
            Ok(false) => {
                Identity::Different("the shim process is not in the server's job".to_owned())
            }
            Err(error) => Identity::Unknown(error.to_string()),
        }
    }

    pub fn kill(record: &RuntimeRecord) -> Result<(), RuntimeError> {
        let job = ServerJob::open(instance_of(record)?)?;
        Ok(job.terminate(1)?)
    }

    pub fn orphans(records: &[RuntimeRecord], managed: &[Uuid]) -> Vec<Orphan> {
        let known: Vec<Instance> = records.iter().filter_map(Instance::of_record).collect();
        let mut orphans = Vec::new();
        let instances = managed.iter().flat_map(|id| {
            std::iter::once(Instance::primary(*id))
                .chain((1..=MAX_EXTRA_STEPS).map(|index| Instance::step(*id, index)))
        });
        for instance in instances {
            if known.contains(&instance) {
                continue;
            }
            let id = &instance.server_id;
            let Ok(job) = ServerJob::open(instance) else {
                continue;
            };
            let pids = job.pids().unwrap_or_default();
            // Only the shim was ever in the job and it is still there: a launch interrupted
            // between preparing and resuming, so the shim never ran. Ending it is safe.
            let inert = job.process_counts().is_ok_and(|counts| counts == (1, 1));
            if inert && pids.len() == 1 {
                match job.terminate(1) {
                    Ok(()) => orphans.push(Orphan {
                        server_id: Some(*id),
                        pid: pids.first().copied(),
                        detail: format!(
                            "ended a shim left suspended in {} by an interrupted launch",
                            instance.job_name()
                        ),
                    }),
                    Err(error) => orphans.push(Orphan {
                        server_id: Some(*id),
                        pid: pids.first().copied(),
                        detail: format!("cannot end a suspended shim: {error}"),
                    }),
                }
                continue;
            }
            if !pids.is_empty() {
                orphans.push(Orphan {
                    server_id: Some(*id),
                    pid: pids.first().copied(),
                    detail: format!(
                        "{} has {} processes without a runtime record; Woven leaves them alone",
                        instance.job_name(),
                        pids.len()
                    ),
                });
            }
        }
        orphans
    }
}

impl ServerHost for IsolatedHost {
    fn launch<'a>(
        &'a self,
        launch: ServerLaunch,
        repo: &'a RuntimeRepo,
    ) -> BoxFuture<'a, Result<RuntimeRecord, RuntimeError>> {
        Box::pin(self.inner.launch(launch, repo))
    }

    fn identity<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Identity> {
        #[cfg(unix)]
        return Box::pin(self.inner.identity(record));
        #[cfg(windows)]
        Box::pin(std::future::ready(windows::identity(record)))
    }

    fn stop<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Result<bool, RuntimeError>> {
        #[cfg(unix)]
        return Box::pin(self.inner.stop(record));
        // Windows has no service-manager stop for a job; the shim's stop runs over IPC.
        #[cfg(windows)]
        {
            let _ = record;
            Box::pin(std::future::ready(Ok(false)))
        }
    }

    fn kill<'a>(&'a self, record: &'a RuntimeRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        #[cfg(unix)]
        return Box::pin(self.inner.kill(record));
        #[cfg(windows)]
        Box::pin(std::future::ready(windows::kill(record)))
    }

    fn orphans<'a>(
        &'a self,
        records: &'a [RuntimeRecord],
        managed: &'a [Uuid],
    ) -> BoxFuture<'a, Result<Vec<Orphan>, RuntimeError>> {
        #[cfg(unix)]
        return Box::pin(self.inner.orphans(records, managed));
        #[cfg(windows)]
        Box::pin(std::future::ready(Ok(windows::orphans(records, managed))))
    }

    fn shim_owner(&self) -> Option<FileOwner> {
        self.inner.owner.clone()
    }
}
