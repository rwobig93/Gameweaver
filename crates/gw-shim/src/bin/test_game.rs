//! Test game for the shim's tests: echoes stdin commands, ticks, records graceful stops and
//! notices stdin end-of-file. Built only with the `test-game` feature.
//!
//! Commands on stdin: `echo <text>`, `err <text>`, `stop`, `exit <code>`, `spawn-child`.
//! Flags: `--tick-ms <n>`, `--exit-after-ms <n>`, `--exit-code <c>`, `--sleep`,
//! `--ignore-stop` (ignores stop signals and the `stop` command, and passes the flag to
//! children, so only a kill ends the tree), and on Windows
//! `--probe-pipe <name>`, which opens the pipe as the shim does and prints `opened` or
//! `error <code>` (the elevated pipe ACL check runs it as other accounts).
//! Files written in the working directory: `stop-count` (one line per graceful stop) and
//! `stdin-eof` when stdin closes.

use std::io::Write as _;
use std::process::ExitCode;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};

fn record_stop(how: &str) {
    println!("graceful stop: {how}");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("stop-count")
    {
        let _ = writeln!(file, "{how}");
    }
}

fn flag(args: &[String], name: &str) -> Option<u64> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let ignore_stop = args.iter().any(|a| a == "--ignore-stop");
    if args.iter().any(|a| a == "--sleep") {
        if ignore_stop {
            tokio::spawn(async {
                loop {
                    signals().await;
                }
            });
        }
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    }
    if let Some(name) = args
        .iter()
        .position(|a| a == "--probe-pipe")
        .and_then(|i| args.get(i + 1))
    {
        return probe_pipe(name);
    }
    println!("ready pid={}", std::process::id());
    let exit_code = flag(&args, "--exit-code").unwrap_or(0);
    if let Some(ms) = flag(&args, "--exit-after-ms") {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            println!("exiting with {exit_code}");
            std::process::exit(i32::try_from(exit_code).unwrap_or(1));
        });
    }
    if let Some(ms) = flag(&args, "--tick-ms") {
        tokio::spawn(async move {
            let mut n = 0_u64;
            loop {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                n += 1;
                println!("tick {n}");
            }
        });
    }
    tokio::spawn(async move {
        loop {
            signals().await;
            if !ignore_stop {
                std::process::exit(0);
            }
            println!("stop ignored");
        }
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut children = Vec::new();
    loop {
        let Ok(Some(line)) = lines.next_line().await else {
            let _ = std::fs::write("stdin-eof", b"eof");
            eprintln!("stdin closed");
            return ExitCode::from(3);
        };
        let (command, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        match command {
            "echo" => println!("echo {rest}"),
            "err" => eprintln!("err {rest}"),
            "stop" if ignore_stop => println!("stop ignored"),
            "stop" => {
                record_stop("stdin");
                return ExitCode::SUCCESS;
            }
            "exit" => return ExitCode::from(rest.parse::<u8>().unwrap_or(1)),
            "spawn-child" => match std::process::Command::new(&args[0])
                .arg("--sleep")
                .args(ignore_stop.then_some("--ignore-stop"))
                .spawn()
            {
                Ok(child) => {
                    println!("child pid={}", child.id());
                    children.push(child);
                }
                Err(error) => println!("child failed: {error}"),
            },
            other => println!("unknown {other}"),
        }
    }
}

#[cfg(unix)]
async fn signals() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = term.recv() => record_stop("signal term"),
        _ = int.recv() => record_stop("signal int"),
    }
}

#[cfg(windows)]
async fn signals() {
    use tokio::signal::windows;
    let (Ok(mut brk), Ok(mut c)) = (windows::ctrl_break(), windows::ctrl_c()) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = brk.recv() => record_stop("ctrl_break"),
        _ = c.recv() => record_stop("ctrl_c"),
    }
}

#[cfg(windows)]
fn probe_pipe(name: &str) -> ExitCode {
    match gw_shim::ffi_windows::open_pipe_client(name) {
        Ok(_) => {
            println!("opened");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!("error {}", error.raw_os_error().unwrap_or(-1));
            ExitCode::from(1)
        }
    }
}

#[cfg(not(windows))]
fn probe_pipe(_name: &str) -> ExitCode {
    println!("error -1");
    ExitCode::from(1)
}
