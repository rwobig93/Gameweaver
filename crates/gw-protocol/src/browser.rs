//! Messages of the browser WebSocket (`GET /api/ws`) and the notification views shared with
//! the REST API.
//!
//! One connection carries many topics. The client subscribes to topics by key, the server
//! pushes `event` messages numbered per topic, and a client that fell behind or reconnected
//! refetches over REST when it receives `resync_required`. TypeScript bindings are generated
//! into `web/src/lib/protocol/gen/browser/` by `cargo test -p gw-protocol`.
//!
//! Topic keys: `server:{id}`, `console:{id}` (a server's console), `host:{id}`, `jobs`,
//! `job:{run_id}` (one run of a background job), `notifications:{user_id}` and `system`;
//! the server owns the list and the access rule of each.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Path of the WebSocket endpoint.
pub const PATH: &str = "/api/ws";
/// Largest text message either side may send.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Most topics one connection may subscribe to.
pub const MAX_SUBSCRIPTIONS: usize = 64;
/// A connection that sends nothing for this long is closed; clients send `ping` well within it.
pub const IDLE_TIMEOUT_SECS: u64 = 60;

/// Close codes the server uses, besides the standard ones.
pub mod close_code {
    /// The server is shutting down; reconnect later.
    pub const GOING_AWAY: u16 = 1001;
    /// The client broke the protocol (binary frames, malformed text).
    pub const POLICY: u16 = 1008;
    /// The session ended (sign-out, expiry, disabled account); sign in again.
    pub const SESSION_ENDED: u16 = 4401;
    /// The session still needs its second factor, or the account must enroll one; the
    /// session stays signed in, and the client completes MFA before reconnecting.
    pub const MFA_REQUIRED: u16 = 4403;
    /// Nothing was received within the idle timeout; reconnect.
    pub const IDLE_TIMEOUT: u16 = 4408;
    /// The client sent too many messages.
    pub const RATE_LIMITED: u16 = 4429;
}

/// A message from the browser to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export, export_to = "browser/")]
pub enum ClientMessage {
    /// Start receiving a topic.
    ///
    /// With `since_seq` (and the `epoch` from the `subscribed` message of the earlier
    /// connection) the server replays the events after that sequence number when it still
    /// holds them; otherwise it answers `resync_required`.
    Subscribe {
        /// Topic key.
        topic: String,
        /// Last sequence number the client processed on this topic.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number", optional)]
        since_seq: Option<u64>,
        /// Server epoch the sequence numbers belong to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        epoch: Option<String>,
    },
    /// Stop receiving a topic.
    Unsubscribe {
        /// Topic key.
        topic: String,
    },
    /// Keep the connection alive; answered with `pong`.
    Ping,
}

/// A message from the server to the browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export, export_to = "browser/")]
pub enum ServerMessage {
    /// The subscription is active; `seq` is the topic's latest sequence number at that point.
    Subscribed {
        /// Topic key.
        topic: String,
        /// Latest sequence number of the topic.
        #[ts(type = "number")]
        seq: u64,
        /// Identifies this server run; sequence numbers restart when it changes.
        epoch: String,
    },
    /// The server ended a subscription, for example because access was withdrawn.
    Unsubscribed {
        /// Topic key.
        topic: String,
        /// Why the subscription ended.
        reason: UnsubscribeReason,
    },
    /// An event on a subscribed topic.
    Event {
        /// Topic key.
        topic: String,
        /// Sequence number, increasing by one per event on the topic.
        #[ts(type = "number")]
        seq: u64,
        /// What happened.
        payload: EventPayload,
    },
    /// Events were missed or cannot be replayed; refetch the topic's data over REST and
    /// continue with events after `seq`.
    ResyncRequired {
        /// Topic key.
        topic: String,
        /// Latest sequence number of the topic.
        #[ts(type = "number")]
        seq: u64,
    },
    /// Answer to `ping`.
    Pong,
    /// A request was refused or malformed. The connection stays open.
    Error {
        /// Stable code.
        code: ErrorCode,
        /// Human-readable text.
        message: String,
        /// The topic the request named, when it did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        topic: Option<String>,
    },
}

