//! The Windows helper service: one demand-start `LocalSystem` service per component
//! (`GameweaverUpdateServer`, `GameweaverUpdateWoven`) whose DACL lets only the component's
//! service SID start it and query its status. SYSTEM and Administrators get full control.
//!
//! The DACL is applied with `%SystemRoot%\System32\sc.exe sdset` (argument list, no shell)
//! rather than FFI; service hosting goes through `gw_common::service`. The helper runs from
//! `<install>\UpdateHelper\bin\<version>\` and deletes the other version dirs on start, so an
//! installer can add a new version and repoint the service while the old one runs.
//!
//! SID, SDDL and version-dir helpers build on every OS so they are unit-tested everywhere.

use std::fs;
use std::io;
use std::path::Path;

use gw_common::hash::{HashAlgorithm, Hasher};

/// `NT AUTHORITY\SYSTEM`.
pub const SYSTEM_SID: &str = "S-1-5-18";
/// `BUILTIN\Administrators`.
pub const ADMINISTRATORS_SID: &str = "S-1-5-32-544";
/// Every service access right (`SERVICE_ALL_ACCESS`) in SDDL form.
const SERVICE_ALL: &str = "CCDCLCSWRPWPDTLOCRSDRCWDWO";
/// `SERVICE_QUERY_STATUS` (`LC`) and `SERVICE_START` (`RP`).
const SERVICE_QUERY_AND_START: &str = "LCRP";

/// SID of the virtual account `NT SERVICE\<name>`: `S-1-5-80-` followed by the SHA-1 of the
/// upper-cased UTF-16LE service name as five little-endian `u32`s.
pub fn service_sid(name: &str) -> String {
    let bytes: Vec<u8> = name
        .to_uppercase()
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut hasher = Hasher::new(HashAlgorithm::Sha1);
    hasher.update(&bytes);
    let digest = hasher.finalize();
    let parts: Vec<String> = digest
        .as_bytes()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk).to_string())
        .collect();
    format!("S-1-5-80-{}", parts.join("-"))
}

