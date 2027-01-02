//! Windows service: the SCM entry point and status reporting, and
//! `service install|uninstall|start|stop|status`.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use gw_common::fs_meta::{self, FileOwner};
use gw_update_helper::HelperComponent;
use gw_update_helper::layout::{program_data, windows_install_dir};
use gw_update_helper::service_windows::service_sid;
use tokio_util::sync::CancellationToken;
use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceSidType, ServiceStartType, ServiceState, ServiceType,
};
use windows_service::service_control_handler::ServiceStatusHandle;
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use super::HostHooks;
use crate::cli::ServiceAction as Action;
use crate::config::{ServerConfig, config_dir};
use crate::crypto::kek;
use crate::crypto::{KekLocation, KekLocator};

/// Service name; also the virtual account `NT SERVICE\GameweaverServer`.
pub const SERVICE_NAME: &str = "GameweaverServer";
const DISPLAY_NAME: &str = "Gameweaver Server";
const DESCRIPTION: &str = "The Gameweaver web interface and API.";
/// `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`: the process was not started by the SCM.
const NOT_STARTED_BY_SCM: i32 = 1063;
/// `ERROR_SERVICE_DOES_NOT_EXIST`.
const SERVICE_MISSING: i32 = 1060;
/// Failure actions: restart after 10 s, 30 s, then 60 s; the count resets after a day.
const RESTART_DELAYS: [Duration; 3] = [
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];
const FAILURE_RESET: Duration = Duration::from_hours(24);
/// Access `install` needs on the service it creates. Windows refuses recovery actions that
/// restart the service on a handle without `START`, for administrators too.
const INSTALL_ACCESS: ServiceAccess = ServiceAccess::CHANGE_CONFIG
    .union(ServiceAccess::QUERY_STATUS)
    .union(ServiceAccess::DELETE)
    .union(ServiceAccess::START);
const START_TIMEOUT: Duration = Duration::from_secs(60);
const STOP_TIMEOUT: Duration = Duration::from_secs(60);
/// Wait hint while starting or stopping; the checkpoint advances on every report.
const WAIT_HINT: Duration = Duration::from_secs(30);

/// `FILE_GENERIC_READ | FILE_GENERIC_EXECUTE`: the service reads, never changes.
const READ_EXECUTE: &str = "0x1200a9";
/// Modify without `WRITE_DAC` and `WRITE_OWNER`.
const MODIFY: &str = "0x1301bf";
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;
const READ_CONTROL: u32 = 0x0002_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// The work the service runs once the SCM started it.
pub type Job = Box<dyn FnOnce(HostHooks) -> anyhow::Result<()> + Send>;

static PENDING: Mutex<Option<Job>> = Mutex::new(None);

/// Runs `job` as the `GameweaverServer` service. Blocks until the SCM stops the service.
pub fn run_hosted(job: Job) -> anyhow::Result<()> {
    if let Ok(mut pending) = PENDING.lock() {
        *pending = Some(job);
    }
    match gw_common::service::run_dispatcher(SERVICE_NAME, service_main) {
        Ok(()) => Ok(()),
        Err(windows_service::Error::Winapi(error))
            if error.raw_os_error() == Some(NOT_STARTED_BY_SCM) =>
        {
            bail!(
                "`gw-server run --windows-service` is started by the Windows service manager; use `gw-server run` in a terminal"
            )
        }
        Err(error) => Err(error).context("cannot connect to the service manager"),
    }
}

/// Reports pending phases with an increasing checkpoint so the SCM sees progress.
struct Reporter {
    handle: OnceLock<ServiceStatusHandle>,
    checkpoint: AtomicU32,
}

impl Reporter {
    fn report(&self, state: ServiceState, exit_code: ServiceExitCode) {
        let Some(handle) = self.handle.get() else {
            return;
        };
        let (accept, wait_hint) = match state {
            ServiceState::Running => (
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
                Duration::ZERO,
            ),
            ServiceState::Stopped => (ServiceControlAccept::empty(), Duration::ZERO),
            _ => (ServiceControlAccept::empty(), WAIT_HINT),
        };
        let mut status = gw_common::service::simple_status(state, accept, exit_code);
        status.wait_hint = wait_hint;
        status.checkpoint = if wait_hint.is_zero() {
            0
        } else {
            self.checkpoint.fetch_add(1, Ordering::Relaxed) + 1
        };
        if let Err(error) = handle.set_service_status(status) {
            tracing::warn!(%error, ?state, "cannot report the service status");
        }
    }
}

