#![allow(clippy::unwrap_used)]

use gw_protocol::steam::GuardMode;

use super::*;
use crate::steamcmd::fake::{APP, CODE, Events, FakeSteam, PASSWORD};

struct Setup {
    _tmp: tempfile::TempDir,
    runner: Runner,
    fake: Arc<FakeSteam>,
    layout: SteamLayout,
    install_dir: PathBuf,
}

fn setup(scenario: &'static str) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let layout = SteamLayout::under(tmp.path());
    std::fs::create_dir_all(&layout.runscripts).unwrap();
    let install_dir = tmp.path().join("servers").join("one");
    std::fs::create_dir_all(&install_dir).unwrap();
    let fake = Arc::new(FakeSteam::new(scenario, tmp.path()));
    let runner = Runner::new(layout.clone(), Arc::clone(&fake) as Arc<dyn SteamLauncher>);
    Setup {
        _tmp: tmp,
        runner,
        fake,
        layout,
        install_dir,
    }
}

fn account() -> SteamLogin {
    SteamLogin::Account {
        account_id: Uuid::parse_str("4ab0c92f-e353-4d23-9a97-0f2881ff3097").unwrap(),
        username: "steamuser".to_owned(),
        password: Sensitive::new(PASSWORD.to_owned()),
        guard_mode: GuardMode::Mobile,
    }
}

fn spec(setup: &Setup, login: SteamLogin) -> RunSpec {
    RunSpec {
        app_id: APP,
        login,
        branch: None,
        validate: false,
        install_dir: setup.install_dir.clone(),
    }
}

fn runscripts_left(setup: &Setup) -> usize {
    std::fs::read_dir(&setup.layout.runscripts).unwrap().count()
}

#[tokio::test]
async fn a_successful_run_reports_progress_and_deletes_its_runscript() {
    let setup = setup("success");
    let events = Events::default();
    let report = setup
        .runner
        .run(&spec(&setup, SteamLogin::Anonymous), &events)
        .await
        .unwrap();
    assert!(report.success_line);
    let progress = events.progress.lock().unwrap().clone();
    assert_eq!(progress[0].0, "downloading");
    assert_eq!(progress[0].1, Some(42));
    assert!(
        progress
            .iter()
            .any(|(p, pct, _)| p == "verifying" && *pct == Some(99))
    );
    assert_eq!(runscripts_left(&setup), 0);

    let asked = setup.fake.asked.lock().unwrap();
    let task = &asked[0];
    assert_eq!(task.program, setup.layout.program("anonymous"));
    assert_eq!(task.cwd, setup.layout.home("anonymous"));
    assert_eq!(task.args[0], "+runscript");
    assert!(Path::new(&task.args[1]).starts_with(&setup.layout.runscripts));
}

#[tokio::test]
async fn failures_map_to_stable_codes_and_still_delete_the_runscript() {
    for (scenario, code) in [
        ("disk", "disk_full"),
        ("interrupted", "steam_update_interrupted"),
        ("exit", "steamcmd_failed"),
    ] {
        let setup = setup(scenario);
        let events = Events::default();
        let error = setup
            .runner
            .run(&spec(&setup, SteamLogin::Anonymous), &events)
            .await
            .unwrap_err();
        assert_eq!(error.code(), code, "{scenario}: {error}");
        assert_eq!(runscripts_left(&setup), 0, "{scenario}");
        if scenario == "exit" {
            assert_eq!(error, SteamError::Exited("exit code 7".to_owned()));
        }
    }
}

