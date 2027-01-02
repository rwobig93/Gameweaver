//! Windows service: the SCM entry point and status reporting, and
//! `service install|uninstall|start|stop|status`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use tokio_util::sync::CancellationToken;
use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceSidType, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::ServiceStatusHandle;
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use super::{
    Phase, RunContext, SERVICE_NAME, START_WAIT_HINT, STOP_WAIT_HINT, ServiceHost, StatusSink,
    Woven, windows_ffi,
};
use crate::cli::ServiceAction as Action;
use crate::keystore::windows_acl::{self, AccessSet, SecurityAccess};
use crate::keystore_windows_ffi;
use crate::paths::WovenPaths;

const DISPLAY_NAME: &str = "Gameweaver Woven";
const DESCRIPTION: &str = "Runs and manages Gameweaver game servers on this host.";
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
const START_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// How long Windows waits for Woven at a host shutdown: game servers get their graceful stop
/// within [`super::HOST_SHUTDOWN_DEADLINE`], which must stay below this.
const PRESHUTDOWN_TIMEOUT: Duration = Duration::from_secs(180);
const _: () = assert!(super::HOST_SHUTDOWN_DEADLINE.as_secs() < PRESHUTDOWN_TIMEOUT.as_secs());

/// `FILE_GENERIC_READ | FILE_GENERIC_EXECUTE`: Woven reads its config but cannot change it.
const READ_EXECUTE: &str = "0x1200a9";
/// Modify without `WRITE_DAC` and `WRITE_OWNER`, for state, logs and the update spool.
const MODIFY: &str = "0x1301bf";

/// The context `run` resolved, handed to the service main function on the SCM's thread.
static PENDING: Mutex<Option<RunContext>> = Mutex::new(None);

/// Run as the `GameweaverWoven` service. Blocks until the SCM stops it.
pub fn run(context: RunContext) -> anyhow::Result<()> {
    if let Ok(mut pending) = PENDING.lock() {
        *pending = Some(context);
    }
    match windows_ffi::run_dispatcher(SERVICE_NAME, service_main) {
        Ok(()) => Ok(()),
        Err(windows_service::Error::Winapi(error))
            if error.raw_os_error() == Some(NOT_STARTED_BY_SCM) =>
        {
            bail!(
                "`gw-woven run` is started by the Windows service manager; use `gw-woven run --console` in a terminal"
            )
        }
        Err(error) => Err(error).context("cannot connect to the service manager"),
    }
}

fn service_main(_arguments: Vec<OsString>) {
    let Some(context) = PENDING.lock().ok().and_then(|mut pending| pending.take()) else {
        tracing::error!("service started without a run context");
        return;
    };
    let stop = CancellationToken::new();
    let host_shutdown = CancellationToken::new();
    let on_stop = stop.clone();
    let (shutdown_stop, on_host_shutdown) = (stop.clone(), host_shutdown.clone());
    let handle = match windows_ffi::register_stop_handler(
        SERVICE_NAME,
        move || on_stop.cancel(),
        move || {
            on_host_shutdown.cancel();
            shutdown_stop.cancel();
        },
    ) {
        Ok(handle) => handle,
        Err(error) => {
            tracing::error!(%error, "cannot register the service control handler");
            return;
        }
    };
    let sink = ScmSink::new(handle);
    let woven = match Woven::new(context.paths, context.config, context.principal) {
        Ok(woven) => woven
            .with_native_runtime()
            .with_host_shutdown(host_shutdown.clone()),
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "cannot prepare Woven");
            sink.report(Phase::Stopped { failed: true });
            return;
        }
    };
    let host = ServiceHost::new(stop, false).with_host_shutdown(host_shutdown);
    if let Err(error) = host.run(woven, &sink) {
        tracing::error!(error = %format!("{error:#}"), "Woven stopped with an error");
    }
}

/// Reports phases to the SCM. Pending phases carry an increasing checkpoint and a wait hint; a
/// failed stop carries a service-specific exit code so the recovery actions restart Woven.
struct ScmSink {
    handle: ServiceStatusHandle,
    checkpoint: AtomicU32,
}

