//! A fake `SteamCMD` for tests: this test binary, started with `GW_FAKE_STEAMCMD` naming a
//! scenario, prints recorded-style output and exits. [`FakeSteam`] records the task the
//! runner asks for and starts the fake as Woven's own account instead.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use gw_protocol::command::Sensitive;
use tokio_util::sync::CancellationToken;

use super::runner::{RunEvents, SteamLauncher};
use crate::runtime::isolation::{
    IsolationConfig, IsolationError, IsolationLauncher, IsolationMode, RunAs,
    STEAM_INSTALL_DIR_ENV, TaskChild, TaskSpec,
};

pub(crate) const APP: u32 = 740;
pub(crate) const PASSWORD: &str = "placeholder-value";
pub(crate) const CODE: &str = "F4K3C";
pub(crate) const BUILD: &str = "18234567";

#[test]
fn fake_steamcmd() {
    let Ok(scenario) = std::env::var("GW_FAKE_STEAMCMD") else {
        return;
    };
    let script = std::env::var("GW_FAKE_RUNSCRIPT")
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let install = std::env::var(STEAM_INSTALL_DIR_ENV).map(PathBuf::from);
    let mut out = std::io::stdout();
    let quit = |out: &mut std::io::Stdout, code: i32| -> ! {
        out.flush().unwrap();
        std::process::exit(code)
    };
    if !script.contains(&format!("app_update {APP}")) || !script.ends_with("quit\n") {
        println!("FAKE: no runscript");
        quit(&mut out, 90);
    }
    let installed = |out: &mut std::io::Stdout| {
        if let Ok(dir) = &install {
            write_manifest(dir);
        }
        println!("Success! App '{APP}' fully installed.");
        quit(out, 0)
    };
    match scenario.as_str() {
        "success" => {
            println!("Update state (0x61) downloading, progress: 42.50 (500 / 1000)");
            println!("Update state (0x81) verifying update, progress: 99.00 (990 / 1000)");
            installed(&mut out);
        }
        "disk" => {
            eprintln!("Error! App '{APP}' state is 0x202 after update job.");
            quit(&mut out, 0);
        }
        "interrupted" => {
            println!("Error! App '{APP}' state is 0x602 after update job.");
            quit(&mut out, 8);
        }
        // Interrupted on the first run, installed on the next.
        "flaky" => {
            let marker = install.as_ref().unwrap().join("flaky.marker");
            if marker.exists() {
                installed(&mut out);
            }
            std::fs::write(&marker, b"1").unwrap();
            println!("Error! App '{APP}' state is 0x602 after update job.");
            quit(&mut out, 8);
        }
        "plant" => {
            let dir = install.as_ref().unwrap();
            write_manifest(dir);
            std::fs::write(dir.join("a.txt"), b"a").unwrap();
            std::fs::hard_link(dir.join("a.txt"), dir.join("b.txt")).unwrap();
            installed(&mut out);
        }
        "no_manifest" => {
            println!("Success! App '{APP}' fully installed.");
            quit(&mut out, 0);
        }
        "exit" => quit(&mut out, 7),
        "guard" => {
            print!("Logging in user 'steamuser' to Steam Public...\nSteam Guard code:");
            out.flush().unwrap();
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line).unwrap();
            if line.trim() == CODE {
                println!("OK");
                installed(&mut out);
            }
            println!("FAILED (Invalid Login Auth Code)");
            quit(&mut out, 5);
        }
        _ => quit(&mut out, 91),
    }
}

fn write_manifest(dir: &Path) {
    let apps = dir.join("steamapps");
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::write(
        apps.join(format!("appmanifest_{APP}.acf")),
        format!("\"AppState\"\n{{\n\t\"appid\"\t\t\"{APP}\"\n\t\"buildid\"\t\t\"{BUILD}\"\n}}\n"),
    )
    .unwrap();
}

/// Records the task the runner asks for, then runs the fake instead.
pub(crate) struct FakeSteam {
    launcher: IsolationLauncher,
    scenario: &'static str,
    cwd: PathBuf,
    pub(crate) asked: Mutex<Vec<TaskSpec>>,
}

impl FakeSteam {
    /// A fake playing `scenario`, started from `cwd`.
    pub(crate) fn new(scenario: &'static str, cwd: &Path) -> Self {
        let config = IsolationConfig {
            mode: IsolationMode::None,
            servers_root: cwd.join("servers"),
            backups_root: cwd.join("backups"),
            state_dir: cwd.join("state"),
            runtime_dir: cwd.join("run"),
            secret_dir: cwd.join("secret"),
            woven_root: cwd.to_path_buf(),
            shim_source: PathBuf::new(),
        };
        Self {
            launcher: IsolationLauncher::new(config).unwrap(),
            scenario,
            cwd: cwd.to_path_buf(),
            asked: Mutex::new(Vec::new()),
        }
    }
}

impl SteamLauncher for FakeSteam {
    fn spawn(&self, spec: TaskSpec) -> BoxFuture<'_, Result<TaskChild, IsolationError>> {
        Box::pin(async move {
            let mut fake = TaskSpec::new(std::env::current_exe().unwrap(), &self.cwd);
            fake.args = [
                "--exact",
                "steamcmd::fake::fake_steamcmd",
                "--nocapture",
                "--test-threads=1",
            ]
            .map(str::to_owned)
            .to_vec();
            fake.env = platform_env();
            fake.env
                .insert("GW_FAKE_STEAMCMD".to_owned(), self.scenario.to_owned());
            fake.env
                .insert("GW_FAKE_RUNSCRIPT".to_owned(), spec.args[1].clone());
            if let Some(dir) = spec.env.get(STEAM_INSTALL_DIR_ENV) {
                fake.env
                    .insert(STEAM_INSTALL_DIR_ENV.to_owned(), dir.clone());
            }
            fake.stdin = spec.stdin;
            self.asked.lock().unwrap().push(spec);
            self.launcher.run_task(fake, RunAs::Woven).await
        })
    }
}

#[cfg(windows)]
fn platform_env() -> BTreeMap<String, String> {
    crate::runtime::isolation::windows_shim_env(|name| std::env::var(name).ok())
}

#[cfg(unix)]
fn platform_env() -> BTreeMap<String, String> {
    BTreeMap::new()
}

/// [`RunEvents`] that record progress and hand out codes from a channel.
#[derive(Default)]
pub(crate) struct Events {
    pub(crate) progress: Mutex<Vec<(String, Option<u8>, String)>>,
    pub(crate) codes: tokio::sync::Mutex<Option<tokio::sync::mpsc::Receiver<Sensitive<String>>>>,
    pub(crate) cancel: CancellationToken,
}

impl Events {
    /// The phases reported so far.
    pub(crate) fn phases(&self) -> Vec<String> {
        self.progress
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _, _)| p.clone())
            .collect()
    }
}

impl RunEvents for Events {
    fn progress<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
        message: &'a str,
    ) -> BoxFuture<'a, ()> {
        self.progress
            .lock()
            .unwrap()
            .push((phase.to_owned(), percent, message.to_owned()));
        Box::pin(async {})
    }

    fn guard_code(&self) -> BoxFuture<'_, Option<Sensitive<String>>> {
        Box::pin(async move {
            let mut codes = self.codes.lock().await;
            if let Some(rx) = codes.as_mut() {
                tokio::select! {
                    code = rx.recv() => code,
                    () = self.cancel.cancelled() => None,
                }
            } else {
                self.cancel.cancelled().await;
                None
            }
        })
    }

    fn cancelled(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.cancel.cancelled())
    }

    fn touch(&self) {}
}
