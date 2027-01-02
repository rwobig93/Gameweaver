# Woven protocol

Audience: developers and coding agents changing the Woven <-> server wire protocol.

Woven dials the server over WebSocket with mTLS and exchanges JSON text frames. The types live in `crates/gw-protocol` and carry no async runtime, so both sides share them unchanged. TypeScript for the types the UI needs is generated into `web/src/lib/protocol/gen/woven/` by `cargo test -p gw-protocol`.

## Where things live

| Path | Purpose |
| --- | --- |
| `crates/gw-protocol/src/envelope.rs` | `Envelope`, `Body`, the handshake messages, `ProtocolError`, `Envelope::{encode, decode}` |
| `crates/gw-protocol/src/version.rs` | `PROTOCOL_VERSION`, `negotiate`, `is_semver` |
| `crates/gw-protocol/src/command.rs` | `Command`, `CommandKind`, `Sensitive` |
| `crates/gw-protocol/src/event.rs` | `Ack`, `Progress`, `CommandResult`, `Event`, `Heartbeat`, `Busy`, `Receipt` |
| `crates/gw-protocol/src/inventory.rs`, `metrics.rs` | Host inventory and metrics payloads; `Inventory.warnings` (`[{kind, message}]`, additive, at most the list limit) carries standing warnings such as `isolation_none` and `ownership_drift` |
| `crates/gw-protocol/src/discovery.rs` | `DiscoveredFile` and `DiscoveredFormat` of the `discovery_scan` result, the configuration directory and extension lists both sides use |
| `crates/gw-protocol/src/install.rs` | `ManualInstallPlan` and its artifact, layout, acceptance and discovery parts, carried by `server_install` and `server_update` of manual games |
| `crates/gw-protocol/src/limits.rs` | Size limits and the `Validate` trait |
| `crates/gw-protocol/src/listener.rs` | Woven listener HTTP paths, the enroll and renew request and response bodies, session close codes |
| `crates/gw-protocol/src/files.rs` | File manager transfer channel path and chunk query, `DirEntry` and `FileKind` for `dir_listing`, path and digest checks |
| `crates/gw-protocol/src/backup.rs`, `mods.rs`, `launch.rs`, `steam.rs` | `BackupPlan` and its limits, `ModInstallPlan`, launch values and their hash, the `SteamSource` and `SteamLogin` bodies of `POST /woven/v1/steam/source` |
| `crates/gw-protocol/src/console.rs`, `b64.rs` | The console text cleaner shared by Woven and the server, base64 helpers for chunked content |
| `crates/gw-protocol/src/browser.rs` | Browser WebSocket and notification types (see [realtime.md](realtime.md)) |
| `crates/gw-protocol/tests/it/roundtrip.rs` | Property round-trip tests and limit tests |

## Envelope

Every frame is `{ "v", "id", "correlation_id"?, "seq", "sent_at", "body": { "type", "data" } }`.

- `v` is the protocol version the sender speaks; `seq` counts the sender's frames per connection from 1; `sent_at` is Unix milliseconds.
- `correlation_id` points at the frame an answer belongs to.
- `Envelope::decode` rejects frames over 1 MiB before parsing, maps unknown types and bad JSON to `ProtocolError::Malformed`, then validates limits. `Envelope::encode` validates and refuses oversized frames. Neither panics on hostile input.

## Handshake and versioning

1. Woven sends `hello` (version, supported protocol range, host facts, capabilities, mirrored update helper outcome, failed versions).
2. The server calls `version::negotiate` and answers `welcome` (chosen protocol, heartbeat interval, host id, database-restored flag) or `reject` (`update_required`, `revoked`, `unsupported`).