fn service_main(_arguments: Vec<OsString>) {
    let Some(job) = PENDING.lock().ok().and_then(|mut pending| pending.take()) else {
        return;
    };
    let reporter = Arc::new(Reporter {
        handle: OnceLock::new(),
        checkpoint: AtomicU32::new(0),
    });
    let stop = CancellationToken::new();
    let (on_stop, stop_reporter) = (stop.clone(), Arc::clone(&reporter));
    let handle = match gw_common::service::register_stop_handler(SERVICE_NAME, move || {
        stop_reporter.report(ServiceState::StopPending, ServiceExitCode::Win32(0));
        on_stop.cancel();
    }) {
        Ok(handle) => handle,
        Err(error) => {
            tracing::error!(%error, "cannot register the service control handler");
            return;
        }
    };
    let _ = reporter.handle.set(handle);
    reporter.report(ServiceState::StartPending, ServiceExitCode::Win32(0));
    let ready_reporter = Arc::clone(&reporter);
    let hooks = HostHooks::new(stop, move || {
        ready_reporter.report(ServiceState::Running, ServiceExitCode::Win32(0));
    });
    let failed = match job(hooks) {
        Ok(()) => false,
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "the server stopped with an error");
            true
        }
    };
    // A failure carries a service-specific exit code so the recovery actions restart it.
    reporter.report(
        ServiceState::Stopped,
        if failed {
            ServiceExitCode::ServiceSpecific(1)
        } else {
            ServiceExitCode::Win32(0)
        },
    );
}

/// The `service` subcommands.
pub fn manage(action: Action) -> anyhow::Result<()> {
    match action {
        Action::Install { helper } => install(helper.as_deref()),
        Action::Uninstall => uninstall(),
        Action::Start => start(),
        Action::Stop => stop(),
        Action::Status => status(),
    }
}

fn manager(access: ServiceManagerAccess) -> anyhow::Result<ServiceManager> {
    ServiceManager::local_computer(None::<&str>, access)
        .context("cannot open the service manager; run this from an elevated (Administrator) shell")
}

fn open(access: ServiceAccess) -> anyhow::Result<Service> {
    let manager = manager(ServiceManagerAccess::CONNECT)?;
    manager
        .open_service(SERVICE_NAME, access)
        .map_err(|error| match &error {
            windows_service::Error::Winapi(io) if io.raw_os_error() == Some(SERVICE_MISSING) => {
                anyhow::anyhow!("the {SERVICE_NAME} service is not installed")
            }
            _ => {
                anyhow::Error::new(error).context(format!("cannot open the {SERVICE_NAME} service"))
            }
        })
}

fn install(helper: Option<&Path>) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("cannot find this executable")?;
    let install_dir = exe
        .parent()
        .context("the executable has no parent directory")?
        .to_path_buf();
    let manager = manager(ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
    if manager
        .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
        .is_ok()
    {
        bail!("the {SERVICE_NAME} service already exists; run `gw-server service uninstall` first");
    }
    let config_file = crate::cli::resolve_config_path(None);
    let config = ServerConfig::load(config_file.as_deref())?;
    let layout = ServerLayout::resolve(&config, config_file.as_deref())?;
    layout.secure()?;
    let key_file = prepare_key(&config, &layout)?;
    let kind_location = install_kind_location(&install_dir);
    if let Some(kind_file) = &kind_location {
        write_install_kind(kind_file)?;
    }

    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.clone(),
        launch_arguments: vec![OsString::from("run"), OsString::from("--windows-service")],
        dependencies: Vec::new(),
        account_name: Some(OsString::from(format!(r"NT SERVICE\{SERVICE_NAME}"))),
        account_password: None,
    };
    let service = manager
        .create_service(&info, INSTALL_ACCESS)
        .context("cannot create the service")?;
    if let Err(error) = configure(&service) {
        let _ = service.delete();
        return Err(error);
    }
    println!(
        "installed {SERVICE_NAME} ({}) as NT SERVICE\\{SERVICE_NAME}, delayed automatic start",
        exe.display()
    );
    println!("configuration: {}", layout.config_file.display());
    println!("data directory: {}", layout.data_dir.display());
    println!("update spool: {}", layout.spool.display());
    println!("key-encryption key: {}", key_file.display());
    if kind_location.is_none() {
        println!(
            "warning: {} is not the Program Files install directory; self-update stays off until the server is installed there",
            install_dir.display()
        );
    }
    register_helper(&install_dir, helper)
}

