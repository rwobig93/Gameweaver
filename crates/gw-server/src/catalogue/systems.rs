//! The operating systems a catalogue entry supports, and the rule that a server only goes on a
//! host whose system its entry supports.

use axum::http::StatusCode;
use gw_db::repo::games::GameRow;
use serde::Deserialize;

use crate::error::ApiError;

/// Stored form of Windows, as a host reports it.
pub const WINDOWS: &str = "windows";
/// Stored form of Linux, as a host reports it.
pub const LINUX: &str = "linux";
/// Error code of a change that takes away a system that hosts of the entry's servers run.
pub const SYSTEM_IN_USE: &str = "game_system_in_use";

/// The systems an entry supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(try_from = "Vec<String>")]
pub struct Systems {
    /// It runs on Windows hosts.
    pub windows: bool,
    /// It runs on Linux hosts.
    pub linux: bool,
}

impl TryFrom<Vec<String>> for Systems {
    type Error = String;

    fn try_from(names: Vec<String>) -> Result<Self, String> {
        let mut systems = Self::default();
        for name in &names {
            let slot = match name.as_str() {
                WINDOWS => &mut systems.windows,
                LINUX => &mut systems.linux,
                other => return Err(format!("unknown system {other:?}")),
            };
            if std::mem::replace(slot, true) {
                return Err(format!("{name} is named twice"));
            }
        }
        systems.check()?;
        Ok(systems)
    }
}

impl Systems {
    /// The systems `game` supports.
    pub const fn of(game: &GameRow) -> Self {
        Self {
            windows: game.supports_windows,
            linux: game.supports_linux,
        }
    }

    /// Whether there is at least one.
    pub const fn any(self) -> bool {
        self.windows || self.linux
    }

    /// Refuse an entry that supports no system: no host could ever run it.
    pub fn check(self) -> Result<(), String> {
        if self.any() {
            Ok(())
        } else {
            Err("supports_windows, supports_linux: at least one must be true".to_owned())
        }
    }

    /// Whether hosts running `os` are supported; `None` for a host whose system is not known.
    pub fn supports(self, os: &str) -> Option<bool> {
        match os {
            LINUX => Some(self.linux),
            WINDOWS => Some(self.windows),
            _ => None,
        }
    }

    /// Refuse a server of the entry `name` on a host running `os` unless it is supported.
    pub fn check_host(self, name: &str, os: &str) -> Result<(), ApiError> {
        let (code, message) = match self.supports(os) {
            Some(true) => return Ok(()),
            Some(false) => ("unsupported_os", format!("{name} does not run on {os}")),
            None => (
                "host_os_unknown",
                "the host has not reported its operating system yet; wait until it connects"
                    .to_owned(),
            ),
        };
        Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code,
            message,
        })
    }
}

/// The refusal of a change that takes `system` away from an entry with servers on such hosts.
pub fn system_in_use(system: &str) -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code: SYSTEM_IN_USE,
        message: in_use_reason(system),
    }
}

/// Why `system` cannot be taken away.
pub fn in_use_reason(system: &str) -> String {
    format!("servers of this game run on {system} hosts; delete them before removing {system}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_fits_only_a_supported_system() {
        let linux = Systems::try_from(vec!["linux".to_owned()]).unwrap();
        assert!(linux.check_host("Foo", "linux").is_ok());
        for (os, expect) in [("windows", "unsupported_os"), ("", "host_os_unknown")] {
            let Err(ApiError::Coded { code, .. }) = linux.check_host("Foo", os) else {
                panic!("{os} must be refused");
            };
            assert_eq!(code, expect);
        }
    }

    #[test]
    fn a_list_of_systems_needs_known_names_once() {
        let parse = |names: &[&str]| {
            Systems::try_from(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(
            parse(&["windows", "linux"]),
            Ok(Systems {
                windows: true,
                linux: true
            })
        );
        for bad in [&[][..], &["macos"], &["Linux"], &["linux", "linux"]] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
