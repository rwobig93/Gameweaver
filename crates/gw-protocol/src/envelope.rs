//! The frame every Woven <-> server WebSocket text message travels in, and the handshake.
//!
//! Each frame is one JSON object: `{ "v", "id", "correlation_id", "seq", "sent_at", "body" }`
//! with `body` shaped as `{ "type": "...", "data": { ... } }`. Woven dials the server over
//! mTLS and speaks first with `hello`; the server answers `welcome` or `reject`.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::command::Command;
use crate::event::{Ack, Busy, CommandResult, Event, Heartbeat, Progress, Receipt};
use crate::limits::{
    self, MAX_FRAME_BYTES, MAX_LIST_ITEMS, Validate, ValidationError, ValidationResult,
};

/// One protocol frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    /// Protocol version the sender speaks.
    pub v: u16,
    /// Unique id of this frame.
    pub id: Uuid,
    /// Id of the frame this one answers, when it is an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<Uuid>,
    /// Per-connection sender sequence number, starting at 1.
    pub seq: u64,
    /// Send time in milliseconds since the Unix epoch.
    pub sent_at: i64,
    /// The message.
    pub body: Body,
}

/// Every message either side can send.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Body {
    /// Woven opens the session.
    Hello(Hello),
    /// The server accepts the session.
    Welcome(Welcome),
    /// The server refuses the session.
    Reject(Reject),
    /// The server hands Woven work.
    Command(Command),
    /// Woven took a command.
    Ack(Ack),
    /// Woven reports how far a command got.
    Progress(Progress),
    /// Woven reports how a command ended.
    Result(CommandResult),
    /// Woven reports a state change, metrics, console output or inventory.
    Event(Event),
    /// The server asks Woven to hold ingest messages and resend them later.
    Busy(Busy),
    /// Woven lists the commands it is executing so the server extends their leases.
    Heartbeat(Heartbeat),
    /// The server has handled these `progress`, `result` and `event` frames; Woven stops
    /// sending them again.
    Receipt(Receipt),
}

/// Names of optional features Woven announces in [`Hello::capabilities`]. The server uses a
/// feature only with a Woven that announces it, so it never sends a field an older Woven would
/// ignore and act on wrongly.
pub mod capability {
    /// `console_input` honors its `step` field (input to a launch step other than the
    /// primary). A Woven without it ignores `step` and would write the line to the primary.
    pub const CONSOLE_STEPS: &str = "console_steps";
    /// `server_start` and `server_restart` apply their `profile` field as a whole before the
    /// start and answer with [`crate::event::ResultData::ProfileHeld`]. A Woven without it
    /// starts what it has and answers without data.
    pub const START_PROFILE: &str = "start_profile";
    /// `config_apply` honors the `remove` field of an item. A Woven without it would write an
    /// empty value where the item has to go.
    pub const CONFIG_REMOVE: &str = "config_remove";
}

/// Woven's opening message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Woven release, as a semantic version.
    pub woven_version: String,
    /// Oldest protocol version Woven speaks.
    pub protocol_min: u16,
    /// Newest protocol version Woven speaks.
    pub protocol_max: u16,
    /// Operating system family (`linux`, `windows`).
    pub os: String,
    /// CPU architecture (`x86_64`, `aarch64`).
    pub arch: String,
    /// Host name as the host reports it.
    pub hostname: String,
    /// Optional features Woven supports ([`capability`]).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Result of the last update the host update helper applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_outcome: Option<UpdateOutcome>,
    /// Versions the helper rolled back or failed to apply; rollouts skip them.
    #[serde(default)]
    pub failed_versions: Vec<String>,
}

/// How the host update helper's last attempt ended, mirrored from its status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateOutcome {
    /// Version the attempt started from.
    pub from_version: String,
    /// Version the attempt aimed for.
    pub to_version: String,
    /// Where the attempt ended.
    pub phase: UpdatePhase,
    /// Why it failed or rolled back, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Final phase of an update attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    /// The new version started and was confirmed.
    Confirmed,
    /// The previous version was restored.
    RolledBack,
    /// The attempt failed.
    Failed,
    /// The attempt was interrupted before it finished.
    Interrupted,
}

/// The server accepts the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    /// Protocol version both sides use from now on.
    pub protocol: u16,
    /// Server release, as a semantic version.
    pub server_version: String,
    /// Seconds between Woven's heartbeats.
    pub heartbeat_secs: u32,
    /// Id the server knows this host by.
    pub host_id: Uuid,
    /// The server database was restored since this host's last session, so Woven
    /// replays journal results the server may have lost.
    pub db_restored_since_last_session: bool,
}

/// The server refuses the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reject {
    /// Why.
    pub reason: RejectReason,
}

