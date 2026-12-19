#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

// Manual check of a real SteamCMD install through the host's isolation, run as Woven's
// account on a prepared host. Variables:
//   GW_STEAM_CHECK_SERVERS   servers_root (default /srv/gameweaver-woven/servers)
//   GW_STEAM_CHECK_STATE     a Woven-writable directory for woven.db (required)
//   GW_STEAM_CHECK_WOVEN     Windows: the Woven root holding `steam` (default the parent of STATE)
//   GW_STEAM_CHECK_APP       app id (default 1007, an anonymous download of a few MB)
//   GW_STEAM_CHECK_USER      Steam account name; absent means anonymous
//   GW_STEAM_CHECK_SECRET    file holding the Steam password (read once, never printed)
//   GW_STEAM_CHECK_CODE      file the owner writes a Steam Guard code into when asked
//   GW_STEAM_CHECK_VALIDATE  `1` adds validate
//   GW_STEAM_CHECK_SIDS      Windows: `game;woven;steam` SIDs; applies the layout DACLs first
// Prints PROGRESS lines, then RESULT <build> <removed links> or ERROR <code>.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::command::Sensitive;
use gw_protocol::steam::{GuardMode, SteamLogin, SteamSource};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::bootstrap::{Bootstrap, ValveDownload};
use super::runner::{IsolatedSteam, RunEvents, Runner};
use super::{SteamInstaller, SteamJob, SteamLayout};
use crate::keystore::Principal;
use crate::runtime::Runtime;
use crate::runtime::fake::FakeRuntime;
use crate::runtime::isolation::{IsolationConfig, IsolationLauncher, IsolationMode};
use crate::state::StateStore;

struct Console {
    code_file: Option<PathBuf>,
    cancel: CancellationToken,
}

impl RunEvents for Console {
    fn progress<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
        message: &'a str,
    ) -> BoxFuture<'a, ()> {
        println!("PROGRESS {phase} {percent:?} {message}");
        Box::pin(async {})
    }

    fn guard_code(&self) -> BoxFuture<'_, Option<Sensitive<String>>> {
        Box::pin(async move {
            let file = self.code_file.clone()?;
            println!("GUARD write the code into {}", file.display());
            loop {
                if let Ok(text) = std::fs::read_to_string(&file) {
                    let code = text.trim().to_owned();
                    if !code.is_empty() {
                        let _ = std::fs::remove_file(&file);
                        return Some(Sensitive::new(code));
                    }
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
    }

    fn cancelled(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.cancel.cancelled())
    }

    fn touch(&self) {}
}

#[tokio::test]
#[ignore = "owner check: needs the SteamCMD account, its units or folders, and the network"]
async fn owner_check_install() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let state_dir = PathBuf::from(var("GW_STEAM_CHECK_STATE").expect("GW_STEAM_CHECK_STATE"));
    let servers_root = PathBuf::from(
        var("GW_STEAM_CHECK_SERVERS").unwrap_or_else(|| "/srv/gameweaver-woven/servers".into()),
    );
    let woven_root = var("GW_STEAM_CHECK_WOVEN")
        .map_or_else(|| state_dir.parent().unwrap().to_path_buf(), PathBuf::from);
    let config = IsolationConfig {
        mode: IsolationMode::Dedicated,
        servers_root,
        backups_root: woven_root.join("backups"),
        state_dir: state_dir.clone(),
        runtime_dir: PathBuf::from(crate::runtime::isolation::LINUX_RUNTIME_DIR),
        secret_dir: PathBuf::from(crate::runtime::isolation::LINUX_SECRET_DIR),
        woven_root,
        shim_source: PathBuf::new(),
    };
    #[cfg(windows)]
    if let Some(sids) = var("GW_STEAM_CHECK_SIDS") {
        let sids: Vec<&str> = sids.split(';').collect();
        crate::runtime::isolation::prepare_layout(&config, sids[0], sids[1]).unwrap();
        crate::runtime::isolation::prepare_steam_layout(&config, sids[0], sids[1], sids[2])
            .unwrap();
        println!("LAYOUT prepared");
    }
    let state = StateStore::open(&state_dir.join("steam-check"), Principal::CurrentUser)
        .await
        .unwrap();
    let launcher = IsolationLauncher::new(config.clone()).unwrap();
    let layout = SteamLayout::for_host(&config);
    let bootstrap = Bootstrap::new(
        layout.clone(),
        state.settings.clone(),
        Arc::new(ValveDownload),
    );
    let runner = Runner::new(layout, Arc::new(IsolatedSteam(launcher)));
    let installer = SteamInstaller::new(
        Arc::new(FakeRuntime::new()) as Arc<dyn Runtime>,
        state,
        Arc::new(crate::install::IsolatedEnv::new(config)),
        bootstrap,
        runner,
    );
    let login = match var("GW_STEAM_CHECK_USER") {
        None => SteamLogin::Anonymous,
        Some(username) => {
            let file = var("GW_STEAM_CHECK_SECRET").expect("GW_STEAM_CHECK_SECRET");
            let password = std::fs::read_to_string(file).unwrap().trim_end().to_owned();
            SteamLogin::Account {
                account_id: Uuid::nil(),
                username,
                password: Sensitive::new(password),
                guard_mode: GuardMode::Mobile,
            }
        }
    };
    let server_id = Uuid::new_v4();
    println!("SERVER {server_id}");
    let job = SteamJob {
        server_id,
        game_id: "owner-check".to_owned(),
        source: SteamSource {
            app_id: var("GW_STEAM_CHECK_APP").map_or(1007, |v| v.parse().unwrap()),
            login,
            branch: None,
            definition: None,
            size_estimate_bytes: None,
        },
        branch: None,
        validate: var("GW_STEAM_CHECK_VALIDATE").as_deref() == Some("1"),
    };
    let events = Console {
        code_file: var("GW_STEAM_CHECK_CODE").map(PathBuf::from),
        cancel: CancellationToken::new(),
    };
    match installer.install(&job, &events).await {
        Ok(done) => println!("RESULT {} {}", done.build_version, done.removed_links),
        Err(error) => println!("ERROR {} {error}", error.code()),
    }
}