impl ScmSink {
    fn new(handle: ServiceStatusHandle) -> Self {
        Self {
            handle,
            checkpoint: AtomicU32::new(0),
        }
    }
}

impl StatusSink for ScmSink {
    fn report(&self, phase: Phase) {
        let (state, accept, wait_hint, exit_code) = match phase {
            Phase::StartPending => (
                ServiceState::StartPending,
                ServiceControlAccept::empty(),
                START_WAIT_HINT,
                ServiceExitCode::Win32(0),
            ),
            Phase::Running => (
                ServiceState::Running,
                // Pre-shutdown excludes the plain shutdown notice: game servers are stopped
                // while the host still runs.
                ServiceControlAccept::STOP | ServiceControlAccept::PRESHUTDOWN,
                Duration::ZERO,
                ServiceExitCode::Win32(0),
            ),
            Phase::StopPending => (
                ServiceState::StopPending,
                ServiceControlAccept::empty(),
                STOP_WAIT_HINT,
                ServiceExitCode::Win32(0),
            ),
            Phase::Stopped { failed } => (
                ServiceState::Stopped,
                ServiceControlAccept::empty(),
                Duration::ZERO,
                if failed {
                    ServiceExitCode::ServiceSpecific(1)
                } else {
                    ServiceExitCode::Win32(0)
                },
            ),
        };
        let checkpoint = if wait_hint.is_zero() {
            0
        } else {
            self.checkpoint.fetch_add(1, Ordering::Relaxed) + 1
        };
        let status = ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code,
            checkpoint,
            wait_hint,
            process_id: None,
        };
        if let Err(error) = self.handle.set_service_status(status) {
            tracing::warn!(%error, ?phase, "cannot report the service status");
        }
    }
}

/// The `service` subcommands.
pub fn manage(action: Action) -> anyhow::Result<()> {
    match action {
        Action::Install => install(),
        Action::Uninstall => uninstall(),
        Action::Start => start(),
        Action::Stop => stop(),
        Action::Status => status(),
        Action::Prepare => prepare(),
    }
}

/// `service prepare`: lays out the directories the game and `SteamCMD` accounts reach and
/// stores their passwords, read from standard input (game account first, then `SteamCMD`).
/// The installer creates the accounts before this runs; the passwords never leave this process.
///
/// Runs before `service install`, so a registered service always has its passwords and an
/// install that stopped halfway is recognized by the missing service.
fn prepare() -> anyhow::Result<()> {
    use crate::runtime::isolation::{
        GAME_ACCOUNT, GameCredential, IsolationConfig, IsolationMode, STEAM_ACCOUNT,
        WindowsAccounts, prepare_layout, prepare_steam_layout,
    };

    let paths = WovenPaths::platform_default()?;
    secure_data_dirs(&paths)?;
    let config = crate::config::WovenConfig::load(&paths, false)?;
    if config.runtime.isolation != IsolationMode::Dedicated {
        println!("game isolation is off; no account directories to prepare");
        return Ok(());
    }
    let isolation = IsolationConfig::from_woven(&paths, &config);
    let woven_sid = windows_acl::woven_service_sid();
    let game_sid = WindowsAccounts::sid(GAME_ACCOUNT)?;
    let steam_sid = WindowsAccounts::sid(STEAM_ACCOUNT).ok();
    let mut input = std::io::stdin().lock();
    let game_password = read_secret_line(&mut input)?;
    let steam_password = steam_sid
        .as_ref()
        .map(|_| read_secret_line(&mut input))
        .transpose()?;
    prepare_layout(&isolation, &game_sid, &woven_sid)?;
    GameCredential::store(
        &isolation.state_dir,
        GAME_ACCOUNT,
        &game_password,
        &woven_sid,
    )?;
    if let (Some(steam_sid), Some(password)) = (&steam_sid, &steam_password) {
        prepare_steam_layout(&isolation, &game_sid, &woven_sid, steam_sid)?;
        GameCredential::store(&isolation.state_dir, STEAM_ACCOUNT, password, &woven_sid)?;
    }
    println!("prepared the game account directories and stored the account passwords");
    Ok(())
}

