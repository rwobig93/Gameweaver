//! Launch values and port status: what the server tells Woven to launch a game server with,
//! and what Woven reports about the ports it would use.
//!
//! The values are the placeholder values of the game definition (`{{gw.<name>}}`) the host
//! cannot know by itself. Woven keeps them sealed so a restart by the reconciler works while
//! the server is offline. Every value travels as a [`Sensitive`] because several are passwords.

use serde::{Deserialize, Serialize};

use crate::command::Sensitive;
use crate::limits::{self, Validate, ValidationError, ValidationResult};

/// Names a launch value may have: the placeholders of the game definition, except the
/// install directory, which only Woven knows. A Woven before 0.3.0 refuses a set with `game_token`,
/// so the server leaves it out while it is not set.
pub const LAUNCH_VALUE_NAMES: [&str; 13] = [
    "server_name",
    "password",
    "admin_password",
    "rcon_password",
    "game_port",
    "peer_port",
    "query_port",
    "rcon_port",
    "max_players",
    "memory_min",
    "memory_max",
    "eula_accepted",
    "game_token",
];

/// Most launch step keys a list in a message holds (the game definition's cap).
pub const MAX_LAUNCH_STEPS: usize = 16;

/// Longest launch value, in bytes.
pub const MAX_LAUNCH_VALUE_BYTES: usize = 1024;

/// One launch value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchValue {
    /// One of [`LAUNCH_VALUE_NAMES`].
    pub name: String,
    /// The value as the placeholder renders it: text, a number or `true` and `false`.
    pub value: Sensitive<String>,
}

impl LaunchValue {
    /// A value `name` of `value`.
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: Sensitive::new(value.into()),
        }
    }
}

impl Validate for LaunchValue {
    fn validate(&self) -> ValidationResult {
        if !LAUNCH_VALUE_NAMES.contains(&self.name.as_str()) {
            return Err(ValidationError::new("values.name", "unknown launch value"));
        }
        let value = self.value.expose();
        limits::max_len("values.value", value, MAX_LAUNCH_VALUE_BYTES)?;
        if value.chars().any(char::is_control) {
            return Err(ValidationError::new("values.value", "control character"));
        }
        let number = |max: u64| {
            value
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| value.parse::<u64>().ok())
                .flatten()
                .filter(|n| (1..=max).contains(n))
        };
        let ok = match self.name.as_str() {
            "game_port" | "peer_port" | "query_port" | "rcon_port" => number(65_535).is_some(),
            "max_players" => number(u64::from(u32::MAX)).is_some(),
            "eula_accepted" => matches!(value.as_str(), "true" | "false"),
            _ => true,
        };
        if ok {
            Ok(())
        } else {
            Err(ValidationError::new(
                "values.value",
                "wrong shape for its name",
            ))
        }
    }
}

/// Checks a whole set of launch values: each valid and no name twice.
pub fn validate_launch_values(values: &[LaunchValue]) -> ValidationResult {
    limits::count("values", values.len(), LAUNCH_VALUE_NAMES.len())?;
    for (i, value) in values.iter().enumerate() {
        value.validate()?;
        if values[..i].iter().any(|earlier| earlier.name == value.name) {
            return Err(ValidationError::new("values.name", "repeated"));
        }
    }
    Ok(())
}

/// SHA-256 of a launch value set, lowercase hex. The pairs are sorted by name and hashed as
/// `name=value` lines, so the server and Woven agree on one set without sending it. The hash
/// is derived from secrets: send it only over the host channel and never log or store it.
pub fn launch_values_hash<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let mut sorted: Vec<(&str, &str)> = pairs.into_iter().collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut hasher = Sha256::new();
    for (name, value) in sorted {
        hasher.update(name.as_bytes());
        hasher.update(b"=");
        hasher.update(value.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The runtime channel of launch step `step_key` of `server_id`: the id a non-primary launch
/// step's shim attaches to Woven's local runtime endpoint with. It never travels between the
/// server and Woven, whose commands name a step by its key. The primary step's channel is the
/// server id itself. Derived (SHA-256, version 8 layout), so it is stable per server and key
/// and never equals a server id.
pub fn step_channel(server_id: uuid::Uuid, step_key: &str) -> uuid::Uuid {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"gameweaver-launch-step\0");
    hasher.update(server_id.as_bytes());
    hasher.update(step_key.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

/// Whether `text` is a launch step key: 1 to 64 characters of `A-Z`, `a-z`, `0-9`, `_`, `-`
/// and `.` (the definition's key rule).
pub fn is_step_key(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Checks an optional launch step key in `field`.
pub fn validate_step(field: &'static str, step: Option<&str>) -> ValidationResult {
    match step {
        Some(key) if !is_step_key(key) => Err(ValidationError::new(field, "not a launch step key")),
        _ => Ok(()),
    }
}

/// Whether `text` has the shape of a [`launch_values_hash`].
pub fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether two hashes are equal, comparing every byte whatever the first difference.
pub fn hashes_match(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes().zip(b.bytes()).fold(0_u8, |diff, (x, y)| {
            diff | (x.to_ascii_lowercase() ^ y.to_ascii_lowercase())
        }) == 0
}

/// Transport of a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortTransport {
    /// TCP.
    Tcp,
    /// UDP.
    Udp,
}

/// Whether a port a server would use is in use on its host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortState {
    /// Port role: `game`, `peer`, `query` or `rcon`.
    pub role: String,
    /// The port Woven holds for the role.
    pub port: u16,
    /// Transport.
    pub transport: PortTransport,
    /// Something listens on (TCP) or is bound to (UDP) the port on the host.
    pub listening: bool,
}

impl Validate for PortState {
    fn validate(&self) -> ValidationResult {
        limits::name("ports.role", &self.role)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_ignores_order_and_follows_names_and_values() {
        let a = launch_values_hash([("b", "2"), ("a", "1")]);
        assert_eq!(a, launch_values_hash([("a", "1"), ("b", "2")]));
        assert!(is_hash(&a));
        assert_ne!(a, launch_values_hash([("a", "1"), ("b", "3")]));
        assert_ne!(a, launch_values_hash([("a", "1"), ("c", "2")]));
        assert_ne!(a, launch_values_hash([("a", "1")]));
    }

    #[test]
    fn step_channels_are_stable_per_server_and_key() {
        let server = uuid::Uuid::from_u128(0x1111_1111_1111_4111_8111_0000_0000_0001);
        let channel = step_channel(server, "db");
        assert_eq!(channel, step_channel(server, "db"));
        assert_ne!(channel, server);
        assert_ne!(channel, step_channel(server, "proxy"));
        assert_ne!(channel, step_channel(uuid::Uuid::from_u128(2), "db"));
        assert_eq!(channel.get_version_num(), 8);
    }

    #[test]
    fn a_line_break_cannot_pass_validation_to_forge_a_pair() {
        assert!(
            LaunchValue::new("server_name", "a\nb=2")
                .validate()
                .is_err()
        );
    }

    #[test]
    fn hashes_compare_whole_and_ignore_case() {
        let a = launch_values_hash([("a", "1")]);
        assert!(hashes_match(&a, &a.to_uppercase()));
        assert!(!hashes_match(&a, &launch_values_hash([("a", "2")])));
        assert!(!hashes_match(&a, &a[..63]));
        assert!(!is_hash("xyz"));
    }
}
