//! Who may attach over the runtime IPC (docs/dev/adr/0003, "IPC and authentication").
//!
//! Two checks, both before Woven treats anything from the peer as a shim:
//!
//! 1. The peer's OS identity matches the server's runtime record. Linux: the `SO_PEERCRED`
//!    pid must be the unit's `MainPID` and live in the recorded `gw-game@<id>.service` unit.
//!    Windows: the pipe client pid must be the recorded shim pid with the recorded creation
//!    time, so a reused pid does not pass.
//! 2. The mutual HMAC proof with the per-launch secret ([`gw_shim::protocol`]).
//!
//! The shim runs as the game user, in the same trust zone as mods, so everything it sends
//! after the checks is still untrusted input.

use std::fmt;
use std::io;

use gw_shim::protocol::{Hex, Message, ProofRole, nonce, proof, verify_proof};
use uuid::Uuid;

use crate::state::{RuntimeKind, RuntimeRecord};

/// What the OS says about a peer process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerFacts {
    /// Linux: the systemd unit whose cgroup holds the process.
    pub unit: Option<String>,
    /// Windows: the process creation time as a `FILETIME` (100 ns since 1601).
    pub created_at: Option<i64>,
}

/// Looks up OS facts about a peer pid. The OS implementation is [`OsPeerLookup`]; tests
/// substitute the unit mapping where no systemd unit exists.
pub trait PeerLookup: fmt::Debug + Send + Sync + 'static {
    /// Facts about `pid`, or an error when the process cannot be inspected.
    fn facts(&self, pid: u32) -> io::Result<PeerFacts>;
}

/// The OS lookup: the unit from `/proc/<pid>/cgroup` on Linux (the same cgroup mapping
/// systemd's `GetUnitByPID` uses), the creation time from `GetProcessTimes` on Windows.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsPeerLookup;

impl PeerLookup for OsPeerLookup {
    fn facts(&self, pid: u32) -> io::Result<PeerFacts> {
        #[cfg(windows)]
        {
            Ok(PeerFacts {
                unit: None,
                created_at: Some(super::ipc_windows_ffi::process_created_at(pid)?),
            })
        }
        #[cfg(not(windows))]
        {
            use std::io::Read as _;
            let file = std::fs::File::open(format!("/proc/{pid}/cgroup"))?;
            let mut text = String::new();
            file.take(64 * 1024).read_to_string(&mut text)?;
            Ok(PeerFacts {
                unit: unit_from_cgroup(&text),
                created_at: None,
            })
        }
    }
}

/// The creation time of process `pid` as a `FILETIME`, for the Windows runtime record.
#[cfg(windows)]
pub fn process_created_at(pid: u32) -> io::Result<i64> {
    super::ipc_windows_ffi::process_created_at(pid)
}

/// The systemd service unit in a `/proc/<pid>/cgroup` listing: the last path component of
/// the unified (`0::`) entry, or of the `name=systemd` entry on a legacy hierarchy, when it
/// names a `.service`.
pub fn unit_from_cgroup(text: &str) -> Option<String> {
    let path = text
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .or_else(|| {
            text.lines().find_map(|line| {
                let mut parts = line.splitn(3, ':');
                let (_, controllers, path) = (parts.next()?, parts.next()?, parts.next()?);
                (controllers == "name=systemd").then_some(path)
            })
        })?;
    let unit = path.rsplit('/').next()?;
    let valid = unit.len() <= 256
        && unit.ends_with(".service")
        && unit.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'@' | b'-' | b'_' | b'.' | b'\\' | b':')
        });
    valid.then(|| unit.to_owned())
}

/// Why a peer is not the recorded shim. The text is for Woven's log, never sent to the peer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PeerRejection {
    /// The peer pid is not the recorded shim pid (Linux `MainPID`, Windows shim pid).
    #[error("peer pid {pid} is not the recorded shim pid {expected:?}")]
    Pid {
        /// The peer.
        pid: u32,
        /// What the record holds.
        expected: Option<i64>,
    },
    /// The peer runs in another unit.
    #[error("peer pid {pid} is in unit {found:?}, expected {expected:?}")]
    Unit {
        /// The peer.
        pid: u32,
        /// Its unit.
        found: Option<String>,
        /// The recorded unit.
        expected: Option<String>,
    },
    /// The peer pid was reused by another process.
    #[error("peer pid {pid} was created at {found:?}, expected {expected:?}")]
    CreatedAt {
        /// The peer.
        pid: u32,
        /// Its creation time.
        found: Option<i64>,
        /// The recorded creation time.
        expected: Option<i64>,
    },
    /// The OS could not say who the peer is.
    #[error("cannot identify peer pid {pid}: {reason}")]
    Lookup {
        /// The peer.
        pid: u32,
        /// The OS error.
        reason: String,
    },
}