The server accepts the protocols from `MIN_PROTOCOL_VERSION` to `PROTOCOL_VERSION`, both 2 now. Protocol 1 is Woven 0.1.0: it gets `update_required` with `MIN_PROTOCOL_RELEASE`, the first release that speaks an accepted protocol. A breaking change bumps `PROTOCOL_VERSION`; additive changes (new optional fields with `#[serde(default)]`, new variants Woven never receives from older servers) do not. Before 1.0.0 a breaking change raises `MIN_PROTOCOL_VERSION` and `MIN_PROTOCOL_RELEASE` with it, and nothing is translated for older hosts. From 1.0.0 the server also supports the protocol before the current one (N-1), so a fleet updates server first. A capability in `hello` gates a field an older Woven would parse and then act on wrongly (`console_steps`, see [Lifecycle](#lifecycle)). Raise `MIN_WOVEN_VERSION` to drop a release whatever protocol it speaks.

## Message catalog

| Body type | Direction | Purpose |
| --- | --- | --- |
| `hello`, `welcome`, `reject` | both | Handshake |
| `command` | server to Woven | Leased work (`lease_secs`, `attempt`, `kind`) |
| `ack` | Woven to server | Command taken |
| `progress` | Woven to server | Phase, percent, message |
| `result` | Woven to server | `succeeded`, `failed{code, message}` or `canceled`, with optional typed data |
| `event` | Woven to server | `server_state`, `console_lines`, `console_mark`, `host_metrics`, `server_metrics`, `inventory`, `log` |
| `heartbeat` | Woven to server | Commands in progress; the server extends their leases |
| `busy` | server to Woven | Hold ingest messages (`maintenance`, `db_restored`) and resend after `retry_after_secs` |
| `receipt` | server to Woven | Envelope ids (1 to 256) of `progress`, `result` and `event` frames the server has handled; Woven deletes them from its outbox |

Command kinds: server install, update, rollback, uninstall, start, stop, restart, kill; config apply; launch values set; port status; console input; RCON; backup create, restore, delete, read; file list, read, write, delete, rename, mkdir; repair permissions; mod install, uninstall; log fetch; Woven update; inventory refresh; Steam Guard code; desired state sync; cancel (stop another command).

## Limits

Defined in `limits.rs`: frame 1 MiB, receipt 256 ids, console batch 256 lines, console line 4 KiB, names 128 bytes, messages 4 KiB, paths 4 KiB, file chunks 512 KiB of base64, 16 config files of 128 KiB. Every message type implements `Validate`. Path fields are checked for shape only; the receiver confines them to the server directory.

## Security

- Commands never carry executable command lines; launch details come from validated game definitions.
- Secrets in payloads (console input lines, RCON commands, config file content, Steam Guard codes) use `Sensitive<T>`, whose `Debug` prints `Sensitive(<redacted>)`

## Sessions

The server side lives in `crates/gw-server/src/woven/`: `listener.rs` (TLS, routes, certificate check), `session.rs` (one connection) and `hub.rs` (live sessions and routing). Tests are in `crates/gw-server/tests/it/woven_listener.rs`. Woven's side is `crates/gw-woven/src/conn/` (see [woven](woven.md#connection)); its end-to-end tests against this listener are in `crates/gw-woven/tests/it/conn.rs`.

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
| Inbound handler | 1024 frames queued per handler | A handler that does not take a frame within 10 seconds closes the session (1013) and the frame is not receipted; Woven resends from its outbox |

Woven should pace outbox replay below the inbound rate, or a large backlog ends the session every time it reconnects.

### Delivery

Woven keeps every `progress`, `result` and `event` frame in its outbox until a `receipt` names the frame's envelope id. The server sends the receipt on the session that carried the frame, once every inbound handler subscribed to the frame's kind has dropped it ([`Inbound`](../../crates/gw-server/src/woven/hub.rs)):

- A handler drops a frame only after what it carried is committed, or after deciding to ignore it: a duplicate, a late answer, an answer for an unknown command or another host's command. Ignored frames are receipted too, so Woven stops sending them
- A handler that could not take the frame calls `Inbound::withhold` (a database error, or ingest closed while the server answers `busy`); a frame a handler never received because the session closed for a stalled handler is withheld as well. Withheld frames are not receipted and Woven sends them again
- A kind with no subscriber is receipted at once
- `ack` and `heartbeat` frames are not kept by Woven and get no receipt
- Handled ids gather for 100 ms and go out in `receipt` frames of up to 256 ids; up to 4096 ids wait per session, more are dropped and come back as repeats. Ids handled after their session ended are dropped too. Receipts already gathered are sent before a close frame
- Woven deletes rows in id order and sends every row not yet deleted again after a reconnect, a `busy`, or 30 seconds without the oldest row's receipt

Delivery is at least once, so every handler treats repeats as harmless. A subscriber must read promptly and must not keep a frame after handling it, or its receipt waits with it.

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
| `send(host_id, Outbound)` | Queue a `command` or `busy` frame (receipts are sent by the session itself), waiting up to 10 seconds for room; `NotConnected`, `Backpressure` (the session was closed), `NotServerMessage` or `Invalid` otherwise |
| `try_send(host_id, Outbound)` | The same without waiting; a full queue is `Backpressure` and leaves the session open |
| `is_online`, `presence`, `online_hosts` | Live sessions: session id, connect time, protocol, the `hello` (version, capabilities, update outcome), peer address |
| `subscribe_inbound(InboundKind)` | Every inbound frame of one kind (`ack`, `progress`, `result`, `heartbeat`, each `event` kind) as `Arc<Inbound>` with the host id from the certificate; drop it once handled, or `withhold` it, as [Delivery](#delivery) describes |
| `subscribe_presence()` | Sessions starting and ending, for work that runs on connect |
| `disconnect`, `close_all` | End sessions with a `CloseReason` |
| `last_error(host_id)`, `unattributed_errors()` | Diagnostics: the last failure per host (TLS, certificate, handshake or session stage) and recent failures that name no host |

Presence changes are also published on the `host:{id}` topic as `host_presence` events. `hosts.last_seen_at` is written at most once a minute per host.

## Command queue

`crates/gw-server/src/woven/commands.rs` (`CommandService`, the kind policy, hooks, Woven answer handling, lease expiry) and `woven/dispatcher.rs` (claiming and sending) keep a durable queue in the `commands` table (`crates/gw-db/src/repo/commands.rs`). `WovenState::commands()` returns the service; the listener starts the dispatcher. Tests are in `crates/gw-server/tests/it/woven_commands.rs` (the fake Woven in `crates/gw-testkit/src/fake_woven.rs`; `tests/support/woven_session.rs` keeps only the server side) and `crates/gw-db/tests/it/commands_repo.rs`.

### Lifecycle

```mermaid
stateDiagram-v2
    [*] --> queued: enqueue
    queued --> dispatched: claim and send
    queued --> canceled: cancel
    queued --> expired: deadline passed
    dispatched --> queued: send failed (attempt returned) or lease lapsed, retryable
    dispatched --> acked: ack
    dispatched --> running: progress
    acked --> running: progress
    acked --> queued: lease lapsed or woven_restarted, retryable
    running --> queued: lease lapsed or woven_restarted, retryable
    dispatched --> succeeded: result
    acked --> succeeded: result
    running --> succeeded: result
    running --> failed: result or woven_restarted, not retryable
    running --> canceled: result canceled
    running --> expired: lease lapsed, no attempts left
    expired --> succeeded: late result (completed_after_expiry)
    expired --> failed: late result
    succeeded --> [*]
    failed --> [*]
    canceled --> [*]
```

- Every transition is a compare-and-set on the expected states. A `result` is accepted from `queued`, `dispatched`, `acked`, `running` and `expired`; one for a command already `succeeded`, `failed` or `canceled` is ignored, so duplicates are harmless.
- `ack`, `progress`, `result` and heartbeat ids count only from the host the command belongs to; anything else is dropped and audited as `woven.command_rejected`. `server_state` events for a server not assigned to the host are audited as `woven.server_state_rejected`; consumers check `CommandService::server_on_host`.
- A partial unique index allows one mutating command per server in `dispatched`, `acked` or `running`. The dispatcher takes each server's oldest queued mutating command; a claim that loses the race leaves the command queued. Bypass and read-only kinds skip the index.
- The lease is 60 seconds from dispatch, `ack`, `progress` or a heartbeat listing the command, and never shrinks. The `commands.lease_expiry` job runs every 15 seconds: a lapsed command with attempts left goes back to `queued` with its id (a pending cancellation ends it as `canceled`), otherwise it becomes `expired` and its actor gets a notification. The job pauses while Woven ingest is closed (`CommandService::set_ingest_open`); reopening renews every active lease.
- While ingest is closed, `result` and `progress` frames are withheld unhandled and the host is answered `busy` `maintenance` with `retry_after_secs` 5, at most once a second per host. A handler error withholds the frame as well, so Woven sends it again.
- `woven_update` is resumable: its lease is a fixed 15-minute deadline from dispatch that heartbeats cannot extend, `woven_restarted` does not end it, and the next `hello` decides it (`woven_version` equals `expect_version` or the helper outcome is `confirmed` -> `succeeded`; `rolled_back` -> `failed` `update_rolled_back`; `failed`, or the version in `failed_versions` -> `failed` `update_failed`). Otherwise it expires at the deadline.
- `steam_guard_code` must be delivered within 5 minutes of being queued; `console_input` and `rcon_command` within 30 seconds (`CONSOLE_TTL`), so input typed while a host is offline never runs later.
- Launch steps other than a server's primary are named by their key next to the server id (`launch::is_step_key`: 1 to 64 of `A-Z a-z 0-9 _ - .`); a missing `step` means the primary. `console_input` takes an optional `step` and Woven writes the line to that step's stdin only when it recorded a launch of that step for that server (`step_not_running` otherwise); `rcon_command` has none, RCON belongs to the primary. `console_mark` and `console_lines` carry an optional `step`. `server_state` carries `degraded_steps`, the keys of the steps that are down while the primary runs (omitted when empty; `detail` says `degraded: <keys>` for people). `command.server_id` is always a server id: a step's channel id (`launch::step_channel`) is the shim's identity on the host only and fails `unknown_server`. All four are optional fields, so older peers parse them.
- Capabilities in `hello` (`envelope::capability`) gate a field an older Woven would parse but ignore wrongly. `console_steps`: Woven routes `console_input.step`. The server refuses step input to a host whose live session did not announce it (409 `unsupported_on_host`), because an older Woven would write the line to the primary. `start_profile`: Woven applies `profile` of a start or restart, see [Start with a profile](#start-with-a-profile). `config_remove`: Woven takes the items of `config_apply` marked `remove` out of the file. The server refuses such a configuration for other hosts (409 `woven_too_old`), because an older Woven would write an empty value.
- A kill always runs once queued: `POST /api/v1/activity/{id}/cancel` on a `server_kill` answers `409 not_cancelable` like any other non-cancelable kind. Woven cancels whatever target it is asked to, so it needs no kill-specific rule.
- The `commands.retention` job runs daily and deletes commands in `succeeded`, `failed`, `canceled` or `expired` that finished more than `commands.retention_days` ago (admin-only runtime setting, default 30, 1 to 365), with their sealed fields. Open commands are never deleted, and a command whose cancellation is still open is kept until it ends.
- `GET /woven/v1/files/{file_id}` (`woven/downloads.rs`) streams a manual game file to a host with a client certificate. It answers 403 unless the host holds an active `server_install` command for the file's game (or a registered `DownloadGate` admits it, which is how server updates plug in), supports one `Range` per request, and sets `ETag` to the file's SHA-256 and `Content-Disposition: attachment`.
- `PUT` and `GET /woven/v1/transfers/{transfer_id}` (`servers/files.rs`) carry file manager content. `file_read` names a transfer the host `PUT`s the file into, in order, in chunks of at most 1 MiB (`offset`, `size`, `modified_at`, `eof` in the query; 204 accepted, 404 unknown or another host's, 409 out of order, 413 too large, 410 the reader is gone). `file_write` names a transfer the host `GET`s once; the content must match the command's `size_bytes` and `sha256`. Results are `file_sent`, `file_written`, `dir_listing` and `permissions_repaired`; no file content is ever in a frame.
- `GET /woven/v1/install/files/{name}` (`woven/install.rs`) serves the server's Woven bundle to the install scripts before a host has a certificate; a presented certificate is ignored. `name` is `woven-bundle.json`, `woven-bundle.json.minisig2` or an artifact key the verified bundle lists (`woven-<kind>-<target>`, `update-helper-<kind>-<target>`, `install-sh`, `install-ps1`, `verifier-<target>`). Order: the per-address install window (30 a minute, separate from enrollment; 429 with `Retry-After`), then the enrollment token from `Authorization: Bearer` only, admitted without being consumed and counted per token up to 32 (`enroll_token_downloads`); every refusal is byte-identical to a refused `POST /woven/v1/enroll` (401 `enrollment refused`). After admission: 503 `bundle_unavailable` unless the bundle is verified, 404 for any other name, 503 `install_busy` with `Retry-After` when the 4 installer download slots (shared with the signed-in download) are taken. The file streams with `Content-Length`, `application/octet-stream`, `nosniff` and `no-store`, re-hashed through the open handle first. Artifact downloads are audited as `host.install_download` on behalf of the token creator, with the token row id, never the token.
- `GET /woven/v1/install/script/install.sh` and `GET /woven/v1/install/script/install.ps1` (`woven/install.rs`) serve the two install scripts to anyone, without a certificate or token, because the copied install command downloads the script before anything asks for the token. They are two literal routes, so no part of the request names a file. Order: a per-address window of their own (30 a minute for both together; 429 with `Retry-After`), then 503 `bundle_unavailable` unless the bundle is verified, with the same body whatever the reason. The bytes are the ones kept in memory when the bundle was verified; they hold none of the 4 download slots and are not audited. The command checks the script's SHA-256, which the signed-in page got from the same bundle, before it runs it.

### Config apply payload

A `config_apply` command lists `files`, each with a `path` relative to the server directory and either `content` (the whole file) or an `edit`: `format` (`ini`, `json`, `xml`, `raw`, `deleted`), `mode` (`merge`, `overwrite`), `items` (`path`, `category`, `key`, `value`, `duplicate_key`), `max_bytes`, `restart_required` and `resource`. Item values and file content are sealed like other secrets. The result data is `config_applied` with `config_hash`, `restart_required` and one entry per file (`path`, `resource`, `sha256`, `changed`). Items are at most 4096 per file. How they are placed is described in [game definitions](game-definitions.md#config-file-formats).

### Start with a profile

`server_start` and `server_restart` carry an optional `profile` (`StartProfile`): `definition` (the whole resolved definition), `files` (as in `config_apply`) and `values` (as in `launch_values_set`). Files and values are sealed like in those commands. Woven applies the three together before it starts the game and answers with `profile_held`, so the server knows what the host has.

`first_start` (default false) in both says that a signed-in person asked for this start, so the [step before the first start](woven-runtime.md#step-before-the-first-start) may make a missing file. The server sets it only for a request with a browser session. Without it Woven refuses with `first_start_needed`, a restart before the server is stopped; `server_install`, `server_update` and the mod commands refuse a running server the same way. An older Woven ignores the field.

| Woven | Server sends | Effect |
| --- | --- | --- |
| Announces `start_profile` | One start with the whole profile | The change arrives with the start |
| Does not | `config_apply` and `launch_values_set`, then a start, as before; nothing of a profile that needs the definition | The host keeps the whole previous profile until an install or update |

- When a part cannot be applied, Woven puts back what it changed and fails with `profile_not_applied`. The server still starts as before.
- When it cannot put everything back, or stops in between, the rest is kept sealed and the next start finishes it first. A start that cannot do so fails with `profile_incomplete`, and so does every later one until the rest is applied or replaced by a whole profile.
- A server that is running already keeps its profile: the start answers `profile_held` only when definition, files and values are the same as those the host has.
- The server also refuses a create, install or update with 409 `woven_too_old` when the catalog entry of the game, the resolved definition of the server (`entry::woven_for`) or the format of the file (tar.xz, also of a mod) needs a newer Woven. This happens before anything is queued, so a running server is not stopped for it. Such a host gets no `config_apply` and no `launch_values_set` either and keeps its whole old profile ([game definitions](game-definitions.md#a-profile-for-a-newer-woven)).
- Woven checks a whole frame and drops one that breaks a rule, without an answer. A launch value with a name it does not know is such a break: the command would hold back the start behind it until its lease and its three attempts are over, and more than 16 such frames end the session. So `game_token`, which came with 0.3.0, is left out for a Woven that is older or whose version cannot be read, when the values are collected and again when a command goes out (`servers/launch_values.rs`). Unknown fields are ignored by every Woven. A new name in a list like this needs the same guard.

### Manual install plan

`server_install` and `server_update` carry an optional `manual` field (`ManualInstallPlan`); it is absent for Steam games and older senders, so the field is additive. When present, Woven installs from it alone:

- `version` - the version recorded for the build (name rules, at most 128 bytes)
- `artifact` - `source` (`{"type": "server_file", "file_id"}` for a file in the server's store, or `{"type": "vendor", "url", "allowed_hosts"}`), `hash_kind` (`sha256`, or `sha1` for vendor files only), `hash` (lower-case hex of the right length) and `max_bytes` (1 to 64 GiB)
- `layout` - `{"type": "binary", "path"}` with a relative path outside `.gameweaver`, or `{"type": "archive", "strip_components", "max_extracted_bytes"}` with at most 16 stripped components
- `requires_acceptance` and `acceptance` (`by`, `at`) - the license acceptance the server recorded; Woven refuses a plan that needs one without it
- `discovery` (`enabled`, `delay_secs` 1 to 600, `stop_after`) - optional first-run discovery
- `stop_first` - stop a running server before files change
- `definition` - the resolved game definition as a JSON object of at most 256 KiB; Woven stores it with the server and launches from it

Vendor URLs must be `https` without user info, at most 2048 bytes, and their host must match one of 1 to 16 `allowed_hosts` (lower-case names or `*.domain` wildcards, never bare addresses). Unknown `source` and `layout` types do not parse. The receiver still confines every path to the server directory.

`server_rollback {server_id}` puts back the files the last manual install or update replaced; the server must be stopped, and Woven answers `failed` `no_previous` when nothing is kept or there was no version before. Woven 0.2.0 and older remove the game after a first install, so the server does not send it to them without a record of an earlier version.

### Woven update payload

`woven_update {manifest, artifact_url, signature, artifact_key}`, queued by `POST /api/v1/hosts/{id}/woven-update` (or the bulk route) and the automatic rollout:

- `manifest` - the signed manifest as published: the bundle's `woven-bundle.json` (source `server`) or the release manifest from the update check's cache (source `release` or the release fallback); at most 64 KiB
- `signature` - its detached `.minisig2` signature, at most 16 KiB; Woven checks it with its embedded keys only
- `artifact_key` - `woven-<install kind>-<target>`, the key of the host's own build; Woven refuses any other key, and on deb and rpm hosts derives `update-helper-<kind>-<target>` itself
- `artifact_url` - the download path `/woven/v1/updates/{version}/{artifact_key}` on the Woven listener; Woven builds the path from the verified manifest version and its own key and ignores the host part

`signature` and `artifact_key` were added later and default to empty, so an older sender still parses; Woven refuses an update without them (`update_refused`, `artifact_key_mismatch`).

`GET /woven/v1/updates/{version}/{artifact_key}` serves a host only while it has an active (`dispatched`, `acked` or `running`) `woven_update` whose `expect_version` is `version` and whose key is `artifact_key` (or the helper package derived from it); anything else, including a request without a client certificate, is 404. The file comes from the verified bundle when the command carries the bundle's manifest byte for byte, else from the release cache, which the server fills in the background and re-hashes against the manifest on every open (a file that does not match is deleted and fetched again). At most four update downloads run at a time; more, and a release file still being fetched, are answered 503 `update_busy` or `update_preparing` with `Retry-After: 5`, which Woven retries for up to 10 minutes. Woven's failure codes are `update_refused`, `artifact_key_mismatch`, `unmanaged_install`, `download_failed`, `busy` (the drain timed out), `update_in_progress`, `staging_failed`, `helper_unavailable` and `update_failed`.

### Backups

- `backup_create {server_id, backup_id, plan}` - `plan` (`BackupPlan`) holds `include` (1 to 64 relative paths, no `.`/`..` segments, no leading separator), `exclude` (at most 64 globs of 256 bytes) and an optional `quiesce` (`before`, `after`: at most 16 console lines each; `wait_secs` at most 300; `via` is `console` (default) or `rcon`; `steps` names at most 4 launch steps that get the console lines, the primary one without any). When the definition on the host does not know one of the `steps`, the steps that definition names for its backups get the lines, or its primary one; a step that does not run is left out. Woven answers `ResultData::Backup {backup_id, size_bytes, sha256, files, skipped, skipped_total, unsent}`; `skipped` lists at most `MAX_BACKUP_SKIPPED` entries (`path`, `reason`), `unsent` the `before` commands that did not reach the running game (`step`, `command`, `reason`)
- `backup_restore {server_id, backup_id, source_server_id?, sha256, include}` - restores the archive of `source_server_id` (default `server_id`) into `server_id`; `sha256` is the digest the server recorded and is checked before any file changes (`backup_corrupt`). A path of `include` without a copy in the archive stays as it is on the host; a Woven older than this rule removes it, so the server leaves out the paths the backup reported as skipped
- `backup_delete {server_id, backup_id}` - `server_id` is the source server; succeeds when the archive is already gone
- `discovery_scan {server_id}` - read-only walk of the server directory (breadth first, depth 8, 50,000 entries) that answers `ResultData::DiscoveryScan {files, truncated, skipped}`: at most `MAX_DISCOVERED_FILES` (1,024) candidates, each `{path, size_bytes, format, executable}`. Candidates are top-level `.exe` files, top-level `.sh` files and executable files without an extension, and configuration files (`ini`, `cfg`, `json`, `xml`, `properties`, at most 1 MiB, top level, one folder down or below a `CONFIG_DIRS` folder). `format` (`ini`, `json`, `xml`, `properties`, `text`, `binary`) comes from the first 4,096 bytes of a configuration file; those are read only from files owned by the game account, the SteamCMD account or Woven's account (`TrustedOwners`), others count in `skipped`. Links, special files and `.gameweaver` are never listed. Nothing is executed
- `backup_read {server_id, backup_id, offset, max_bytes}` - one chunk (1 to `MAX_BACKUP_CHUNK_BYTES`) as `ResultData::FileContent`, for downloads; `backup_not_found` when the archive is missing

### Kind policy

<!-- sync:command-kinds -->

| Kinds | Serialized per server | Retried | Attempts | Cancel needs |
| --- | --- | --- | --- | --- |
| `server_start` | yes | yes | 3 | `server.stop` |
| `server_stop`, `server_restart` | yes | stop yes, restart no | 3, 1 | `server.stop` |
| `server_uninstall` | yes | yes | 3 | `server.delete` |
| `backup_create`, `backup_delete` | yes | yes | 3 | `server.backup` |
| `server_install`, `server_update`, `server_rollback`, `config_apply` | yes | no | 1 | `server.edit` |
| `backup_restore` | yes | no | 1 | `server.backup` |
| `file_write`, `file_delete`, `file_rename`, `mod_install` | yes | no | 1 | `server.files.write` |
| `file_mkdir`, `repair_permissions`, `mod_uninstall` | yes | yes | 3 | `server.files.write` |
| `launch_values_set` | yes | yes | 3 | `server.edit` |
| `woven_update` | no (host-wide) | no, resumable | 1 | `host.manage` on the host |
| `server_kill`, `cancel` | bypass | yes | 3 | not cancelable |
| `console_input`, `rcon_command`, `steam_guard_code` | bypass | no | 1 | not cancelable |
| `file_list`, `file_read`, `inventory_refresh`, `desired_state_sync`, `port_status`, `discovery_scan` | read-only | yes | 3 | not cancelable |
| `backup_read`, `log_fetch` | read-only | yes | 3 | not cancelable (30 s lifetime) |

<!-- /sync:command-kinds -->

`Failed{code: "woven_restarted"}` from an active command requeues retried kinds while attempts remain and fails the others; it never ends a `woven_update`.

### What Woven must do

- Deduplicate on `command_id`: a requeued command comes back with the same id and `attempt` + 1.
- Send `ack` on receipt, `progress` while working and exactly one `result` per command id; list the ids it is working on in every heartbeat.
- After a restart, answer every command it had taken but cannot resume with `failed` `woven_restarted`, except a `woven_update`, which the next `hello` settles.
- On `cancel {command_id}`, stop that command and answer it with `canceled`, or ignore the request when it already finished; then answer the `cancel` command itself.
- `steam_guard_code {command_id, code}` names the install or update waiting for the code.
- Woven's side is `crates/gw-woven/src/exec/` (see [woven](woven.md#executor)). Woven keeps each `result`, `progress` and `event` in its outbox until the server receipts it ([Delivery](#delivery)) and sends it again otherwise; the server must keep treating repeated results, progress and events as harmless.

### Secrets and hooks

`Sensitive` fields (console input line, RCON command, config file content, Steam Guard code) are sealed in `secrets` when the command is queued, bound to `("commands", id, "payload.{n}")`; `payload_json` holds only their ids and `command_secrets` links them. The dispatcher opens them just before sending and the secrets are deleted in the transaction that ends the command. Before that, a `PreDispatchAuthorize` hook registered for the kind (`CommandService::hooks().register_pre_dispatch`) can refuse; the command then fails with the hook's code and nothing is opened. `register_steam_owner` lets the owner of a Steam account relay Steam Guard codes besides the command's actor.

Command state is published as `activity` events on `jobs` and, for server commands, on `server:{id}`. Result data is not stored except for `file_list`, `discovery_scan` and backup results; `subscribe_finished()` delivers it in process.

### Desired state

`desired_state_sync {servers, generation}` carries, per server, `running`, `config_revision`, `start_pending` and `start_command`. `start_pending` says that a start with a profile is on its way: Woven waits up to 10 minutes for it instead of starting the server by itself with the old one. `start_command` is the id of that start, so Woven can tell a sync that was written before the start ended; it is left out when no start is pending, and a Woven without the field ignores it. The server queues it from `crates/gw-server/src/servers/desired_state.rs` when a host connects and when a desired state changes while the host is online, in chunks of at most 1024 servers; changes made while a host is offline reach it with the sync on its next connection. `generation` is the server's Unix time in milliseconds, made strictly increasing per process and taken before the state is read, so Woven can ignore a sync older than one it applied (two syncs can run at once because the kind is read-only); `0` means unordered. Woven stores the state and reconciles on its own ([woven](woven-runtime.md#reconciliation)); `server_state` events carry the reason (`user`, `reconcile`, `crash`, `boot`, `host_reboot`, `reattached`) in `detail`.
