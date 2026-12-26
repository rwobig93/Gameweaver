//! The files the fake hosts report and send: directory listings, and the text of the one file
//! the screenshots open.

use anyhow::{Context, bail};
use gw_protocol::event::ResultData;
use gw_protocol::files::{
    CHUNK_EOF, CHUNK_MODIFIED_AT, CHUNK_OFFSET, CHUNK_SIZE, DirEntry, FileKind, transfer_path,
};
use gw_testkit::fake_woven::{Credentials, open_tls};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use super::clock::DemoClock;
use super::data::DemoServer;

const SERVER_PROPERTIES: &str = "\
#Minecraft server properties
allow-flight=false
difficulty=hard
enable-command-block=false
enable-rcon=true
enable-status=true
enforce-whitelist=true
gamemode=survival
hardcore=false
level-name=world
level-type=minecraft\\:normal
max-players=20
motd=Survival World
online-mode=true
pvp=true
rcon.port=25665
server-port=25565
simulation-distance=10
spawn-protection=16
view-distance=12
white-list=true
";
const SERVER_PROPERTIES_BYTES: u64 = SERVER_PROPERTIES.len() as u64;

/// What a directory of a server holds: name, size of a file (`None` for a directory) and age
/// in minutes.
fn listing(server: &DemoServer, path: &str) -> &'static [(&'static str, Option<u64>, i64)] {
    match (server.minecraft, path) {
        (true, "") => &[
            ("logs", None, 4),
            ("plugins", None, 2900),
            ("world", None, 6),
            ("banned-players.json", Some(2), 8600),
            ("eula.txt", Some(158), 8640),
            ("ops.json", Some(183), 4300),
            ("server.jar", Some(57_264_102), 1800),
            ("server.properties", Some(SERVER_PROPERTIES_BYTES), 310),
            ("usercache.json", Some(612), 55),
            ("whitelist.json", Some(331), 1450),
        ],
        (false, "") => &[
            ("logs", None, 4),
            ("saves", None, 6),
            ("content", None, 2900),
            ("license.txt", Some(3_204), 8640),
            ("server.cfg", Some(742), 310),
        ],
        (_, "logs") => &[
            ("latest.log", Some(48_213), 1),
            ("2026-01-02-1.log.gz", Some(9_870), 1500),
            ("2026-01-01-1.log.gz", Some(11_024), 2900),
        ],
        (_, "world") => &[
            ("data", None, 6),
            ("playerdata", None, 12),
            ("region", None, 6),
            ("level.dat", Some(2_411), 6),
            ("session.lock", Some(3), 540),
        ],
        _ => &[],
    }
}

/// The answer to listing `path` of `server`.
pub(super) fn directory(server: &DemoServer, path: &str, clock: DemoClock) -> ResultData {
    let entries = listing(server, path)
        .iter()
        .map(|(name, size, minutes)| DirEntry {
            name: (*name).to_owned(),
            kind: if size.is_some() {
                FileKind::File
            } else {
                FileKind::Dir
            },
            size_bytes: size.unwrap_or_default(),
            modified_at: Some(clock.millis_ago(minutes * 60)),
        })
        .collect();
    ResultData::DirListing {
        entries,
        truncated: false,
        skipped: 0,
    }
}

/// Send `path` of `server` over the transfer the server opened, the way Woven does; `None`
/// for a file the demo only lists.
pub(super) async fn send(
    port: u16,
    credentials: &Credentials,
    server: &DemoServer,
    path: &str,
    transfer_id: Uuid,
    clock: DemoClock,
) -> anyhow::Result<Option<ResultData>> {
    if !server.minecraft || path != "server.properties" {
        return Ok(None);
    }
    let modified_at = clock.millis_ago(310 * 60);
    let size = SERVER_PROPERTIES.len();
    let mut tls = open_tls(port, credentials)
        .await
        .context("cannot open the transfer connection")?;
    let request = format!(
        "PUT {}?{CHUNK_OFFSET}=0&{CHUNK_SIZE}={size}&{CHUNK_MODIFIED_AT}={modified_at}&{CHUNK_EOF}=true HTTP/1.1\r\nHost: localhost\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{SERVER_PROPERTIES}",
        transfer_path(transfer_id)
    );
    tls.write_all(request.as_bytes()).await?;
    tls.flush().await?;
    let mut reply = Vec::new();
    // The server may close without a TLS close notification; what arrived is still the answer.
    let _ = tls.read_to_end(&mut reply).await;
    if !reply.starts_with(b"HTTP/1.1 204") {
        bail!("the server refused a file of a fake host");
    }
    Ok(Some(ResultData::FileSent {
        size_bytes: SERVER_PROPERTIES_BYTES,
        modified_at,
    }))
}