/// Why the server ended a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "browser/")]
pub enum UnsubscribeReason {
    /// The account no longer holds the permission the topic needs.
    Forbidden,
}

/// Stable codes of `error` messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "browser/")]
pub enum ErrorCode {
    /// The account may not subscribe to the topic, or it does not exist for the account.
    Forbidden,
    /// The message is malformed or names an unknown topic.
    Validation,
    /// The connection already holds the maximum number of subscriptions.
    LimitExceeded,
    /// The server failed; retry later.
    Internal,
}

/// What happened on a topic. Later features add variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export, export_to = "browser/")]
pub enum EventPayload {
    /// A new in-app notification for the topic's user.
    Notification {
        /// The notification.
        notification: NotificationView,
    },
    /// One notification was marked read.
    NotificationRead {
        /// Notification id.
        id: String,
    },
    /// Every notification of the user was marked read.
    NotificationsReadAll {
        /// When they were marked read.
        read_at: String,
    },
    /// A notice for every signed-in user.
    System {
        /// Text to show.
        message: String,
    },
    /// Runtime settings changed; refetch them over REST. Carries keys only, never values.
    SettingsChanged {
        /// The keys that changed.
        keys: Vec<String>,
    },
    /// A host's Woven session started or ended.
    HostPresence {
        /// Whether a Woven session is live.
        online: bool,
        /// When the change happened, RFC 3339 UTC.
        at: String,
        /// Why the session ended, such as `heartbeat timeout` or `host revoked`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        reason: Option<String>,
    },
    /// The latest live sample of a host, published about every 15 seconds while the host is
    /// connected.
    HostMetrics {
        /// When the sample was received, RFC 3339 UTC.
        at: String,
        /// CPU use across all cores in tenths of a percent, 0 to 1000.
        cpu_tenths: u16,
        /// Memory in use, in bytes.
        #[ts(type = "number")]
        memory_used_bytes: u64,
        /// Total memory, in bytes.
        #[ts(type = "number")]
        memory_total_bytes: u64,
        /// Network receive rate, in bytes per second.
        #[ts(type = "number")]
        net_rx_bytes_per_sec: u64,
        /// Network send rate, in bytes per second.
        #[ts(type = "number")]
        net_tx_bytes_per_sec: u64,
    },
    /// A queued or running activity (a command for a host) changed state or reported
    /// progress; refetch it over REST for the full record.
    Activity {
        /// What changed.
        activity: Box<ActivityEvent>,
    },
    /// A game's newest version changed; refetch the game over REST for the full record.
    GameVersion {
        /// The newest version, which for Steam games is the public build id.
        latest_version: String,
        /// When the change was detected, RFC 3339 UTC.
        at: String,
    },
    /// A game server's state as stored after a report from its host or a user action;
    /// refetch the server over REST for the full record.
    ServerState {
        /// Last state the host reported, such as `running` or `crashed`.
        state: String,
        /// `running` or `stopped`: what the server should be.
        desired_state: String,
        /// Why it is in that state, such as `crash`, `host_reboot` or `user`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        reason: Option<String>,
        /// The server is being deleted.
        deleting: bool,
        /// The server was removed; this is its last event.
        removed: bool,
        /// When the state changed, RFC 3339 UTC.
        at: String,
    },
    /// New console output of the topic's game server (`console:{id}`). The text is untrusted
    /// game output with control characters removed except color sequences: render it as
    /// text, never as HTML.
    ConsoleLines {
        /// Number of the first line; later lines follow consecutively. Numbers keep growing
        /// across launches of the game and restart when the epoch changes.
        #[ts(type = "number")]
        first_seq: u64,
        /// The lines, oldest first.
        lines: Vec<crate::event::ConsoleLine>,
    },
    /// Console output of the topic's game server was lost after line `after_seq` (0 before the
    /// first line); the next line follows the gap.
    ConsoleGap {
        /// Number of the last line before the gap.
        #[ts(type = "number")]
        after_seq: u64,
        /// How many lines were lost, when the host knows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        lost: Option<u64>,
    },
    /// The latest live sample of the topic's game server (`server:{id}`), published about
    /// every 15 seconds while it runs.
    ServerMetrics {
        /// When the sample was received, RFC 3339 UTC.
        at: String,
        /// CPU use of the server's processes in tenths of a percent of one core.
        cpu_tenths: u32,
        /// Resident memory in bytes.
        #[ts(type = "number")]
        memory_bytes: u64,
        /// Players online, when the game's query protocol reports it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        players: Option<u32>,
        /// Network receive rate in bytes per second, where the host accounts it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        net_rx_bytes_per_sec: Option<u64>,
        /// Network send rate in bytes per second, where the host accounts it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        net_tx_bytes_per_sec: Option<u64>,
    },
    /// A server self-update moved to another phase (published on `system`); holders of
    /// `system.update` refetch the status over REST, everyone else may show a notice.
    UpdateStatusChanged {
        /// The phase, such as `download`, `applied`, `confirmed` or `rolled_back`.
        phase: String,
    },
    /// A run of a background job started, went on to another stage or ended (on `jobs`), or got
    /// further in any way (on `job:{run_id}`).
    JobRun {
        /// The run as it is now.
        run: Box<JobRunEvent>,
    },
    /// New lines in the log of the topic's run (`job:{run_id}`).
    JobLog {
        /// The lines, oldest first. A gap in their numbers means that lines were left out.
        lines: Vec<JobLogLine>,
    },
}