/// Checks the peer `pid` against `record`, by the record's runtime kind.
pub fn verify_peer(
    record: &RuntimeRecord,
    pid: u32,
    lookup: &dyn PeerLookup,
) -> Result<(), PeerRejection> {
    let expected_pid = match record.kind {
        RuntimeKind::Systemd => record.main_pid,
        RuntimeKind::WindowsJob => record.shim_pid,
    };
    if expected_pid != Some(i64::from(pid)) {
        return Err(PeerRejection::Pid {
            pid,
            expected: expected_pid,
        });
    }
    let facts = lookup.facts(pid).map_err(|e| PeerRejection::Lookup {
        pid,
        reason: e.to_string(),
    })?;
    match record.kind {
        RuntimeKind::Systemd => {
            if record.unit_name.is_none() || facts.unit != record.unit_name {
                return Err(PeerRejection::Unit {
                    pid,
                    found: facts.unit,
                    expected: record.unit_name.clone(),
                });
            }
        }
        RuntimeKind::WindowsJob => {
            if record.shim_created_at.is_none() || facts.created_at != record.shim_created_at {
                return Err(PeerRejection::CreatedAt {
                    pid,
                    found: facts.created_at,
                    expected: record.shim_created_at,
                });
            }
        }
    }
    Ok(())
}

/// Woven's half of the handshake for one connection.
pub struct ServerHandshake {
    server_id: Uuid,
    shim_nonce: Hex,
    woven_nonce: Hex,
}

impl fmt::Debug for ServerHandshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerHandshake")
            .field("server_id", &self.server_id)
            .finish_non_exhaustive()
    }
}

impl ServerHandshake {
    /// Answers the shim's hello: a fresh Woven nonce and Woven's proof under `secret`.
    pub fn challenge(
        secret: &[u8],
        server_id: Uuid,
        shim_nonce: Hex,
        protocol: u16,
    ) -> io::Result<(Self, Message)> {
        let woven_nonce = nonce().map_err(io::Error::other)?;
        let woven_proof = proof(
            secret,
            ProofRole::Woven,
            server_id,
            &shim_nonce,
            &woven_nonce,
        );
        let message = Message::Challenge {
            protocol,
            nonce: woven_nonce.clone(),
            proof: woven_proof,
        };
        Ok((
            Self {
                server_id,
                shim_nonce,
                woven_nonce,
            },
            message,
        ))
    }

