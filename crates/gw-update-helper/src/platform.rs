//! The privileged effects of an update, behind a trait so the apply, rollback and recover
//! logic is tested without privileges: stopping and starting the component, the package
//! manager, installers and the Windows helper service. The OS implementations are
//! [`SystemdPlatform`] (Linux) and `ScmPlatform` (Windows).

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gw_update::Version;

/// A failed privileged operation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PlatformError(pub String);

impl PlatformError {
    /// An error with `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Name and version a package file declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageMeta {
    /// Package name.
    pub name: String,
    /// Version, mapped to semver (`~` pre-release separators become `-`, the revision is
    /// dropped).
    pub version: Version,
}

/// Privileged operations on the component.
pub trait Platform: Send + Sync {
    /// Stops the component's unit or service and waits until it stopped. Never touches game
    /// server units or shim jobs.
    fn stop_component(&self) -> Result<(), PlatformError>;
    /// Starts the component (no-op when it runs).
    fn start_component(&self) -> Result<(), PlatformError>;
    /// Whether the component's process runs.
    fn component_running(&self) -> Result<bool, PlatformError>;
    /// The installed version, from the installed binary's `version` subcommand.
    fn installed_version(&self) -> Result<Version, PlatformError>;
    /// Installs packages in one package manager call (`dpkg -i`, `rpm -U`); `downgrade`
    /// allows an older version (`rpm -U --oldpackage`).
    fn install_packages(&self, packages: &[&Path], downgrade: bool) -> Result<(), PlatformError>;
    /// Name and version declared by a package file.
    fn package_metadata(&self, package: &Path) -> Result<PackageMeta, PlatformError>;
    /// Version of the installed package `name`, or `None` when it is not installed.
    fn installed_package_version(&self, name: &str) -> Result<Option<Version>, PlatformError>;
    /// Runs a verified installer with `args`, `TMP` and `TEMP` set to `temp_dir`.
    fn run_installer(
        &self,
        installer: &Path,
        args: &[&str],
        temp_dir: &Path,
    ) -> Result<(), PlatformError>;
    /// Windows: installs the helper exe as `UpdateHelper\bin\<version>\` and repoints the
    /// helper service at it.
    fn install_helper(&self, exe: &Path, version: &Version) -> Result<(), PlatformError>;
}

/// Runs `command` with stdout and stderr discarded, killing it after `timeout`.
pub fn run_bounded(
    mut command: Command,
    timeout: Duration,
    what: &str,
) -> Result<(), PlatformError> {
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|e| PlatformError::new(format!("starting {what} failed: {e}")))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(PlatformError::new(format!("{what} failed: {status}")));
            }
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PlatformError::new(format!("{what} did not finish in time")));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                return Err(PlatformError::new(format!(
                    "waiting for {what} failed: {e}"
                )));
            }
        }
    }
}

/// Runs `command` and returns its stdout, bounded by `timeout`.
pub fn output_bounded(
    mut command: Command,
    timeout: Duration,
    what: &str,
) -> Result<String, PlatformError> {
    use std::io::Read;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|e| PlatformError::new(format!("starting {what} failed: {e}")))?;
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(out) = stdout.as_mut() {
            let _ = out.take(64 * 1024).read_to_string(&mut text);
        }
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PlatformError::new(format!("{what} did not finish in time")));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                return Err(PlatformError::new(format!(
                    "waiting for {what} failed: {e}"
                )));
            }
        }
    };
    let text = reader
        .join()
        .map_err(|_| PlatformError::new(format!("reading {what} failed")))?;
    if !status.success() {
        return Err(PlatformError::new(format!("{what} failed: {status}")));
    }
    Ok(text)
}

/// Parses `gw-x 1.2.3` (the `version` subcommand's output).
pub fn parse_version_output(text: &str) -> Option<Version> {
    let line = text.lines().next()?;
    let word = line.split_whitespace().nth(1)?;
    let version = Version::parse(word).ok()?;
    version.build.is_empty().then_some(version)
}

/// The installed version from `<binary> version`, with a cleared environment.
pub fn version_from_binary(binary: &Path) -> Result<Version, PlatformError> {
    let mut command = Command::new(binary);
    command.arg("version").env_clear();
    let text = output_bounded(command, Duration::from_secs(30), "the version query")?;
    parse_version_output(&text)
        .ok_or_else(|| PlatformError::new(format!("{} reported no version", binary.display())))
}

