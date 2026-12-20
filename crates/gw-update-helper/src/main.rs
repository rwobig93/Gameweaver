//! `gw-update-helper`: the privileged update helper.
//!
//! - `run --component server|woven`: one run (Linux: `ExecStart` of
//!   `gameweaver-update@<component>.service`; Windows: the helper service's binary path).
//! - `service install|uninstall --component server|woven` (Windows): registers or removes the
//!   helper service and applies its DACL.
//! - `seed-package --component server|woven --package FILE (--sums FILE | --bundle-manifest
//!   FILE) [--signature FILE]` (root or an elevated administrator): verifies the installed
//!   package against its signed listing and caches it as the rollback source of the next update.
//! - `version`.
//!
//! The component is the only input of `run`. Start arguments the Windows service manager passes
//! are ignored, and nothing is read from the environment.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::{Parser, Subcommand};
use gw_update_helper::request::HEALTH_TIMEOUT_BOUNDS;
use gw_update_helper::seed::{SeedProof, SeedRequest};
use gw_update_helper::{Helper, HelperComponent};

#[derive(Parser)]
#[command(name = "gw-update-helper", disable_version_flag = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Recover an interrupted attempt, or apply or roll back what the component requested.
    Run {
        /// `server` or `woven`.
        #[arg(long, value_parser = parse_component)]
        component: HelperComponent,
        /// Default health timeout in seconds when the request names none.
        #[arg(long)]
        health_timeout_secs: Option<u64>,
        /// Windows: run in this terminal instead of under the service manager.
        #[arg(long)]
        console: bool,
    },
    /// Windows helper service management (elevated).
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Verify the installed package (deb, rpm or NSIS installer) against the release's signed
    /// SHA256SUMS or the server's signed Woven bundle manifest and keep it as the rollback
    /// source of the next update.
    SeedPackage {
        /// `server` or `woven`.
        #[arg(long, value_parser = parse_component)]
        component: HelperComponent,
        /// The installed package file.
        #[arg(long)]
        package: PathBuf,
        /// The release's SHA256SUMS.
        #[arg(
            long,
            required_unless_present = "bundle_manifest",
            conflicts_with = "bundle_manifest"
        )]
        sums: Option<PathBuf>,
        /// Woven only: the server's woven-bundle.json.
        #[arg(long)]
        bundle_manifest: Option<PathBuf>,
        /// The signature; defaults to the listing's path with `.minisig2` appended.
        #[arg(long)]
        signature: Option<PathBuf>,
    },
    /// Print the version.
    Version,
}

#[derive(Clone, Copy, Subcommand)]
enum ServiceAction {
    /// Register the helper service for a component, or repoint it at this executable.
    Install {
        /// `server` or `woven`.
        #[arg(long, value_parser = parse_component)]
        component: HelperComponent,
    },
    /// Remove the helper service for a component.
    Uninstall {
        /// `server` or `woven`.
        #[arg(long, value_parser = parse_component)]
        component: HelperComponent,
    },
}

fn parse_component(text: &str) -> Result<HelperComponent, String> {
    HelperComponent::parse(text)
        .ok_or_else(|| format!("unknown component `{text}`; expected server or woven"))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Version => {
            println!("gw-update-helper {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::Run {
            component,
            health_timeout_secs,
            console,
        } => {
            let timeout = health_timeout_secs.map(|s| {
                let (low, high) = HEALTH_TIMEOUT_BOUNDS;
                Duration::from_secs(s).clamp(low, high)
            });
            exit(run(component, timeout, console))
        }
        Command::Service { action } => exit(service(action)),
        Command::SeedPackage {
            component,
            package,
            sums,
            bundle_manifest,
            signature,
        } => {
            let proof = match (sums, bundle_manifest) {
                (Some(path), _) => SeedProof::Sums(path),
                (None, Some(path)) => SeedProof::BundleManifest(path),
                (None, None) => return exit(Err("pass --sums or --bundle-manifest".into())),
            };
            exit(seed(
                component,
                &SeedRequest::new(package, proof, signature),
            ))
        }
    }
}

fn seed(component: HelperComponent, request: &SeedRequest) -> Result<i32, String> {
    #[cfg(unix)]
    if !rustix::process::geteuid().is_root() {
        return Err("seed-package needs root; run it with sudo".into());
    }
    let (config, securer, factory) = platform::setup(component, None)?;
    let cached = Helper::new(config, securer, factory, Arc::new(AtomicBool::new(false)))
        .seed(request)
        .map_err(|e| format!("nothing was cached: {e}"))?;
    println!(
        "cached the installed {} {} package ({}) as the rollback source of the next update",
        component.package(),
        cached.version,
        cached.path
    );
    Ok(0)
}

