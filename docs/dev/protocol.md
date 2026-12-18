# Woven protocol

Audience: developers and coding agents changing the Woven <-> server wire protocol.

Woven dials the server over WebSocket with mTLS and exchanges JSON text frames. The types live in `crates/gw-protocol` and carry no async runtime, so both sides share them unchanged. TypeScript for the types the UI needs is generated into `web/src/lib/protocol/gen/woven/` by `cargo test -p gw-protocol`.

## Where things live

| Path | Purpose |
| --- | --- |
| `crates/gw-protocol/src/envelope.rs` | `Envelope`, `Body`, the handshake messages, `ProtocolError`, `Envelope::{encode, decode}` |
| `crates/gw-protocol/src/version.rs` | `PROTOCOL_VERSION`, `negotiate`, `is_semver` |
| `crates/gw-protocol/src/command.rs` | `Command`, `CommandKind`, `Sensitive` |
| `crates/gw-protocol/src/event.rs` | `Ack`, `Progress`, `CommandResult`, `Event`, `Heartbeat`, `Busy` |
| `crates/gw-protocol/src/inventory.rs`, `metrics.rs` | Host inventory and metrics payloads |
| `crates/gw-protocol/src/limits.rs` | Size limits and the `Validate` trait |
| `crates/gw-protocol/tests/roundtrip.rs` | Property round-trip tests and limit tests |

## Envelope

Every frame is `{ "v", "id", "correlation_id"?, "seq", "sent_at", "body": { "type", "data" } }`.

- `v` is the protocol version the sender speaks; `seq` counts the sender's frames per connection from 1; `sent_at` is Unix milliseconds.
- `correlation_id` points at the frame an answer belongs to.
- `Envelope::decode` rejects frames over 1 MiB before parsing, maps unknown types and bad JSON to `ProtocolError::Malformed`, then validates limits. `Envelope::encode` validates and refuses oversized frames. Neither panics on hostile input.

## Handshake and versioning

1. Woven sends `hello` (version, supported protocol range, host facts, capabilities, mirrored update helper outcome, failed versions).
2. The server calls `version::negotiate` and answers `welcome` (chosen protocol, heartbeat interval, host id, database-restored flag) or `reject` (`update_required`, `revoked`, `unsupported`).

The server supports the current protocol and the one before it (N-1) so a fleet updates server first. Breaking changes bump `PROTOCOL_VERSION`; additive changes (new optional fields with `#[serde(default)]`, new variants Woven never receives from older servers) do not. Raise `MIN_PROTOCOL_VERSION` and `MIN_WOVEN_VERSION` only when dropping an old version.

## Message catalogue

| Body type | Direction | Purpose |
| --- | --- | --- |
| `hello`, `welcome`, `reject` | both | Handshake |
| `command` | server to Woven | Leased work (`lease_secs`, `attempt`, `kind`) |
| `ack` | Woven to server | Command taken |
| `progress` | Woven to server | Phase, percent, message |
| `result` | Woven to server | `succeeded`, `failed{code, message}` or `cancelled`, with optional typed data |
| `event` | Woven to server | `server_state`, `console_lines`, `host_metrics`, `server_metrics`, `inventory`, `log` |
| `heartbeat` | Woven to server | Commands in progress; the server extends their leases |
| `busy` | server to Woven | Hold ingest messages (`maintenance`, `db_restored`) and resend after `retry_after_secs` |

Command kinds: server install, update, uninstall, start, stop, restart, kill; config apply; console input; RCON; backup create, restore, delete; file list, read, write, delete; log fetch; Woven update; inventory refresh; Steam Guard code; desired state sync.

## Limits

Defined in `limits.rs`: frame 1 MiB, console batch 256 lines, console line 4 KiB, names 128 bytes, messages 4 KiB, paths 4 KiB, file chunks 512 KiB of base64, 16 config files of 128 KiB. Every message type implements `Validate`. Path fields are checked for shape only; the receiver confines them to the server directory.

## Security