fn is_sid(text: &str) -> bool {
    let mut parts = text.split('-');
    parts.next() == Some("S")
        && parts.next() == Some("1")
        && text.split('-').count() >= 4
        && parts.all(|p| !p.is_empty() && p.len() <= 10 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The helper service DACL: full control for SYSTEM and Administrators, query status and
/// start for the component's service SID, nothing for anyone else. `None` for a malformed SID
/// (so nothing can be injected into the SDDL).
pub fn service_sddl(component_sid: &str) -> Option<String> {
    is_sid(component_sid).then(|| {
        format!(
            "D:(A;;{SERVICE_ALL};;;SY)(A;;{SERVICE_ALL};;;BA)(A;;{SERVICE_QUERY_AND_START};;;{component_sid})"
        )
    })
}

/// Owner Administrators and a protected, inherited DACL for SYSTEM and Administrators only:
/// the state root, the work dirs and the status dir.
pub fn admin_dir_sddl() -> String {
    "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)".to_owned()
}

/// The status file: SYSTEM and Administrators full control, read for the component's service
/// SID.
pub fn status_file_sddl(component_sid: &str) -> String {
    let sid = if is_sid(component_sid) {
        component_sid
    } else {
        SYSTEM_SID
    };
    format!("O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{sid})")
}

/// Deletes every version dir under `bin_dir` except `keep`. A dir still in use (its helper is
/// running) fails to delete and is retried on the next start. Returns the names removed.
pub fn remove_other_versions(bin_dir: &Path, keep: &str) -> io::Result<Vec<String>> {
    let mut removed = Vec::new();
    for entry in fs::read_dir(bin_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == keep {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        let result = if meta.file_type().is_symlink() || !meta.is_dir() {
            // A link is removed as a link, never followed.
            fs::remove_file(entry.path()).or_else(|_| fs::remove_dir(entry.path()))
        } else {
            fs::remove_dir_all(entry.path())
        };
        if result.is_ok() {
            removed.push(name);
        }
    }
    Ok(removed)
}

#[cfg(windows)]
pub use scm::{ScmPlatform, host, install, uninstall};

#[cfg(windows)]
mod scm {
    use std::ffi::{OsStr, OsString};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use windows_service::service::{
        ServiceAccess, ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceInfo,
        ServiceStartType, ServiceState, ServiceType,
    };
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

    use super::{service_sddl, service_sid};
    use crate::platform::{Platform, PlatformError, run_bounded, version_from_binary};
    use crate::request::HelperComponent;

    const SERVICE_MISSING: i32 = 1060;
    const STOP_TIMEOUT: Duration = Duration::from_secs(120);
    const INSTALLER_TIMEOUT: Duration = Duration::from_mins(30);

    fn system32(program: &str) -> PathBuf {
        std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
            .join("System32")
            .join(program)
    }

    fn manager(access: ServiceManagerAccess) -> Result<ServiceManager, PlatformError> {
        ServiceManager::local_computer(None::<&str>, access)
            .map_err(|e| PlatformError::new(format!("cannot open the service manager: {e}")))
    }

    fn helper_info(component: HelperComponent, exe: &Path) -> ServiceInfo {
        ServiceInfo {
            name: OsString::from(component.helper_service()),
            display_name: OsString::from(format!("Gameweaver update helper ({component})")),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::OnDemand,
            error_control: ServiceErrorControl::Normal,
            executable_path: exe.to_path_buf(),
            launch_arguments: vec![
                "run".into(),
                "--component".into(),
                component.as_str().into(),
            ],
            dependencies: Vec::new(),
            account_name: None,
            account_password: None,
        }
    }

    fn apply_dacl(component: HelperComponent) -> Result<(), PlatformError> {
        let sddl = service_sddl(&service_sid(component.windows_service()))
            .ok_or_else(|| PlatformError::new("the component service SID is malformed"))?;
        let status = Command::new(system32("sc.exe"))
            .arg("sdset")
            .arg(component.helper_service())
            .arg(&sddl)
            .stdout(Stdio::null())
            .status()
            .map_err(|e| PlatformError::new(format!("running sc.exe failed: {e}")))?;
        if !status.success() {
            return Err(PlatformError::new(format!("sc.exe sdset failed: {status}")));
        }
        Ok(())
    }

    /// `service install --component`: registers (or repoints) the helper service at this
    /// executable and applies its DACL.
    pub fn install(component: HelperComponent) -> Result<(), PlatformError> {
        let exe = std::env::current_exe()
            .map_err(|e| PlatformError::new(format!("cannot find this executable: {e}")))?;
        let info = helper_info(component, &exe);
        let manager =
            manager(ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
        if let Ok(service) =
            manager.open_service(component.helper_service(), ServiceAccess::CHANGE_CONFIG)
        {
            service
                .change_config(&info)
                .map_err(|e| PlatformError::new(format!("cannot update the service: {e}")))?;
        } else {
            let service = manager
                .create_service(&info, ServiceAccess::CHANGE_CONFIG)
                .map_err(|e| PlatformError::new(format!("cannot create the service: {e}")))?;
            let _ = service.set_description(
                "Applies Gameweaver updates and rollbacks on request of the component service.",
            );
        }
        apply_dacl(component)?;
        println!(
            "{} points at {} and only NT SERVICE\\{} may start it",
            component.helper_service(),
            exe.display(),
            component.windows_service()
        );
        Ok(())
    }

    /// `service uninstall --component`.
    pub fn uninstall(component: HelperComponent) -> Result<(), PlatformError> {
        let manager = manager(ServiceManagerAccess::CONNECT)?;
        let service = manager
            .open_service(component.helper_service(), ServiceAccess::DELETE)
            .map_err(|e| PlatformError::new(format!("cannot open the service: {e}")))?;
        service
            .delete()
            .map_err(|e| PlatformError::new(format!("cannot delete the service: {e}")))
    }

    type Job = Box<dyn FnOnce(Arc<AtomicBool>) -> i32 + Send>;
    static JOB: Mutex<Option<(String, Job)>> = Mutex::new(None);

    /// Runs `job` as the SCM service `name`. Start arguments the SCM passes are ignored:
    /// the helper takes nothing from its caller. Fails with error 1063 when the process was
    /// not started by the SCM.
    pub fn host(name: &str, job: Job) -> Result<(), PlatformError> {
        if let Ok(mut slot) = JOB.lock() {
            *slot = Some((name.to_owned(), job));
        }
        gw_common::service::run_dispatcher(name, service_main).map_err(|e| {
            PlatformError::new(format!(
                "not started by the service manager (use --console to run in a terminal): {e}"
            ))
        })
    }

    fn service_main(_ignored_start_arguments: Vec<OsString>) {
        let Some((name, job)) = JOB.lock().ok().and_then(|mut slot| slot.take()) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let on_stop = Arc::clone(&cancel);
        let Ok(handle) = gw_common::service::register_stop_handler(&name, move || {
            on_stop.store(true, Ordering::SeqCst);
        }) else {
            return;
        };
        let ok = ServiceExitCode::Win32(0);
        let _ = handle.set_service_status(gw_common::service::simple_status(
            ServiceState::Running,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            ok,
        ));
        let code = job(cancel);
        let exit = if code == 0 {
            ok
        } else {
            ServiceExitCode::ServiceSpecific(u32::try_from(code).unwrap_or(1))
        };
        let _ = handle.set_service_status(gw_common::service::simple_status(
            ServiceState::Stopped,
            ServiceControlAccept::empty(),
            exit,
        ));
    }

    /// The SCM and installers on Windows.
    pub struct ScmPlatform {
        component: HelperComponent,
        install_dir: PathBuf,
        version_binary: PathBuf,
    }

    impl ScmPlatform {
        /// For `component` installed in `install_dir`.
        pub fn new(
            component: HelperComponent,
            install_dir: PathBuf,
            version_binary: PathBuf,
        ) -> Self {
            Self {
                component,
                install_dir,
                version_binary,
            }
        }

        fn service(
            &self,
            access: ServiceAccess,
        ) -> Result<windows_service::service::Service, PlatformError> {
            manager(ServiceManagerAccess::CONNECT)?
                .open_service(self.component.windows_service(), access)
                .map_err(|e| match &e {
                    windows_service::Error::Winapi(io)
                        if io.raw_os_error() == Some(SERVICE_MISSING) =>
                    {
                        PlatformError::new(format!(
                            "{} is not installed",
                            self.component.windows_service()
                        ))
                    }
                    _ => PlatformError::new(format!(
                        "cannot open {}: {e}",
                        self.component.windows_service()
                    )),
                })
        }
    }

    impl Platform for ScmPlatform {
        fn stop_component(&self) -> Result<(), PlatformError> {
            let service = self.service(ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)?;
            let state = |s: &windows_service::service::Service| {
                s.query_status()
                    .map(|st| st.current_state)
                    .map_err(|e| PlatformError::new(e.to_string()))
            };
            if state(&service)? == ServiceState::Stopped {
                return Ok(());
            }
            let _ = service.stop();
            let started = Instant::now();
            while state(&service)? != ServiceState::Stopped {
                if started.elapsed() > STOP_TIMEOUT {
                    return Err(PlatformError::new("the service did not stop in time"));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Ok(())
        }

        fn start_component(&self) -> Result<(), PlatformError> {
            let service = self.service(ServiceAccess::START | ServiceAccess::QUERY_STATUS)?;
            let current = service
                .query_status()
                .map_err(|e| PlatformError::new(e.to_string()))?
                .current_state;
            if matches!(current, ServiceState::Running | ServiceState::StartPending) {
                return Ok(());
            }
            service
                .start::<&OsStr>(&[])
                .map_err(|e| PlatformError::new(format!("cannot start the service: {e}")))
        }

        fn component_running(&self) -> Result<bool, PlatformError> {
            let service = self.service(ServiceAccess::QUERY_STATUS)?;
            let state = service
                .query_status()
                .map_err(|e| PlatformError::new(e.to_string()))?
                .current_state;
            Ok(!matches!(
                state,
                ServiceState::Stopped | ServiceState::StopPending
            ))
        }

        fn installed_version(&self) -> Result<gw_update::Version, PlatformError> {
            version_from_binary(&self.version_binary)
        }

        fn install_packages(
            &self,
            _packages: &[&Path],
            _downgrade: bool,
        ) -> Result<(), PlatformError> {
            Err(PlatformError::new("packages are not used on Windows"))
        }

        fn package_metadata(
            &self,
            _package: &Path,
        ) -> Result<crate::platform::PackageMeta, PlatformError> {
            Err(PlatformError::new("packages are not used on Windows"))
        }

        fn installed_package_version(
            &self,
            _name: &str,
        ) -> Result<Option<gw_update::Version>, PlatformError> {
            Err(PlatformError::new("packages are not used on Windows"))
        }

        fn run_installer(
            &self,
            installer: &Path,
            args: &[&str],
            temp_dir: &Path,
        ) -> Result<(), PlatformError> {
            let mut command = Command::new(installer);
            command
                .args(args)
                .env("TMP", temp_dir)
                .env("TEMP", temp_dir)
                .current_dir(temp_dir)
                .stdin(Stdio::null());
            run_bounded(command, INSTALLER_TIMEOUT, "the installer")
        }

        fn install_helper(
            &self,
            exe: &Path,
            version: &gw_update::Version,
        ) -> Result<(), PlatformError> {
            let dir = self
                .install_dir
                .join("UpdateHelper")
                .join("bin")
                .join(version.to_string());
            std::fs::create_dir_all(&dir)
                .map_err(|e| PlatformError::new(format!("creating {}: {e}", dir.display())))?;
            let dest = dir.join("gw-update-helper.exe");
            let temp = dir.join("gw-update-helper.exe.gw-new");
            std::fs::copy(exe, &temp)
                .and_then(|_| std::fs::rename(&temp, &dest))
                .map_err(|e| PlatformError::new(format!("installing the helper: {e}")))?;
            let service = manager(ServiceManagerAccess::CONNECT)?
                .open_service(
                    self.component.helper_service(),
                    ServiceAccess::CHANGE_CONFIG,
                )
                .map_err(|e| PlatformError::new(format!("cannot open the helper service: {e}")))?;
            service
                .change_config(&helper_info(self.component, &dest))
                .map_err(|e| PlatformError::new(format!("cannot repoint the helper service: {e}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_sids_match_known_values() {
        assert_eq!(
            service_sid("TrustedInstaller"),
            "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
        );
        // From the elevated spike run in ADR 0003 (W9).
        assert_eq!(
            service_sid("GwSpikeServer"),
            "S-1-5-80-2881830061-4236649473-1711568484-159197214-2011992033"
        );
    }

    #[test]
    fn service_dacl_grants_only_query_and_start_to_the_component() {
        let sid = service_sid("GameweaverServer");
        assert_eq!(
            service_sddl(&sid).unwrap(),
            format!(
                "D:(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;LCRP;;;{sid})"
            )
        );
        for bad in [
            "",
            "WD",
            "S-1-5",
            "S-1-5-80-1)(A;;GA;;;WD",
            "S-1-5-x-1",
            "s-1-5-18-1",
        ] {
            assert_eq!(service_sddl(bad), None, "{bad}");
        }
    }

    #[test]
    fn status_file_is_readable_by_the_component_only() {
        let sid = service_sid("GameweaverWoven");
        let sddl = status_file_sddl(&sid);
        assert_eq!(
            sddl,
            format!("O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{sid})")
        );
        assert!(!sddl.contains(&service_sid("GameweaverServer")));
        assert!(!status_file_sddl("WD)(A;;FA;;;WD").contains("WD"));
        assert_eq!(admin_dir_sddl(), "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    }

    #[test]
    fn other_version_dirs_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        for v in ["1.2.0", "1.3.0", "1.4.0"] {
            fs::create_dir(dir.path().join(v)).unwrap();
            fs::write(dir.path().join(v).join("gw-update-helper.exe"), v).unwrap();
        }
        let mut removed = remove_other_versions(dir.path(), "1.3.0").unwrap();
        removed.sort();
        assert_eq!(removed, ["1.2.0", "1.4.0"]);
        assert!(
            dir.path()
                .join("1.3.0")
                .join("gw-update-helper.exe")
                .is_file()
        );
    }
}
