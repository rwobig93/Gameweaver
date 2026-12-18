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