- Commands never carry executable command lines; launch details come from validated game definitions.
- Secrets in payloads (RCON commands, config file content, Steam Guard codes) use `Sensitive<T>`, whose `Debug` prints `Sensitive(<redacted>)`.

## Sessions

The server side lives in `crates/gw-server/src/woven/`: `listener.rs` (TLS, routes, certificate check), `session.rs` (one connection) and `hub.rs` (live sessions and routing). Tests are in `crates/gw-server/tests/woven_listener.rs`.

1. Woven opens `wss://<woven.public_host>:7443/woven/v1/ws` with its client certificate. Without an admitted certificate the upgrade answers 401; while the host check cannot run it answers 503.
2. The first frame must be `hello` within 10 seconds. The server answers `welcome`, or `reject` and closes. A disabled or revoked host gets `reject` `revoked`; a Woven whose newest protocol or release is below the server's floor gets `update_required`; a protocol range the server does not speak, or a first frame that is not a valid `hello`, gets `unsupported`.
3. `welcome` is the session's first server frame (`seq` 1, `correlation_id` the `hello` id). From then on the server numbers its frames per connection and stamps `v` with the negotiated version.
4. Woven sends `heartbeat` every `heartbeat_secs` (15). After three missed heartbeats (45 seconds) the session closes and the host is offline. Only `heartbeat` frames reset the deadline. WebSocket pings are answered with pongs.
5. A newer connection of the same host replaces the older one, which is closed with code 1000.

### Limits

| Limit | Value | Effect |
| --- | --- | --- |
| Frame size | 1 MiB | The connection fails |
| Inbound rate | 200 frames a second, bursts of 400 | Reading pauses; throttling without pause for 10 seconds closes the session (1008) |
| Malformed or misdirected frames | 16 per session | Dropped and not logged; the 17th closes the session (1008) |
| Binary frames | none | The session closes (1008) |
| Outbound queue | 256 frames | A queue full, or a write blocked, for 10 seconds closes the session (1013) |
| Inbound handler | 1024 frames queued per handler | A handler that does not take a frame within 10 seconds closes the session (1013); Woven resends from its outbox |

Woven should pace outbox replay below the inbound rate, or a large backlog ends the session every time it reconnects.

### Close codes

| Code | Reasons |
| --- | --- |
| 1000 | `replaced by a newer connection`, `disconnected by the server`, `rejected` (after `reject`) |
| 1001 | `server shutting down` |
| 1008 | `host revoked` (after a `reject` `revoked` frame), `certificate no longer valid`, `heartbeat timeout`, `inbound rate limit exceeded`, `protocol violation`, `hello timeout` |
| 1013 | `outbound queue stalled`, `server busy` |

Woven stops reconnecting after `reject` `revoked`, retries `update_required` slowly, and reconnects with backoff after anything else.

### Hub API

`WovenState::hub()` returns the `WovenHub` other modules use:

| Call | Purpose |
| --- | --- |
| `send(host_id, Outbound)` | Queue a `command` or `busy` frame, waiting up to 10 seconds for room; `NotConnected`, `Backpressure` (the session was closed), `NotServerMessage` or `Invalid` otherwise |
| `try_send(host_id, Outbound)` | The same without waiting; a full queue is `Backpressure` and leaves the session open |
| `is_online`, `presence`, `online_hosts` | Live sessions: session id, connect time, protocol, the `hello` (version, capabilities, update outcome), peer address |
| `subscribe_inbound(InboundKind)` | Every inbound frame of one kind (`ack`, `progress`, `result`, `heartbeat`, each `event` kind) as `Arc<Inbound>` with the host id from the certificate |
| `subscribe_presence()` | Sessions starting and ending, for work that runs on connect |
| `disconnect`, `close_all` | End sessions with a `CloseReason` |
| `last_error(host_id)`, `unattributed_errors()` | Diagnostics: the last failure per host (TLS, certificate, handshake or session stage) and recent failures that name no host |

Presence changes are also published on the `host:{id}` topic as `host_presence` events. `hosts.last_seen_at` is written at most once a minute per host.