/// One non-empty line of standard input without its line ending. Windows PowerShell can send a
/// byte order mark before the first line; stored as part of a password it breaks every logon.
fn read_secret_line(
    input: &mut impl std::io::BufRead,
) -> anyhow::Result<zeroize::Zeroizing<String>> {
    let mut line = zeroize::Zeroizing::new(String::new());
    input
        .read_line(&mut line)
        .context("cannot read a password from standard input")?;
    let trimmed = line
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    anyhow::ensure!(!trimmed.is_empty(), "a password line is empty or missing");
    Ok(zeroize::Zeroizing::new(trimmed))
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

fn install() -> anyhow::Result<()> {
    let paths = WovenPaths::platform_default()?;
    let exe = super::current_exe()?;
    let manager = manager(ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
    if manager
        .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
        .is_ok()
    {
        bail!("the {SERVICE_NAME} service already exists; run `gw-woven service uninstall` first");
    }
    secure_data_dirs(&paths)?;
    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.clone(),
        launch_arguments: vec![OsString::from("run")],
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
    println!("data directory: {}", data_root(&paths)?.display());
    if !in_program_files(&exe) {
        println!(
            "warning: {} is outside Program Files; make sure only administrators can write its directory",
            exe.display()
        );
    }
    Ok(())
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
        .set_preshutdown_timeout(PRESHUTDOWN_TIMEOUT)
        .context("cannot set the pre-shutdown timeout")?;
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
    // A start or run failure reports a service-specific exit code rather than crashing; this
    // makes those failures trigger the recovery actions too.
    service
        .set_failure_actions_on_non_crash_failures(true)
        .context("cannot enable recovery for non-crash failures")
}

fn uninstall() -> anyhow::Result<()> {
    let service = open(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE)?;
    if service.query_status()?.current_state != ServiceState::Stopped {
        stop_and_wait(&service)?;
    }
    service.delete().context("cannot delete the service")?;
    drop(service);
    println!("uninstalled {SERVICE_NAME}; the data directory and the host identity were kept");
    Ok(())
}

fn start() -> anyhow::Result<()> {
    let service = open(ServiceAccess::START | ServiceAccess::QUERY_STATUS)?;
    service
        .start::<&OsStr>(&[])
        .context("cannot start the service")?;
    let started = Instant::now();
    loop {
        let state = service.query_status()?.current_state;
        match state {
            ServiceState::Running => {
                println!("{SERVICE_NAME} is running");
                return Ok(());
            }
            ServiceState::Stopped => bail!(
                "{SERVICE_NAME} stopped during start-up; see the log directory for the reason"
            ),
            _ if started.elapsed() > START_TIMEOUT => {
                bail!(
                    "{SERVICE_NAME} did not reach Running within {} s",
                    START_TIMEOUT.as_secs()
                )
            }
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

fn in_program_files(exe: &Path) -> bool {
    ["ProgramFiles", "ProgramW6432"]
        .iter()
        .filter_map(std::env::var_os)
        .any(|dir| exe.starts_with(dir))
}

/// The directory Woven stages updates in, at the path the update helper reads.
fn update_spool(root: &Path) -> PathBuf {
    root.join("updates")
}

fn data_root(paths: &WovenPaths) -> anyhow::Result<&Path> {
    paths
        .config_file
        .parent()
        .context("the config file has no parent directory")
}

/// Create and lock down `%ProgramData%\Gameweaver\Woven`:
///
/// - the root: SYSTEM and Administrators full control, Woven read and execute, so the config
///   stays read-only for Woven
/// - `state`, `logs` and `updates`: Woven may also modify, but not change permissions
///
/// Every directory gets Administrators as owner and a protected DACL. A directory that already
/// exists must not be a link and must be owned by SYSTEM, Administrators or `TrustedInstaller`;
/// any user can create folders under `%ProgramData%`, so a pre-created directory owned by
/// someone else could still be changed by them.
fn secure_data_dirs(paths: &WovenPaths) -> anyhow::Result<()> {
    let root = data_root(paths)?;
    let parent = root.parent().context("the data directory has no parent")?;
    let trusted = AccessSet::new([windows_acl::service_sid("TrustedInstaller")]);
    let service = windows_acl::woven_service_sid();
    let dir_sddl = |woven: &str| {
        format!("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;{woven};;;{service})")
    };
    ensure_trusted_dir(parent, &trusted, None)?;
    ensure_trusted_dir(root, &trusted, Some(&dir_sddl(READ_EXECUTE)))?;
    ensure_trusted_dir(&paths.state_dir, &trusted, Some(&dir_sddl(MODIFY)))?;
    if let Some(logs) = &paths.log_dir {
        ensure_trusted_dir(logs, &trusted, Some(&dir_sddl(MODIFY)))?;
    }
    ensure_trusted_dir(&update_spool(root), &trusted, Some(&dir_sddl(MODIFY)))?;
    if paths.config_file.exists() {
        let config = &paths.config_file;
        let handle = windows_acl::open_object(config, SecurityAccess::DaclAndOwner)
            .with_context(|| format!("cannot open {}", config.display()))?;
        require_trusted_owner(&handle, config, &trusted)?;
        keystore_windows_ffi::apply(
            &handle,
            &format!("O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;{READ_EXECUTE};;;{service})"),
        )
        .with_context(|| format!("cannot set permissions on {}", config.display()))?;
    }
    Ok(())
}

fn ensure_trusted_dir(path: &Path, trusted: &AccessSet, sddl: Option<&str>) -> anyhow::Result<()> {
    let created = match std::fs::create_dir(path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => {
            return Err(error).with_context(|| format!("cannot create {}", path.display()));
        }
    };
    let access = if sddl.is_some() {
        SecurityAccess::DaclAndOwner
    } else {
        SecurityAccess::Read
    };
    let handle = windows_acl::open_dir(path, access)
        .with_context(|| format!("cannot open {}", path.display()))?;
    if !created {
        require_trusted_owner(&handle, path, trusted)?;
    }
    if let Some(sddl) = sddl {
        keystore_windows_ffi::apply(&handle, sddl)
            .with_context(|| format!("cannot set permissions on {}", path.display()))?;
    }
    Ok(())
}

fn require_trusted_owner(
    handle: &std::fs::File,
    path: &Path,
    trusted: &AccessSet,
) -> anyhow::Result<()> {
    let info = keystore_windows_ffi::query(handle)
        .with_context(|| format!("cannot read the permissions of {}", path.display()))?;
    match info.owner.as_deref() {
        Some(owner) if trusted.contains(owner) => Ok(()),
        owner => bail!(
            "{} already exists and is owned by {}, not by SYSTEM or Administrators; remove it or take ownership as an administrator, then retry",
            path.display(),
            owner.unwrap_or("nobody")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test services carry this prefix and nothing else does, so leftovers can be deleted.
    const TEST_SERVICE_PREFIX: &str = "GameweaverTest-Woven-";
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
    fn the_secured_spool_is_the_one_the_update_helper_reads() {
        use gw_update_helper::HelperComponent;
        use gw_update_helper::layout::Layout;

        let paths = WovenPaths::platform_default().unwrap();
        assert_eq!(
            update_spool(data_root(&paths).unwrap()),
            Layout::platform_default(HelperComponent::Woven).spool_dir
        );
    }

    #[test]
    fn secret_lines_lose_their_line_ending_and_a_byte_order_mark() {
        let mut input = "\u{feff}first\r\nsecond\n\n".as_bytes();
        assert_eq!(*read_secret_line(&mut input).unwrap(), "first");
        assert_eq!(*read_secret_line(&mut input).unwrap(), "second");
        assert!(read_secret_line(&mut input).is_err());
    }
}