/// Maps a deb or rpm version (`1.3.0~rc.1-1`) to semver (`1.3.0-rc.1`).
pub fn package_version(text: &str) -> Option<Version> {
    let text = text.trim();
    let text = text.split_once(':').map_or(text, |(_, rest)| rest);
    let upstream = text.rsplit_once('-').map_or(text, |(up, _)| up);
    Version::parse(&upstream.replace('~', "-")).ok()
}

/// Whether the staged helper package must be part of the transaction: only when it is newer
/// than the installed one. rpm 6 refuses to reinstall an installed version and a package
/// manager call must never downgrade the helper, which both components share.
pub fn helper_package_needed(installed: Option<&Version>, staged: &Version) -> bool {
    installed.is_none_or(|installed| staged > installed)
}

/// Whether `rpm` gets `--nosignature`: never. Release rpm packages are to be GPG-signed by the
/// release pipeline, so rpm keeps checking signatures; develop snapshots are unsigned and rpm 6
/// refuses them for a helper update.
pub const RPM_SKIP_SIGNATURE_CHECK: bool = false;

/// Arguments of `rpm` for installing packages (before the package paths).
pub fn rpm_install_args(downgrade: bool) -> Vec<&'static str> {
    let mut args = vec!["-U"];
    if downgrade {
        args.push("--oldpackage");
    }
    if RPM_SKIP_SIGNATURE_CHECK {
        args.push("--nosignature");
    }
    args
}

#[cfg(unix)]
pub use linux::SystemdPlatform;

#[cfg(unix)]
mod linux {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use gw_update::{InstallKind, Version};

    use super::{
        PackageMeta, Platform, PlatformError, output_bounded, package_version, rpm_install_args,
        run_bounded, version_from_binary,
    };
    use crate::request::HelperComponent;

    const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
    const UNIT_TIMEOUT: Duration = Duration::from_secs(180);
    const PACKAGE_TIMEOUT: Duration = Duration::from_mins(30);

    fn program(name: &str) -> Result<PathBuf, PlatformError> {
        ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
            .iter()
            .map(|dir| Path::new(dir).join(name))
            .find(|p| p.is_file())
            .ok_or_else(|| PlatformError::new(format!("{name} was not found")))
    }

    fn command(name: &str) -> Result<Command, PlatformError> {
        let mut command = Command::new(program(name)?);
        command.env_clear().env("PATH", PATH).env("LANG", "C");
        Ok(command)
    }

    /// systemd units and the package manager.
    pub struct SystemdPlatform {
        component: HelperComponent,
        kind: InstallKind,
        version_binary: PathBuf,
    }

    impl SystemdPlatform {
        /// For `component` installed as `kind`.
        pub fn new(component: HelperComponent, kind: InstallKind, version_binary: PathBuf) -> Self {
            Self {
                component,
                kind,
                version_binary,
            }
        }

        fn systemctl(&self, verb: &str) -> Result<(), PlatformError> {
            let mut cmd = command("systemctl")?;
            cmd.arg(verb).arg(self.component.unit());
            run_bounded(cmd, UNIT_TIMEOUT, &format!("systemctl {verb}"))
        }
    }

    impl Platform for SystemdPlatform {
        fn stop_component(&self) -> Result<(), PlatformError> {
            self.systemctl("stop")
        }

        fn start_component(&self) -> Result<(), PlatformError> {
            self.systemctl("start")
        }

        fn component_running(&self) -> Result<bool, PlatformError> {
            let mut cmd = command("systemctl")?;
            cmd.args(["is-active", "--quiet"])
                .arg(self.component.unit());
            Ok(run_bounded(cmd, UNIT_TIMEOUT, "systemctl is-active").is_ok())
        }

        fn installed_version(&self) -> Result<Version, PlatformError> {
            version_from_binary(&self.version_binary)
        }