/// Where `install-kind` goes: only when the executable sits in the directory the update
/// helper reads it from.
fn install_kind_location(install_dir: &Path) -> Option<PathBuf> {
    let expected = windows_install_dir(HelperComponent::Server);
    same_path(install_dir, &expected).then(|| expected.join("install-kind"))
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .trim_end_matches('\\')
        .eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches('\\'))
}

/// Writes `zip` unless an installer already wrote the file. The service may read it but not
/// change it.
fn write_install_kind(path: &Path) -> anyhow::Result<()> {
    if path.symlink_metadata().is_ok() {
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    file.write_all(b"zip\n")
        .with_context(|| format!("cannot write {}", path.display()))?;
    drop(file);
    let handle = open_for_acl(path, false)?;
    gw_common::acl::apply_sddl(&handle, &file_sddl("FR"))
        .with_context(|| format!("cannot set permissions on {}", path.display()))
}

fn configure(service: &Service) -> anyhow::Result<()> {
    service
        .set_description(DESCRIPTION)
        .context("cannot set the description")?;
    service
        .set_delayed_auto_start(true)
        .context("cannot set delayed automatic start")?;
    service
        .set_config_service_sid_info(ServiceSidType::Unrestricted)
        .context("cannot set the service SID type")?;
    service
        .update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(FAILURE_RESET),
            reboot_msg: None,
            command: None,
            actions: Some(
                RESTART_DELAYS
                    .iter()
                    .map(|delay| ServiceAction {
                        action_type: ServiceActionType::Restart,
                        delay: *delay,
                    })
                    .collect(),
            ),
        })
        .context("cannot set the recovery actions")?;
    service
        .set_failure_actions_on_non_crash_failures(true)
        .context("cannot enable recovery for non-crash failures")
}

/// Registers the update helper service through the helper's own `service install`, so the
/// service DACL and binary path come from the one place that owns them. The helper is the
/// newest version under `UpdateHelper\bin` unless `explicit` names one.
fn register_helper(install_dir: &Path, explicit: Option<&Path>) -> anyhow::Result<()> {
    let helper = match explicit {
        Some(path) => Some(path.to_path_buf()),
        None => newest_helper(&install_dir.join("UpdateHelper").join("bin")),
    };
    let Some(helper) = helper else {
        println!(
            "warning: no update helper found under {}\\UpdateHelper\\bin; self-update stays off until it is installed",
            install_dir.display()
        );
        return Ok(());
    };
    let status = Command::new(&helper)
        .args(["service", "install", "--component", "server"])
        .status()
        .with_context(|| format!("cannot run {}", helper.display()))?;
    if !status.success() {
        bail!("the update helper could not register its service: {status}");
    }
    Ok(())
}

/// The `gw-update-helper.exe` in the highest version directory of `bin`.
fn newest_helper(bin: &Path) -> Option<PathBuf> {
    let mut found: Vec<(gw_update::Version, PathBuf)> = std::fs::read_dir(bin)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let version = gw_update::Version::parse(entry.file_name().to_str()?).ok()?;
            let exe = entry.path().join("gw-update-helper.exe");
            exe.is_file().then_some((version, exe))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.pop().map(|(_, exe)| exe)
}

fn uninstall() -> anyhow::Result<()> {
    let service = open(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE)?;
    if service.query_status()?.current_state != ServiceState::Stopped {
        stop_and_wait(&service)?;
    }
    service.delete().context("cannot delete the service")?;
    drop(service);
    println!("uninstalled {SERVICE_NAME}; the configuration, data and key file were kept");
    Ok(())
}