/// Why a session was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum RejectReason {
    /// Woven is too old; it must update to at least `min_version` first.
    UpdateRequired {
        /// Oldest acceptable Woven release.
        min_version: String,
    },
    /// The host's enrollment was revoked.
    Revoked,
    /// No protocol version in common, or the request is malformed.
    Unsupported,
}

/// A frame that could not be decoded or encoded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    /// The frame is larger than [`MAX_FRAME_BYTES`].
    #[error("frame of {len} bytes exceeds the {max} byte limit")]
    FrameTooLarge {
        /// Size of the frame.
        len: usize,
        /// The limit.
        max: usize,
    },
    /// The text is not a known message (bad JSON, unknown type, missing field).
    #[error("malformed frame: {0}")]
    Malformed(String),
    /// The message parsed but breaks a limit.
    #[error(transparent)]
    Invalid(#[from] ValidationError),
}

impl Envelope {
    /// Parses and validates one text frame.
    pub fn decode(text: &str) -> Result<Self, ProtocolError> {
        if text.len() > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                len: text.len(),
                max: MAX_FRAME_BYTES,
            });
        }
        let envelope: Self =
            serde_json::from_str(text).map_err(|e| ProtocolError::Malformed(e.to_string()))?;
        envelope.validate()?;
        Ok(envelope)
    }

    /// Validates and serializes the frame; fails rather than produce an oversized one.
    pub fn encode(&self) -> Result<String, ProtocolError> {
        self.validate()?;
        let text =
            serde_json::to_string(self).map_err(|e| ProtocolError::Malformed(e.to_string()))?;
        if text.len() > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                len: text.len(),
                max: MAX_FRAME_BYTES,
            });
        }
        Ok(text)
    }
}

impl Validate for Envelope {
    fn validate(&self) -> ValidationResult {
        if self.v == 0 {
            return Err(ValidationError::new("v", "must be at least 1"));
        }
        self.body.validate()
    }
}

impl Validate for Body {
    fn validate(&self) -> ValidationResult {
        match self {
            Self::Hello(m) => m.validate(),
            Self::Welcome(m) => m.validate(),
            Self::Reject(m) => m.validate(),
            Self::Command(m) => m.validate(),
            Self::Ack(m) => m.validate(),
            Self::Progress(m) => m.validate(),
            Self::Result(m) => m.validate(),
            Self::Event(m) => m.validate(),
            Self::Busy(m) => m.validate(),
            Self::Heartbeat(m) => m.validate(),
            Self::Receipt(m) => m.validate(),
        }
    }
}

impl Validate for Hello {
    fn validate(&self) -> ValidationResult {
        limits::semver("woven_version", &self.woven_version)?;
        if self.protocol_min == 0 || self.protocol_min > self.protocol_max {
            return Err(ValidationError::new(
                "protocol_min",
                "invalid protocol range",
            ));
        }
        limits::name("os", &self.os)?;
        limits::name("arch", &self.arch)?;
        limits::name("hostname", &self.hostname)?;
        limits::count("capabilities", self.capabilities.len(), MAX_LIST_ITEMS)?;
        for capability in &self.capabilities {
            limits::name("capabilities", capability)?;
        }
        if let Some(outcome) = &self.update_outcome {
            outcome.validate()?;
        }
        limits::count(
            "failed_versions",
            self.failed_versions.len(),
            MAX_LIST_ITEMS,
        )?;
        for version in &self.failed_versions {
            limits::semver("failed_versions", version)?;
        }
        Ok(())
    }
}

impl Validate for UpdateOutcome {
    fn validate(&self) -> ValidationResult {
        limits::semver("update_outcome.from_version", &self.from_version)?;
        limits::semver("update_outcome.to_version", &self.to_version)?;
        self.reason
            .as_deref()
            .map_or(Ok(()), |r| limits::message("update_outcome.reason", r))
    }
}

impl Validate for Welcome {
    fn validate(&self) -> ValidationResult {
        if self.protocol == 0 {
            return Err(ValidationError::new("protocol", "must be at least 1"));
        }
        limits::semver("server_version", &self.server_version)?;
        if self.heartbeat_secs == 0 || self.heartbeat_secs > limits::MAX_HEARTBEAT_SECS {
            return Err(ValidationError::new("heartbeat_secs", "out of range"));
        }
        Ok(())
    }
}

impl Validate for Reject {
    fn validate(&self) -> ValidationResult {
        match &self.reason {
            RejectReason::UpdateRequired { min_version } => {
                limits::semver("min_version", min_version)
            }
            RejectReason::Revoked | RejectReason::Unsupported => Ok(()),
        }
    }
}