        fn install_packages(
            &self,
            packages: &[&Path],
            downgrade: bool,
        ) -> Result<(), PlatformError> {
            let mut cmd = match self.kind {
                InstallKind::Deb => {
                    let mut cmd = command("dpkg")?;
                    cmd.env("DEBIAN_FRONTEND", "noninteractive").arg("-i");
                    cmd
                }
                InstallKind::Rpm => {
                    let mut cmd = command("rpm")?;
                    cmd.args(rpm_install_args(downgrade));
                    cmd
                }
                _ => return Err(PlatformError::new("not a package install")),
            };
            cmd.args(packages);
            run_bounded(cmd, PACKAGE_TIMEOUT, "the package manager")
        }

        fn package_metadata(&self, package: &Path) -> Result<PackageMeta, PlatformError> {
            let mut cmd = match self.kind {
                InstallKind::Deb => {
                    let mut cmd = command("dpkg-deb")?;
                    cmd.arg("-f").arg(package).args(["Package", "Version"]);
                    cmd
                }
                InstallKind::Rpm => {
                    let mut cmd = command("rpm")?;
                    cmd.args(["-qp", "--qf", "Package: %{NAME}\\nVersion: %{VERSION}\\n"])
                        .arg(package);
                    cmd
                }
                _ => return Err(PlatformError::new("not a package install")),
            };
            cmd.current_dir("/");
            let text = output_bounded(cmd, Duration::from_secs(60), "the package query")?;
            let field = |key: &str| {
                text.lines()
                    .find_map(|l| l.strip_prefix(key))
                    .map(str::trim)
                    .map(str::to_owned)
            };
            let name = field("Package:").ok_or_else(|| PlatformError::new("no package name"))?;
            let version = field("Version:")
                .and_then(|v| package_version(&v))
                .ok_or_else(|| PlatformError::new("no package version"))?;
            Ok(PackageMeta { name, version })
        }

        fn installed_package_version(&self, name: &str) -> Result<Option<Version>, PlatformError> {
            let mut cmd = match self.kind {
                InstallKind::Deb => {
                    let mut cmd = command("dpkg-query")?;
                    cmd.args(["-W", "-f=${db:Status-Status} ${Version}\\n"]);
                    cmd
                }
                InstallKind::Rpm => {
                    let mut cmd = command("rpm")?;
                    cmd.args(["-q", "--qf", "installed %{VERSION}\\n"]);
                    cmd
                }
                _ => return Err(PlatformError::new("not a package install")),
            };
            cmd.arg(name).current_dir("/");
            // A package that is not installed makes both tools exit non-zero.
            let Ok(text) = output_bounded(cmd, Duration::from_secs(60), "the package query") else {
                return Ok(None);
            };
            Ok(text
                .lines()
                .next()
                .and_then(|l| l.strip_prefix("installed "))
                .and_then(package_version))
        }

        fn run_installer(&self, _: &Path, _: &[&str], _: &Path) -> Result<(), PlatformError> {
            Err(PlatformError::new("installers are not used on Linux"))
        }