fn start() -> anyhow::Result<()> {
    let service = open(ServiceAccess::START | ServiceAccess::QUERY_STATUS)?;
    service
        .start::<&OsStr>(&[])
        .context("cannot start the service")?;
    let started = Instant::now();
    loop {
        match service.query_status()?.current_state {
            ServiceState::Running => {
                println!("{SERVICE_NAME} is running");
                return Ok(());
            }
            ServiceState::Stopped => bail!(
                "{SERVICE_NAME} stopped during start-up; see the log directory for the reason"
            ),
            _ if started.elapsed() > START_TIMEOUT => bail!(
                "{SERVICE_NAME} did not reach Running within {} s",
                START_TIMEOUT.as_secs()
            ),
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn stop() -> anyhow::Result<()> {
    let service = open(ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)?;
    if service.query_status()?.current_state == ServiceState::Stopped {
        println!("{SERVICE_NAME} is already stopped");
        return Ok(());
    }
    let elapsed = stop_and_wait(&service)?;
    println!("{SERVICE_NAME} stopped in {} ms", elapsed.as_millis());
    Ok(())
}

fn stop_and_wait(service: &Service) -> anyhow::Result<Duration> {
    let started = Instant::now();
    service.stop().context("cannot stop the service")?;
    loop {
        if service.query_status()?.current_state == ServiceState::Stopped {
            return Ok(started.elapsed());
        }
        if started.elapsed() > STOP_TIMEOUT {
            bail!(
                "{SERVICE_NAME} did not stop within {} s",
                STOP_TIMEOUT.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn status() -> anyhow::Result<()> {
    let service = open(ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG)?;
    let status = service.query_status()?;
    let config = service.query_config()?;
    println!("service:  {SERVICE_NAME}");
    println!("state:    {:?}", status.current_state);
    if let Some(pid) = status.process_id {
        println!("pid:      {pid}");
    }
    println!("start:    {:?}", config.start_type);
    println!(
        "account:  {}",
        config
            .account_name
            .as_deref()
            .map_or_else(|| "LocalSystem".into(), OsStr::to_string_lossy)
    );
    println!("binary:   {}", config.executable_path.display());
    Ok(())
}

/// The directories the service uses and the access each one gets.
struct ServerLayout {
    /// `%ProgramData%\Gameweaver`, holding the configuration and the key file.
    root: PathBuf,
    config_file: PathBuf,
    data_dir: PathBuf,
    log_dir: Option<PathBuf>,
    /// `%ProgramData%\Gameweaver\Server`, parent of the update spool.
    server_dir: PathBuf,
    spool: PathBuf,
    sid: String,
    trusted: Vec<FileOwner>,
}

impl ServerLayout {
    fn resolve(config: &ServerConfig, config_file: Option<&Path>) -> anyhow::Result<Self> {
        let config_file =
            config_file.map_or_else(crate::config::default_config_path, Path::to_path_buf);
        let root = config_dir(Some(&config_file));
        let layout = gw_update_helper::layout::Layout::platform_default(HelperComponent::Server);
        let server_dir = program_data()
            .join("Gameweaver")
            .join(HelperComponent::Server.windows_dir());
        for path in [&root, &config.paths.data_dir] {
            if !path.is_absolute() {
                bail!("{} is not an absolute path", path.display());
            }
        }
        Ok(Self {
            root,
            config_file,
            data_dir: config.paths.data_dir.clone(),
            log_dir: config.log.dir.clone(),
            server_dir,
            spool: layout.spool_dir,
            sid: service_sid(SERVICE_NAME),
            trusted: crate::updates::trusted_owners(),
        })
    }

    fn dir_sddl(&self, service_mask: &str, inherit: bool) -> String {
        let flags = if inherit { "OICI" } else { "" };
        format!(
            "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;{flags};{service_mask};;;{})",
            self.sid
        )
    }

    /// Creates and locks down every directory:
    ///
    /// - the configuration directory: administrators only; the service reads the files in it
    /// - data and log directories: the service may modify, not change permissions
    /// - `Server` (read only for the service) and its `updates` spool (the service writes the
    ///   files the helper reads; the helper never writes there)
    ///
    /// A directory that exists already must be owned by SYSTEM, Administrators or
    /// `TrustedInstaller`: any user can create folders under `%ProgramData%`, so one owned by
    /// somebody else could still be changed by them.
    fn secure(&self) -> anyhow::Result<()> {
        self.ensure_dir(&self.root, &self.dir_sddl(READ_EXECUTE, false))?;
        self.ensure_dir(&self.data_dir, &self.dir_sddl(MODIFY, true))?;
        if let Some(logs) = &self.log_dir {
            self.ensure_dir(logs, &self.dir_sddl(MODIFY, true))?;
        }
        self.ensure_dir(&self.server_dir, &self.dir_sddl(READ_EXECUTE, false))?;
        self.ensure_dir(&self.spool, &self.dir_sddl(MODIFY, true))?;
        if self.config_file.is_file() {
            self.secure_file(&self.config_file, &file_sddl_for(&self.sid, READ_EXECUTE))?;
        }
        Ok(())
    }

    fn ensure_dir(&self, path: &Path, sddl: &str) -> anyhow::Result<()> {
        let created = !path.exists();
        if created {
            std::fs::create_dir_all(path)
                .with_context(|| format!("cannot create {}", path.display()))?;
        }
        let handle = open_for_acl(path, true)?;
        if !created {
            self.require_trusted_owner(&handle, path)?;
        }
        gw_common::acl::apply_sddl(&handle, sddl)
            .with_context(|| format!("cannot set permissions on {}", path.display()))
    }

    fn secure_file(&self, path: &Path, sddl: &str) -> anyhow::Result<()> {
        let handle = open_for_acl(path, false)?;
        self.require_trusted_owner(&handle, path)?;
        gw_common::acl::apply_sddl(&handle, sddl)
            .with_context(|| format!("cannot set permissions on {}", path.display()))
    }

    fn require_trusted_owner(&self, handle: &File, path: &Path) -> anyhow::Result<()> {
        let owner = fs_meta::owner(handle)
            .with_context(|| format!("cannot read the owner of {}", path.display()))?;
        if self.trusted.contains(&owner) {
            return Ok(());
        }
        bail!(
            "{} already exists and is not owned by SYSTEM or Administrators; remove it or take ownership as an administrator, then retry",
            path.display()
        )
    }
}

fn file_sddl(rights: &str) -> String {
    file_sddl_for(&service_sid(SERVICE_NAME), rights)
}

fn file_sddl_for(sid: &str, rights: &str) -> String {
    format!("O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;{rights};;;{sid})")
}

/// Generates the key-encryption key when no source holds one, readable by the service. An
/// elevated shell creates the file, so the default DACL (owner and administrators) would lock
/// the service out.
fn prepare_key(config: &ServerConfig, layout: &ServerLayout) -> anyhow::Result<PathBuf> {
    let locator = KekLocator::new(config, &layout.root);
    let target = match locator.locate() {
        KekLocation::Found { path, .. } => return Ok(path),
        KekLocation::Missing { target } => target,
    };
    kek::generate(&target)?;
    if let Some(warning) = kek::data_dir_warning(&target, &config.paths.data_dir) {
        println!("warning: {warning}");
    }
    layout.secure_file(&target, &file_sddl_for(&layout.sid, "FR"))?;
    println!(
        "wrote a new key-encryption key to {}; back it up and keep it apart from database backups",
        target.display()
    );
    Ok(target)
}

/// Opens `path` itself (never a link's target) with the rights to read its owner and change
/// its permissions.
fn open_for_acl(path: &Path, dir: bool) -> anyhow::Result<File> {
    let mut flags = FILE_FLAG_OPEN_REPARSE_POINT;
    if dir {
        flags |= FILE_FLAG_BACKUP_SEMANTICS;
    }
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_ATTRIBUTES)
        .custom_flags(flags)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    let attributes = file
        .metadata()
        .with_context(|| format!("cannot read {}", path.display()))?
        .file_attributes();
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        bail!("{} is a link; remove it and retry", path.display());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test services carry this prefix and nothing else does, so leftovers can be deleted.
    const TEST_SERVICE_PREFIX: &str = "GameweaverTest-Server-";
    /// Set in CI, where the runner may create services: missing rights fail the test there.
    const REQUIRE_VAR: &str = "GW_REQUIRE_SERVICE_TEST";

    /// A registered service that is deleted when the test ends, also by a panic.
    struct TestService(Option<Service>);

    impl TestService {
        fn delete(mut self) -> windows_service::Result<()> {
            self.0.take().map_or(Ok(()), |service| service.delete())
        }
    }

    impl Drop for TestService {
        fn drop(&mut self) {
            if let Some(service) = self.0.take() {
                let _ = service.delete();
            }
        }
    }

    /// The names of registered test services, from a run that was killed.
    fn leftover_test_services() -> Vec<String> {
        let listed = std::process::Command::new("reg.exe")
            .args(["query", r"HKLM\SYSTEM\CurrentControlSet\Services"])
            .output()
            .unwrap();
        assert!(listed.status.success(), "cannot list the services");
        String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter_map(|line| line.trim().rsplit('\\').next())
            .filter(|name| name.starts_with(TEST_SERVICE_PREFIX))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn the_install_handle_may_set_restart_recovery_actions() {
        let access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
        let manager = match ServiceManager::local_computer(None::<&str>, access) {
            Ok(manager) => manager,
            Err(error) => {
                assert!(
                    std::env::var_os(REQUIRE_VAR).is_none(),
                    "{REQUIRE_VAR} is set but this account cannot create services: {error:?}"
                );
                eprintln!("this account cannot create services; skipping");
                return;
            }
        };
        for name in leftover_test_services() {
            if let Ok(service) = manager.open_service(&name, ServiceAccess::DELETE) {
                let _ = service.delete();
            }
        }

        let name = format!("{TEST_SERVICE_PREFIX}{}", uuid::Uuid::new_v4().simple());
        // Started on demand only, and the program does not exist: nothing can run.
        let info = ServiceInfo {
            name: OsString::from(&name),
            display_name: OsString::from(&name),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::OnDemand,
            error_control: ServiceErrorControl::Normal,
            executable_path: r"C:\Windows\System32\gameweaver-test-does-not-exist.exe".into(),
            launch_arguments: Vec::new(),
            dependencies: Vec::new(),
            account_name: None,
            account_password: None,
        };
        let service = TestService(Some(manager.create_service(&info, INSTALL_ACCESS).unwrap()));
        configure(service.0.as_ref().unwrap()).unwrap();

        let reader = manager
            .open_service(&name, ServiceAccess::QUERY_CONFIG)
            .unwrap();
        let recovery = reader.get_failure_actions().unwrap();
        let actions = recovery.actions.unwrap();
        assert!(
            actions
                .iter()
                .all(|action| action.action_type == ServiceActionType::Restart)
        );
        assert_eq!(
            actions.iter().map(|a| a.delay).collect::<Vec<_>>(),
            RESTART_DELAYS
        );
        assert_eq!(
            recovery.reset_period,
            ServiceFailureResetPeriod::After(FAILURE_RESET)
        );
        assert!(reader.get_failure_actions_on_non_crash_failures().unwrap());

        service.delete().unwrap();
    }

    #[test]
    fn service_sid_is_the_virtual_account_sid() {
        assert!(service_sid(SERVICE_NAME).starts_with("S-1-5-80-"));
    }

    #[test]
    fn sddl_grants_the_service_only_what_it_needs() {
        let sid = service_sid(SERVICE_NAME);
        let spool = format!("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;{MODIFY};;;{sid})");
        let layout_sddl = |mask: &str, inherit: bool| {
            let flags = if inherit { "OICI" } else { "" };
            format!("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;{flags};{mask};;;{sid})")
        };
        assert_eq!(layout_sddl(MODIFY, true), spool);
        assert!(!layout_sddl(READ_EXECUTE, false).contains("OICI;0x1200a9"));
        assert_eq!(
            file_sddl_for(&sid, "FR"),
            format!("O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{sid})")
        );
    }

    #[test]
    fn install_kind_belongs_next_to_the_program_files_binary() {
        let expected = windows_install_dir(HelperComponent::Server);
        assert_eq!(
            install_kind_location(&expected),
            Some(expected.join("install-kind"))
        );
        assert_eq!(install_kind_location(Path::new(r"D:\elsewhere")), None);
    }

    #[test]
    fn acl_handles_open_directories_and_files_but_never_a_junction() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(open_for_acl(dir.path(), true).is_ok());
        assert!(open_for_acl(&file, false).is_ok());
        let target = dir.path().join("target");
        let junction = dir.path().join("junction");
        std::fs::create_dir(&target).unwrap();
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink failed");
        let error = open_for_acl(&junction, true).unwrap_err();
        assert!(error.to_string().contains("is a link"), "{error:#}");
    }

    #[test]
    fn the_newest_helper_version_wins() {
        let dir = tempfile::tempdir().unwrap();
        for version in ["1.2.0", "1.10.0", "1.9.0", "not-a-version"] {
            let at = dir.path().join(version);
            std::fs::create_dir(&at).unwrap();
            std::fs::write(at.join("gw-update-helper.exe"), b"x").unwrap();
        }
        let found = newest_helper(dir.path()).unwrap();
        assert!(found.starts_with(dir.path().join("1.10.0")));
        assert!(newest_helper(&dir.path().join("missing")).is_none());
    }
}