#[derive(Clone, Default)]
struct LogBuffer(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_guard_prompt_waits_for_the_relayed_code_and_credentials_stay_out_of_argv_and_env() {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let setup = setup("guard");
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let events = Arc::new(Events {
        codes: tokio::sync::Mutex::new(Some(rx)),
        ..Events::default()
    });
    let run = {
        let runner = setup.runner.clone();
        let spec = spec(&setup, account());
        let events = Arc::clone(&events);
        tokio::spawn(async move { runner.run(&spec, &*events).await })
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !events.phases().iter().any(|p| p == "awaiting_steam_guard") {
        assert!(Instant::now() < deadline, "no guard prompt");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!run.is_finished(), "the run must wait for the code");
    tx.send(Sensitive::new(CODE.to_owned())).await.unwrap();
    let report = tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(report.success_line);
    assert!(events.phases().contains(&"logging_in".to_owned()));
    assert_eq!(runscripts_left(&setup), 0);

    let asked = setup.fake.asked.lock().unwrap();
    let task = &asked[0];
    let home = setup.layout.home("4ab0c92f-e353-4d23-9a97-0f2881ff3097");
    assert_eq!(task.env.get("HOME").map(PathBuf::from), Some(home.clone()));
    assert_eq!(task.cwd, home);
    for text in task
        .args
        .iter()
        .chain(task.env.values())
        .chain(task.env.keys())
    {
        assert!(!text.contains(PASSWORD), "{text}");
        assert!(!text.contains("steamuser"), "{text}");
    }
    for (_, _, message) in events.progress.lock().unwrap().iter() {
        assert!(!message.contains(CODE) && !message.contains(PASSWORD));
    }
    let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(
        !logged.contains(CODE) && !logged.contains(PASSWORD),
        "{logged}"
    );
}

#[tokio::test]
async fn an_unanswered_guard_prompt_times_out_and_anonymous_logins_never_wait() {
    let setup = setup("guard");
    let runner = setup
        .runner
        .clone()
        .with_guard_timeout(Duration::from_millis(300));
    let (_tx, rx) = tokio::sync::mpsc::channel(1);
    let events = Events {
        codes: tokio::sync::Mutex::new(Some(rx)),
        ..Events::default()
    };
    let error = runner
        .run(&spec(&setup, account()), &events)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "steam_guard_timeout");
    assert_eq!(runscripts_left(&setup), 0);

    let events = Events::default();
    let error = setup
        .runner
        .run(&spec(&setup, SteamLogin::Anonymous), &events)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "steam_login_failed");
}

#[tokio::test]
async fn a_cancelled_run_is_killed() {
    let setup = setup("guard");
    let events = Events::default();
    events.cancel.cancel();
    let error = setup
        .runner
        .run(&spec(&setup, account()), &events)
        .await
        .unwrap_err();
    assert_eq!(error, SteamError::Cancelled);
    assert_eq!(runscripts_left(&setup), 0);
}

#[test]
fn runscripts_quote_values_and_refuse_ones_that_could_break_out() {
    let base = RunSpec {
        app_id: APP,
        login: SteamLogin::Anonymous,
        branch: Some("public-test".to_owned()),
        validate: true,
        install_dir: PathBuf::from("/srv/a b"),
    };
    let text = render_runscript(&base).unwrap();
    assert_eq!(
        text.as_str(),
        "@ShutdownOnFailedCommand 1\nforce_install_dir \"/srv/a b\"\nlogin anonymous\napp_info_update 1\napp_update 740 -beta public-test validate\nquit\n"
    );
    let with_account = RunSpec {
        login: account(),
        branch: None,
        validate: false,
        ..base.clone()
    };
    let text = render_runscript(&with_account).unwrap();
    assert!(text.contains(&format!("login steamuser \"{PASSWORD}\"\n")));
    assert!(text.contains("app_update 740\n"));

    for bad in [
        RunSpec {
            install_dir: PathBuf::from("/srv/a\"\nquit"),
            ..base.clone()
        },
        RunSpec {
            branch: Some("x\nlogin".to_owned()),
            ..base.clone()
        },
        RunSpec {
            app_id: 0,
            ..base.clone()
        },
        RunSpec {
            login: SteamLogin::Account {
                account_id: Uuid::nil(),
                username: "steamuser".to_owned(),
                password: Sensitive::new("a\"b".to_owned()),
                guard_mode: GuardMode::None,
            },
            ..base.clone()
        },
    ] {
        assert!(render_runscript(&bad).is_err());
    }
}

#[test]
fn lines_split_on_any_line_end_and_keep_the_prompt() {
    let mut buffer = LineBuffer::default();
    assert_eq!(buffer.push(b"one\r\ntwo\rthr"), vec!["one", "two"]);
    assert_eq!(buffer.partial(), "thr");
    assert_eq!(buffer.push(b"ee\nSteam Guard code:"), vec!["three"]);
    assert!(is_guard_prompt(&buffer.partial()));
    buffer.clear_partial();
    assert_eq!(buffer.finish(), None);
    let long = vec![b'x'; MAX_LINE * 2];
    buffer.push(&long);
    assert_eq!(buffer.finish().unwrap().len(), MAX_LINE);
}