    /// Whether the shim's proof is right, checked in constant time.
    pub fn verify(&self, secret: &[u8], shim_proof: &Hex) -> bool {
        verify_proof(
            secret,
            ProofRole::Shim,
            self.server_id,
            &self.shim_nonce,
            &self.woven_nonce,
            shim_proof,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Fixed(PeerFacts);

    impl PeerLookup for Fixed {
        fn facts(&self, _pid: u32) -> io::Result<PeerFacts> {
            Ok(self.0.clone())
        }
    }

    #[derive(Debug)]
    struct Failing;

    impl PeerLookup for Failing {
        fn facts(&self, _pid: u32) -> io::Result<PeerFacts> {
            Err(io::Error::other("no such process"))
        }
    }

    const UNIT: &str = "gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097.service";

    fn systemd_record() -> RuntimeRecord {
        let mut record = RuntimeRecord::new(
            "4ab0c92f-e353-4d23-9a97-0f2881ff3097",
            "0f37fe36-3161-489c-8c44-28ab9a3b1f5b",
            RuntimeKind::Systemd,
            1,
        );
        record.unit_name = Some(UNIT.to_owned());
        record.main_pid = Some(315);
        record
    }

    fn windows_record() -> RuntimeRecord {
        let mut record = RuntimeRecord::new(
            "4ab0c92f-e353-4d23-9a97-0f2881ff3097",
            "0f37fe36-3161-489c-8c44-28ab9a3b1f5b",
            RuntimeKind::WindowsJob,
            1,
        );
        record.shim_pid = Some(13_636);
        record.shim_created_at = Some(134_420_427_578_555_344);
        record
    }

    fn unit(name: &str) -> Fixed {
        Fixed(PeerFacts {
            unit: Some(name.to_owned()),
            created_at: None,
        })
    }

    #[test]
    fn systemd_peers_need_the_main_pid_and_the_recorded_unit() {
        let record = systemd_record();
        assert_eq!(verify_peer(&record, 315, &unit(UNIT)), Ok(()));
        // The game of the same server: same unit, not MainPID.
        assert!(matches!(
            verify_peer(&record, 317, &unit(UNIT)),
            Err(PeerRejection::Pid { pid: 317, .. })
        ));
        // A process of another server's unit that happens to have the recorded pid.
        let other = "gw-game@f80352cb-ee8a-4bc3-874d-2f47b5925c1a.service";
        assert!(matches!(
            verify_peer(&record, 315, &unit(other)),
            Err(PeerRejection::Unit { .. })
        ));
        assert!(matches!(
            verify_peer(&record, 315, &Fixed(PeerFacts::default())),
            Err(PeerRejection::Unit { .. })
        ));
        assert!(matches!(
            verify_peer(&record, 315, &Failing),
            Err(PeerRejection::Lookup { .. })
        ));
        let mut inactive = systemd_record();
        inactive.main_pid = None;
        assert!(matches!(
            verify_peer(&inactive, 315, &unit(UNIT)),
            Err(PeerRejection::Pid { expected: None, .. })
        ));
        let mut no_unit = systemd_record();
        no_unit.unit_name = None;
        assert!(verify_peer(&no_unit, 315, &Fixed(PeerFacts::default())).is_err());
    }

    #[test]
    fn windows_peers_need_the_shim_pid_and_its_creation_time() {
        let record = windows_record();
        let at = |t| {
            Fixed(PeerFacts {
                unit: None,
                created_at: Some(t),
            })
        };
        assert_eq!(
            verify_peer(&record, 13_636, &at(134_420_427_578_555_344)),
            Ok(())
        );
        assert!(matches!(
            verify_peer(&record, 13_876, &at(134_420_427_578_555_344)),
            Err(PeerRejection::Pid { .. })
        ));
        assert!(matches!(
            verify_peer(&record, 13_636, &at(134_420_427_578_555_345)),
            Err(PeerRejection::CreatedAt { .. })
        ));
    }

    #[test]
    fn units_are_read_from_unified_and_legacy_cgroup_listings() {
        let unified = "0::/system.slice/system-gw\\x2dgame.slice/gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097.service\n";
        assert_eq!(unit_from_cgroup(unified).as_deref(), Some(UNIT));
        let legacy = "12:pids:/system.slice/x.service\n1:name=systemd:/system.slice/gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097.service\n";
        assert_eq!(unit_from_cgroup(legacy).as_deref(), Some(UNIT));
        assert_eq!(
            unit_from_cgroup("0::/user.slice/user-1000.slice/session-2.scope\n"),
            None
        );
        assert_eq!(unit_from_cgroup("0::/\n"), None);
        assert_eq!(unit_from_cgroup("garbage"), None);
    }

    #[test]
    fn the_handshake_proves_both_sides_with_the_launch_secret() {
        let secret = [3_u8; 32];
        let server = Uuid::new_v4();
        let shim_nonce = nonce().unwrap();
        let (handshake, challenge) =
            ServerHandshake::challenge(&secret, server, shim_nonce.clone(), 1).unwrap();
        let Message::Challenge {
            nonce: woven_nonce,
            proof: woven_proof,
            ..
        } = challenge
        else {
            panic!("expected a challenge");
        };
        assert!(verify_proof(
            &secret,
            ProofRole::Woven,
            server,
            &shim_nonce,
            &woven_nonce,
            &woven_proof
        ));
        let good = proof(&secret, ProofRole::Shim, server, &shim_nonce, &woven_nonce);
        assert!(handshake.verify(&secret, &good));
        assert!(
            !handshake.verify(&secret, &woven_proof),
            "reflected proof accepted"
        );
        let wrong = proof(
            &[4_u8; 32],
            ProofRole::Shim,
            server,
            &shim_nonce,
            &woven_nonce,
        );
        assert!(!handshake.verify(&secret, &wrong));
    }
}