/// The state of a run of a background job, as published on `jobs` and `job:{run_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "browser/")]
pub struct JobRunEvent {
    /// Run id.
    pub run_id: String,
    /// Job name, such as `steam.sync`.
    pub job: String,
    /// `running`, `success`, `failed`, `timeout`, `canceled` or `interrupted`.
    pub outcome: String,
    /// What the run is busy with; empty when the job reports no stages.
    pub stage: String,
    /// Items of the stage that are done.
    #[ts(type = "number")]
    pub done: u64,
    /// Items of the stage, when the job knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub total: Option<u64>,
    /// What the job does now, or the result once it ended.
    pub message: String,
    /// Counts the job reports, by name.
    #[ts(type = "Record<string, number>")]
    pub counters: BTreeMap<String, u64>,
    /// Number of the last log line.
    #[ts(type = "number")]
    pub log_lines: u64,
    /// Lines that were left out of the middle of the log.
    #[ts(type = "number")]
    pub log_dropped: u64,
    /// When this was the state, RFC 3339 UTC.
    pub at: String,
}

/// Severity of a log line of a job run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "browser/")]
pub enum JobLogLevel {
    /// Something happened.
    Info,
    /// Something went wrong and the run goes on.
    Warning,
    /// Something failed.
    Error,
}