        fn install_helper(&self, _: &Path, _: &Version) -> Result<(), PlatformError> {
            Err(PlatformError::new(
                "the helper is versioned on Windows only",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_output_and_package_versions_parse() {
        assert_eq!(
            parse_version_output("gw-server 1.3.0\n"),
            Some(Version::new(1, 3, 0))
        );
        assert_eq!(parse_version_output("gw-woven\n"), None);
        assert_eq!(parse_version_output("gw-woven 1.3.0+abc\n"), None);
        assert_eq!(package_version("1.3.0"), Some(Version::new(1, 3, 0)));
        assert_eq!(package_version("1.3.0-1"), Some(Version::new(1, 3, 0)));
        assert_eq!(
            package_version("1:1.3.0~rc.1-2"),
            Version::parse("1.3.0-rc.1").ok()
        );
        assert_eq!(package_version("garbage"), None);
    }

    #[test]
    fn helper_package_is_installed_only_when_newer() {
        let pkg = |text: &str| package_version(text).unwrap();
        let installed = pkg("1.3.0-1");
        assert!(helper_package_needed(None, &installed));
        assert!(!helper_package_needed(Some(&installed), &pkg("1.3.0-1")));
        assert!(!helper_package_needed(Some(&installed), &pkg("1.2.9-1")));
        assert!(helper_package_needed(Some(&installed), &pkg("1.3.1-1")));
        // `~rc` sorts before the release in rpm and deb, as the semver pre-release does.
        assert!(helper_package_needed(
            Some(&installed),
            &pkg("1.4.0~rc.1-1")
        ));
        assert!(!helper_package_needed(
            Some(&installed),
            &pkg("1.3.0~rc.1-1")
        ));
        let rc = pkg("1.4.0~rc.1-1");
        assert!(helper_package_needed(Some(&rc), &pkg("1.4.0-1")));
        assert!(!helper_package_needed(Some(&pkg("1.4.0-1")), &rc));
        assert!(helper_package_needed(
            Some(&pkg("1.4.0~rc.2-1")),
            &pkg("1.4.0~rc.10-1")
        ));
    }

    #[test]
    fn rpm_arguments_allow_downgrades_only_when_asked() {
        assert_eq!(rpm_install_args(false)[0], "-U");
        assert!(!rpm_install_args(false).contains(&"--oldpackage"));
        assert!(rpm_install_args(true).contains(&"--oldpackage"));
        assert_eq!(
            rpm_install_args(false).contains(&"--nosignature"),
            RPM_SKIP_SIGNATURE_CHECK
        );
    }

    #[test]
    fn bounded_commands_report_failure_and_timeouts() {
        #[cfg(windows)]
        let (ok, fail, slow) = (
            ["cmd.exe", "/C", "exit 0"],
            ["cmd.exe", "/C", "exit 3"],
            ["cmd.exe", "/C", "ping -n 30 127.0.0.1"],
        );
        #[cfg(unix)]
        let (ok, fail, slow) = (
            ["sh", "-c", "exit 0"],
            ["sh", "-c", "exit 3"],
            ["sh", "-c", "sleep 30"],
        );
        let cmd = |args: [&str; 3]| {
            let mut c = Command::new(args[0]);
            c.args(&args[1..]);
            c
        };
        assert!(run_bounded(cmd(ok), Duration::from_secs(20), "ok").is_ok());
        assert!(run_bounded(cmd(fail), Duration::from_secs(20), "fail").is_err());
        let err = run_bounded(cmd(slow), Duration::from_millis(300), "slow").unwrap_err();
        assert!(err.0.contains("in time"), "{err}");
    }
    /// Real `dpkg` or `rpm` with throwaway `gameweaver-server` and helper packages. Needs root
    /// and a host without Gameweaver; the owner check script builds the packages and sets
    /// `GW_REAL_PKG_KIND` (deb or rpm), `GW_REAL_PKG_OLD`, `GW_REAL_PKG_NEW` and
    /// `GW_REAL_PKG_HELPER`.
    #[cfg(unix)]
    #[test]
    #[ignore = "needs root and real package files"]
    fn real_package_manager_installs_together_and_downgrades_only_the_component() {
        use crate::request::HelperComponent;
        use gw_update::InstallKind;

        let var = |name: &str| std::path::PathBuf::from(std::env::var_os(name).unwrap());
        let kind = match std::env::var("GW_REAL_PKG_KIND").unwrap().as_str() {
            "deb" => InstallKind::Deb,
            "rpm" => InstallKind::Rpm,
            other => panic!("unknown kind {other}"),
        };
        let (old, new, helper) = (
            var("GW_REAL_PKG_OLD"),
            var("GW_REAL_PKG_NEW"),
            var("GW_REAL_PKG_HELPER"),
        );
        let platform = SystemdPlatform::new(
            HelperComponent::Server,
            kind,
            std::path::PathBuf::from("/usr/bin/gw-server"),
        );
        let meta = platform.package_metadata(&new).unwrap();
        assert_eq!(meta.name, "gameweaver-server");
        assert_eq!(meta.version, Version::new(1, 3, 0));
        platform.install_packages(&[&old], false).unwrap();
        assert_eq!(platform.installed_version().unwrap(), Version::new(1, 2, 0));
        platform.install_packages(&[&new, &helper], false).unwrap();
        assert_eq!(platform.installed_version().unwrap(), Version::new(1, 3, 0));
        platform.install_packages(&[&old], true).unwrap();
        assert_eq!(platform.installed_version().unwrap(), Version::new(1, 2, 0));
        let helper_meta = platform.package_metadata(&helper).unwrap();
        assert_eq!(helper_meta.name, crate::request::HELPER_PACKAGE);
    }
}