fn exit(result: Result<i32, String>) -> ExitCode {
    match result {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(message) => {
            eprintln!("gw-update-helper: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run_once(
    component: HelperComponent,
    timeout: Option<Duration>,
    cancel: Arc<AtomicBool>,
) -> Result<i32, String> {
    let (config, securer, factory) = platform::setup(component, timeout)?;
    let outcome = Helper::new(config, securer, factory, cancel)
        .run()
        .map_err(|e| e.to_string())?;
    if let gw_update_helper::RunOutcome::Refused(reason) = &outcome {
        eprintln!("gw-update-helper: refused: {reason}");
    }
    Ok(outcome.exit_code())
}

#[cfg(unix)]
fn run(
    component: HelperComponent,
    timeout: Option<Duration>,
    _console: bool,
) -> Result<i32, String> {
    run_once(component, timeout, Arc::new(AtomicBool::new(false)))
}

#[cfg(windows)]
fn run(
    component: HelperComponent,
    timeout: Option<Duration>,
    console: bool,
) -> Result<i32, String> {
    platform::remove_old_helper_versions();
    if console {
        return run_once(component, timeout, Arc::new(AtomicBool::new(false)));
    }
    gw_update_helper::service_windows::host(
        component.helper_service(),
        Box::new(move |cancel| match run_once(component, timeout, cancel) {
            Ok(code) => code,
            Err(message) => {
                eprintln!("gw-update-helper: {message}");
                1
            }
        }),
    )
    .map_err(|e| e.to_string())?;
    Ok(0)
}

#[cfg(unix)]
fn service(_action: ServiceAction) -> Result<i32, String> {
    Err("the helper service exists on Windows only; Linux uses gameweaver-update@.service".into())
}

#[cfg(windows)]
fn service(action: ServiceAction) -> Result<i32, String> {
    use gw_update_helper::service_windows::{install, uninstall};
    match action {
        ServiceAction::Install { component } => install(component),
        ServiceAction::Uninstall { component } => uninstall(component),
    }
    .map_err(|e| e.to_string())?;
    Ok(0)
}

#[cfg(unix)]
mod platform {
    use std::path::PathBuf;
    use std::time::Duration;

    use gw_common::fs_meta::FileOwner;
    use gw_update_helper::accounts;
    use gw_update_helper::health::Timing;
    use gw_update_helper::layout::{Layout, compiled_target};
    use gw_update_helper::platform::SystemdPlatform;
    use gw_update_helper::spool::{DEFAULT_MAX_FILE_BYTES, SpoolPolicy};
    use gw_update_helper::state::{Securer, SystemSecurer};
    use gw_update_helper::{Config, HelperComponent, PlatformFactory};

    pub(crate) fn setup(
        component: HelperComponent,
        timeout: Option<Duration>,
    ) -> Result<(Config, Box<dyn Securer>, PlatformFactory), String> {
        let account = accounts::lookup_user(component.account())?;
        let root = FileOwner::from_uid(0);
        let target = compiled_target().ok_or("this build has no release target")?;
        let config = Config {
            layout: Layout::platform_default(component),
            install_root: PathBuf::from("/"),
            target,
            spool_policy: SpoolPolicy {
                component_owner: FileOwner::from_uid(account.uid),
                system_owners: vec![root.clone()],
                extra_file_owners: Vec::new(),
                max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            },
            trusted_owners: vec![root],
            timing: Timing::with_health_timeout(
                timeout.unwrap_or(component.default_health_timeout()),
            ),
        };
        let securer = SystemSecurer::new(component).map_err(|e| e.to_string())?;
        let factory: PlatformFactory = Box::new(move |kind, install| {
            Box::new(SystemdPlatform::new(
                component,
                kind,
                install.version_binary.clone(),
            ))
        });
        Ok((config, Box::new(securer), factory))
    }
}

#[cfg(windows)]
mod platform {
    use std::time::Duration;

    use gw_common::fs_meta::FileOwner;
    use gw_update_helper::health::Timing;
    use gw_update_helper::layout::{Layout, compiled_target, windows_install_dir};
    use gw_update_helper::service_windows::{
        ADMINISTRATORS_SID, SYSTEM_SID, ScmPlatform, remove_other_versions, service_sid,
    };
    use gw_update_helper::spool::{DEFAULT_MAX_FILE_BYTES, SpoolPolicy};
    use gw_update_helper::state::{Securer, SystemSecurer};
    use gw_update_helper::{Config, HelperComponent, PlatformFactory};

    fn owner(sid: &str) -> Result<FileOwner, String> {
        FileOwner::from_sid(sid).map_err(|e| e.to_string())
    }

    pub(crate) fn setup(
        component: HelperComponent,
        timeout: Option<Duration>,
    ) -> Result<(Config, Box<dyn Securer>, PlatformFactory), String> {
        let admins = vec![owner(SYSTEM_SID)?, owner(ADMINISTRATORS_SID)?];
        let mut trusted = admins.clone();
        trusted.push(owner(&service_sid("TrustedInstaller"))?);
        let install_root = windows_install_dir(component);
        let target = compiled_target().ok_or("this build has no release target")?;
        let config = Config {
            layout: Layout::platform_default(component),
            install_root: install_root.clone(),
            target,
            spool_policy: SpoolPolicy {
                component_owner: owner(&service_sid(component.windows_service()))?,
                system_owners: admins.clone(),
                extra_file_owners: admins,
                max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            },
            trusted_owners: trusted,
            timing: Timing::with_health_timeout(
                timeout.unwrap_or(component.default_health_timeout()),
            ),
        };
        let securer = SystemSecurer::new(component).map_err(|e| e.to_string())?;
        let factory: PlatformFactory = Box::new(move |_kind, install| {
            Box::new(ScmPlatform::new(
                component,
                install_root.clone(),
                install.version_binary.clone(),
            ))
        });
        Ok((config, Box::new(securer), factory))
    }

    /// Deletes the other `UpdateHelper\bin\<version>` dirs when this exe runs from one; a dir
    /// whose helper still runs is retried on the next start.
    pub(crate) fn remove_old_helper_versions() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(version_dir) = exe.parent() else {
            return;
        };
        let Some(bin) = version_dir.parent() else {
            return;
        };
        let is_layout = bin
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("bin"))
            && bin
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|n| n.eq_ignore_ascii_case("UpdateHelper"));
        if let (true, Some(keep)) = (is_layout, version_dir.file_name()) {
            let _ = remove_other_versions(bin, &keep.to_string_lossy());
        }
    }
}
