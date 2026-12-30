#![allow(clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::runtime::isolation::SteamFrameDecoder;

const SCRIPT: &str = "67e55044-10b1-426f-9247-bb680e5fe0c8.txt";

fn root_with(program: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("anonymous");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(tmp.path().join("runscripts")).unwrap();
    std::fs::write(tmp.path().join("runscripts").join(SCRIPT), "quit\n").unwrap();
    let path = home.join(SteamLayout::PROGRAM);
    std::fs::write(&path, program).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    tmp
}

fn request(install_dir: Option<PathBuf>) -> Vec<u8> {
    SteamTaskRequest {
        version: SteamTaskRequest::VERSION,
        home: "anonymous".to_owned(),
        runscript: SCRIPT.to_owned(),
        install_dir,
    }
    .encode()
}

async fn frames(stream: &mut tokio::net::UnixStream) -> Vec<SteamFrame> {
    let mut decoder = SteamFrameDecoder::default();
    let mut all = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.unwrap();
        if n == 0 {
            return all;
        }
        all.extend(decoder.push(&chunk[..n]).unwrap());
    }
}

fn output(frames: &[SteamFrame]) -> String {
    frames
        .iter()
        .filter_map(|f| match f {
            SteamFrame::Output(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_run_relays_stdin_and_output_and_ends_with_the_exit_status() {
    let tmp = root_with(
        "#!/bin/sh\necho \"args: $1 $2\"\necho \"home: $HOME\"\nprintf 'Steam Guard code:'\nread code\necho \"len: ${#code}\"\necho oops >&2\nexit 4\n",
    );
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let root = tmp.path().to_path_buf();
    let served = tokio::spawn(async move { serve(theirs, &root).await });
    ours.set_nonblocking(true).unwrap();
    let mut ours = tokio::net::UnixStream::from_std(ours).unwrap();
    ours.write_all(&request(None)).await.unwrap();
    ours.write_all(b"ABCDE\n").await.unwrap();
    let all = tokio::time::timeout(Duration::from_secs(30), frames(&mut ours))
        .await
        .unwrap();
    served.await.unwrap().unwrap();
    let text = output(&all);
    let script = tmp.path().join("runscripts").join(SCRIPT);
    assert!(
        text.contains(&format!("args: +runscript {}", script.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("home: {}", tmp.path().join("anonymous").display())),
        "{text}"
    );
    assert!(text.contains("len: 5"), "{text}");
    assert!(text.contains("oops"), "{text}");
    assert_eq!(
        all.last(),
        Some(&SteamFrame::Exit(TaskExit {
            code: Some(4),
            signal: None,
        }))
    );
}

#[tokio::test]
async fn a_good_run_publishes_the_steam_client_library_and_a_failed_one_does_not() {
    for (code, published) in [(7, false), (0, true)] {
        let program = format!(
            "#!/bin/sh\nmkdir linux64\nprintf '\\177ELF\\002new' > linux64/steamclient.so\nexit {code}\n"
        );
        let tmp = root_with(&program);
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let root = tmp.path().to_path_buf();
        let served = tokio::spawn(async move { serve(theirs, &root).await });
        ours.set_nonblocking(true).unwrap();
        let mut ours = tokio::net::UnixStream::from_std(ours).unwrap();
        ours.write_all(&request(None)).await.unwrap();
        let all = tokio::time::timeout(Duration::from_secs(30), frames(&mut ours))
            .await
            .unwrap();
        served.await.unwrap().unwrap();
        let exit = Some(code);
        assert_eq!(
            all.last(),
            Some(&SteamFrame::Exit(TaskExit {
                code: exit,
                signal: None
            }))
        );
        let copy = tmp.path().join("client/linux64/steamclient.so");
        assert_eq!(
            std::fs::read(copy).ok().is_some(),
            published,
            "{}",
            output(&all)
        );
    }
}

#[tokio::test]
async fn a_bad_request_is_answered_with_a_failure_frame() {
    let tmp = root_with("#!/bin/sh\nexit 0\n");
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let root = tmp.path().to_path_buf();
    let served = tokio::spawn(async move { serve(theirs, &root).await });
    ours.set_nonblocking(true).unwrap();
    let mut ours = tokio::net::UnixStream::from_std(ours).unwrap();
    ours.write_all(br#"{"version":1,"home":"../etc","runscript":"x.txt"}"#)
        .await
        .unwrap();
    ours.write_all(b"\n").await.unwrap();
    let all = tokio::time::timeout(Duration::from_secs(30), frames(&mut ours))
        .await
        .unwrap();
    assert!(served.await.unwrap().is_err());
    assert!(matches!(all.as_slice(), [SteamFrame::Failed(_)]));
}

#[tokio::test]
async fn closing_the_connection_kills_the_run() {
    let tmp = root_with("#!/bin/sh\nsleep 60\n");
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let root = tmp.path().to_path_buf();
    let served = tokio::spawn(async move { serve(theirs, &root).await });
    ours.set_nonblocking(true).unwrap();
    let mut ours = tokio::net::UnixStream::from_std(ours).unwrap();
    ours.write_all(&request(None)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(ours);
    tokio::time::timeout(Duration::from_secs(10), served)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[test]
fn a_missing_home_is_unpacked_from_the_archive_and_made_private() {
    let tmp = tempfile::tempdir().unwrap();
    let archive_dir = tmp.path().join("steamcmd");
    std::fs::create_dir_all(&archive_dir).unwrap();
    let file = std::fs::File::create(archive_dir.join(SteamLayout::ARCHIVE)).unwrap();
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        file,
        flate2::Compression::fast(),
    ));
    let body = b"#!/bin/sh\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(body.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, SteamLayout::PROGRAM, &body[..])
        .unwrap();
    builder.into_inner().unwrap().finish().unwrap();

    ensure_home(tmp.path(), "anonymous").unwrap();
    let home = tmp.path().join("anonymous");
    assert!(home.join(SteamLayout::PROGRAM).is_file());
    assert_eq!(
        std::fs::metadata(&home).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // Present: nothing to do.
    ensure_home(tmp.path(), "anonymous").unwrap();

    // A home without the program is not overwritten.
    std::fs::create_dir(tmp.path().join("other")).unwrap();
    assert!(ensure_home(tmp.path(), "other").is_err());
}

#[test]
fn hand_over_opens_files_to_the_group_and_follows_no_links() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("server");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let file = dir.join("sub").join("game.bin");
    std::fs::write(&file, b"x").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o705)).unwrap();
    let outside = tmp.path().join("outside");
    std::fs::write(&outside, b"y").unwrap();
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();

    hand_over(&dir).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&file), 0o770);
    assert_eq!(mode(&outside), 0o600);
}
