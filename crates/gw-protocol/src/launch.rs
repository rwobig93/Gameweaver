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
/// install directory, which only Woven knows.
pub const LAUNCH_VALUE_NAMES: [&str; 12] = [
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
];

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