impl JobLogLevel {
    /// Stored and wire form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// Parse the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "info" => Some(Self::Info),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// One line in the log of a job run. The text is for people and may quote names from other
/// services: render it as text, never as HTML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[ts(export, export_to = "browser/")]
pub struct JobLogLine {
    /// Number within the run, from 1.
    #[ts(type = "number")]
    pub seq: u64,
    /// When the job reported it, RFC 3339 UTC.
    pub at: String,
    /// Severity.
    pub level: JobLogLevel,
    /// The text, without secrets.
    pub text: String,
}

/// The live part of an activity, as published on `server:{id}` and `jobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "browser/")]
pub struct ActivityEvent {
    /// Activity id.
    pub id: String,
    /// Command kind, such as `server_install`.
    pub kind: String,
    /// The game server, for server activities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub server_id: Option<String>,
    /// `queued`, `dispatched`, `acked`, `running`, `succeeded`, `failed`, `canceled` or
    /// `expired`.
    pub state: String,
    /// Machine-readable phase while running, such as `downloading`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub phase: Option<String>,
    /// Completion of the phase, 0 to 100, when it can be measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub percent: Option<u8>,
    /// Human-readable detail of the latest progress or of the failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message: Option<String>,
    /// Stable error code of a failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error_code: Option<String>,
    /// When the change happened, RFC 3339 UTC.
    pub at: String,
}

/// Severity of a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "browser/")]
pub enum NotificationLevel {
    /// Informational.
    Info,
    /// An action finished.
    Success,
    /// Something needs attention.
    Warning,
    /// Something failed.
    Error,
}

impl NotificationLevel {
    /// Stored and wire form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// Parse the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "info" => Some(Self::Info),
            "success" => Some(Self::Success),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// One in-app notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[ts(export, export_to = "browser/")]
pub struct NotificationView {
    /// Notification id.
    pub id: String,
    /// Severity.
    pub level: NotificationLevel,
    /// One-line summary.
    pub title: String,
    /// Longer text; may be empty.
    pub body: String,
    /// In-app path to open, such as `/servers/<id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub link: Option<String>,
    /// Creation time, RFC 3339 UTC.
    pub created_at: String,
    /// When it was read, absent while unread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub read_at: Option<String>,
}

/// A page of notifications, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[ts(export, export_to = "browser/")]
pub struct NotificationList {
    /// The page.
    pub items: Vec<NotificationView>,
    /// Pass as `before` to fetch the next page; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_before: Option<String>,
    /// Unread notifications of the user in total.
    #[ts(type = "number")]
    pub unread: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_messages_use_snake_case_tags() {
        let text = r#"{"type":"subscribe","topic":"server:a","since_seq":4,"epoch":"e"}"#;
        let parsed: ClientMessage = serde_json::from_str(text).unwrap();
        assert_eq!(
            parsed,
            ClientMessage::Subscribe {
                topic: "server:a".into(),
                since_seq: Some(4),
                epoch: Some("e".into())
            }
        );
        let ping: ClientMessage = serde_json::from_str(r#"{"type":"ping"}"#).unwrap();
        assert_eq!(ping, ClientMessage::Ping);
        let bare: ClientMessage =
            serde_json::from_str(r#"{"type":"subscribe","topic":"jobs"}"#).unwrap();
        assert!(matches!(
            bare,
            ClientMessage::Subscribe {
                since_seq: None,
                epoch: None,
                ..
            }
        ));
    }

    #[test]
    fn unknown_fields_and_types_are_rejected_or_ignored_predictably() {
        assert!(serde_json::from_str::<ClientMessage>(r#"{"type":"nope"}"#).is_err());
        assert!(serde_json::from_str::<ClientMessage>(r#"{"topic":"x"}"#).is_err());
    }

    #[test]
    fn server_messages_serialize_as_documented() {
        let event = ServerMessage::Event {
            topic: "system".into(),
            seq: 3,
            payload: EventPayload::System {
                message: "hi".into(),
            },
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "event", "topic": "system", "seq": 3,
                "payload": {"type": "system", "message": "hi"}
            })
        );
        let error = serde_json::to_value(ServerMessage::Error {
            code: ErrorCode::Forbidden,
            message: "no".into(),
            topic: None,
        })
        .unwrap();
        assert_eq!(
            error,
            serde_json::json!({"type": "error", "code": "forbidden", "message": "no"})
        );
        assert_eq!(
            serde_json::to_value(ServerMessage::Pong).unwrap(),
            serde_json::json!({"type": "pong"})
        );
    }

    #[test]
    fn levels_round_trip() {
        for level in [
            NotificationLevel::Info,
            NotificationLevel::Success,
            NotificationLevel::Warning,
            NotificationLevel::Error,
        ] {
            assert_eq!(NotificationLevel::parse(level.as_str()), Some(level));
        }
        assert_eq!(NotificationLevel::parse("fatal"), None);
    }
}
