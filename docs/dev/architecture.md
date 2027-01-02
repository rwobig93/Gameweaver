# Architecture

Audience: developers and coding agents. This page maps the components, processes, channels, trust boundaries and data flows; each section links the page that holds the detail. The generated Rust reference is described in [Generated references](#generated-references).

## Crates

| Crate | Responsibility |
| --- | --- |
| `gw-protocol` | Wire types shared by server, Woven and web client |
| `gw-common` | Shared helpers, the FFI-permitted Windows modules and the SSRF-guarded outbound HTTP client (`net` feature) |
| `gw-gamedef` | Game definitions, profile layering, placeholders, launch construction, config file merge engine, backup and mod specs: [game-definitions.md](game-definitions.md) |
| `gw-query` | Game server query probes (A2S, Minecraft): [query-probes.md](query-probes.md) |
| `gw-update` | Signed update manifests, minisign verification with the embedded release keys, anti-rollback trust state, verified staging, binary swaps and update records |
| `gw-verify` | Standalone signature checker the install scripts run; depends only on `minisign-verify` |
| `gw-update-helper` | Privileged update helper binary (root oneshot on Linux, `LocalSystem` service on Windows): re-verifies, applies, health-checks and rolls back server and Woven updates: [ADR 0004](adr/0004-privileged-update-helper.md) |
| `gw-db` | Repository traits with SQLite (default) and PostgreSQL backends |
| `gw-server` | Server binary: HTTP API, web UI hosting, orchestration |
| `gw-woven` | Woven host service binary: enrollment, the mTLS session, command executor, native runtime, SteamCMD, installs, backups, files, mods, console: [woven.md](woven.md) |
| `gw-shim` | Per-server supervisor binary that owns a game's stdio and console log and dials Woven's local runtime endpoint. Woven links its IPC, spec and exit-record modules without the `shim` feature |
| `gw-testkit` | Dev-only test helpers: the configurable fake Woven, throwaway CAs and forged certificates, the doc-sync reader, the `tls_smoke` binary: [testing.md](testing.md#woven-and-shim-tests) |

Outside `crates/`: `web/` is the React SPA (embedded into `gw-server` in release builds), `packaging/` holds the systemd units, polkit rules, tmpfiles configuration, the server Dockerfile and compose example (distroless, non-root, carries the Woven bundle; see [release-builds.md](release-builds.md#server-image)) and reverse proxy examples, `keys/` the release public keys, `scripts/` the development and CI scripts. The full layout is [.agents/project-map.md](../../.agents/project-map.md).

TLS uses rustls with aws-lc-rs as the only crypto provider: [ADR 0001](adr/0001-tls-crypto-provider.md).

Updates are applied by a separate privileged helper that the component starts through a one-unit polkit rule or a one-service SCM DACL and that trusts nothing the component wrote: [ADR 0004](adr/0004-privileged-update-helper.md).

Game servers run under a per-server shim owned by the OS service manager so they survive Woven restarts and updates: [ADR 0003](adr/0003-persistent-game-processes.md). They run as the low-privilege account `gameweaver-game`, which cannot reach Woven state, backups or SteamCMD files: [ADR 0002](adr/0002-game-process-isolation.md).

Unsafe code is denied workspace-wide. Only `gw-woven`, `gw-shim` and `gw-common` may opt in, using `#[allow(unsafe_code)]` on dedicated FFI modules and a `// SAFETY:` comment on every `unsafe` block.

## Data flow

Woven opens every connection to the server, so game hosts need no inbound ports for management. Game ports are separate and are managed per server (port ranges, allocator, reachability checks).

```mermaid
flowchart LR
    Browser[Browser: React SPA served by gw-server] -->|HTTPS, cookie session or API token| Server[gw-server]
    Browser -.->|WebSocket /api/ws| Server
    Server --> DB[(SQLite or PostgreSQL)]
    Server -->|SSRF-guarded HTTPS, SMTP| Outside[Update source, Steam, vendor hosts, webhooks, mail relay]
    Server -->|start unit or service, spool files| Helper[gw-update-helper]
    Woven[gw-woven] -->|mTLS WebSocket and HTTPS, Woven-initiated| Server
    Woven --> WDB[(woven.db and runtime.db)]
    Woven -->|start unit or service, spool files| Helper
    Woven -->|local IPC, HMAC handshake| Shim[gw-shim per server]
    Shim -->|stdio| Game[Game server process]
    Woven -->|systemd unit or named job| Shim
    Woven -->|as gameweaver-steam| Steam[SteamCMD]
```

### Processes

| Process | Account | Runs |
| --- | --- | --- |
| `gw-server` | `NT SERVICE\GameweaverServer` (Windows zip install) or the account the installer or unit sets | HTTP API, SPA, browser WebSocket, background jobs; a second listener (`woven.bind`, default port 7443, TLS 1.3) for Woven |
| `gw-woven` | `gameweaver-woven` (Linux) or `NT SERVICE\GameweaverWoven` (Windows) | Enrollment, the session to the server, command executor, reconciler, native runtime, file, backup, mod and install work |
| `gw-shim` | `gameweaver-game`, owned by the OS service manager (`gw-game@<server>.service` on Linux, a named job on Windows) | One per running server; survives Woven restarts |
| game server | `gameweaver-game` | Untrusted code; cannot reach Woven state, backups or SteamCMD files |
| SteamCMD | `gameweaver-steam` (through `gw-steam@.service` on Linux) | Install and update of Steam games |
| `gw-woven backup-task`, `steam-task` | Woven's account or `gameweaver-steam` | Hidden subcommands: backup archive work in a low-priority child, the SteamCMD relay |
| `gw-update-helper` | root (`gameweaver-update@<component>.service` on Linux) or `LocalSystem` (`GameweaverUpdateServer`, `GameweaverUpdateWoven` on Windows), started only by the component's own account | Verifies the request in the component's spool, applies the update, waits for health, rolls back; keeps the authoritative trust state |

### Channels

| Channel | Transport and authentication | Carries |
| --- | --- | --- |
| Browser to server | HTTPS; IP allow and deny rules first, then session cookie with CSRF header, or `Authorization: Bearer gw_...` API token; MFA gate and step-up on sensitive groups | REST under `/api/v1`, `GET /api/openapi.json`, the SPA |
| Browser WebSocket | `/api/ws`, session cookie only, `Origin` checked | Live events by topic: [realtime.md](realtime.md) |
| Woven session | `wss://<woven.public_host>:7443/woven/v1/ws`, client certificate issued by the server's internal CA | Commands down; acks, progress, results, events, heartbeats and receipts: [protocol.md](protocol.md) |
| Woven HTTPS routes | Same listener. `POST /woven/v1/enroll` and `GET /woven/v1/install/files/{name}` (bundle files for install scripts) take an enrollment token and need no certificate; `GET /woven/v1/install/script/install.sh` and `install.ps1` need neither; the others need an admitted certificate: `POST /woven/v1/renew`, `GET /woven/v1/files/{file_id}` (manual game files), `PUT` and `GET /woven/v1/transfers/{id}` (file manager content), `POST /woven/v1/steam/source` (SteamCMD login for a command the host holds) | Bulk bytes and credentials that must not travel in frames |
| Woven to shim | Unix socket or named pipe; peer checked against the runtime record, then a mutual HMAC proof with a per-launch secret | Console lines up, stdin and stop requests down: [woven-runtime.md](woven-runtime.md#game-server-shim-and-runtime-ipc) |
| Woven to OS | `systemctl` and D-Bus under a polkit rule (Linux), job objects and `CreateProcessAsUserW` (Windows) | Start, stop and kill of game units, SteamCMD tasks |

### Request path of the browser listener

`app::build_router` stacks the layers of the browser listener; a request passes them outermost first:

1. Security headers (`http/headers.rs`) and the request context (`x-request-id`), so every answer, refusals included, carries both
2. Sensitive-header redaction and the trace span (`telemetry.rs`)
3. IP rules (`http/ipfilter.rs`): local clients pass, then deny rules, then allowlist mode; a refusal is a generic `403 forbidden`. No body is read, no session is looked up and no handler runs for a refused address
4. Body limit and request timeout (`app.rs`)
5. CSRF check (`auth/csrf.rs`)
6. Routing, then the authorization guard (`rbac/routes.rs`) with the session or API token, the MFA gate and the route policy, then the handler

The Woven listener (`woven/listener.rs`) is a separate router with mutual TLS and has no IP rules.

The client address is resolved once per request by `client_ip::ClientIpResolver`, the same resolver throttling, audit and sessions use. The socket peer is the client unless the peer is in `http.trusted_proxies`; then the right-most `X-Forwarded-For` entry (or `Forwarded: for=`, when there is no `X-Forwarded-For`) that is not itself a trusted proxy is the client, and an unparsable entry keeps the peer. Forwarding headers from any other peer are ignored, raise the `proxy_misconfigured` flag behind the Admin proxy banner and log a rate-limited warning. A client is local only when the resolved address is loopback and the request carried no forwarding header, so a same-host proxy missing from `http.trusted_proxies` never makes remote clients local. Details: [security-accounts.md](security-accounts.md#ip-rules).

### Flows

```mermaid
sequenceDiagram
    participant B as Browser
    participant S as gw-server handler
    participant Q as commands table
    participant H as Dispatcher and WovenHub
    participant W as Woven executor
    B->>S: REST request
    S->>S: check permissions, write desired state
    S->>Q: enqueue (queued)
    H->>Q: claim per server, in order (dispatched)
    H->>W: command frame with a lease
    W->>H: ack
    W->>W: journal, run the handler
    W->>H: progress (running)
    W->>H: result
    H->>Q: settle (succeeded, failed or canceled)
    H->>W: receipt, Woven drops the outbox rows
    S-->>B: events on /api/ws (server:{id})
```

The states, leases, retries and expiry are in [protocol.md](protocol.md#lifecycle).

- Server actions: a handler calls `ServerService`, which checks permissions, writes the desired state and enqueues a command in the durable `commands` table. The dispatcher claims it per server in order and sends it over the session; Woven journals, acks, runs the handler and answers `progress` and `result`. Both sides repeat harmlessly: results sit in Woven's outbox until the server receipts them. A lapsed lease requeues or expires the command. Details: [protocol.md](protocol.md#command-queue) and [woven.md](woven.md#executor)
- Desired state: the server sends `desired_state_sync` on connect and on change. Woven's reconciler re-attaches to running shims after a restart or host reboot, restarts crashed servers under a crash-loop policy and reports `server_state` events: [woven-runtime.md](woven-runtime.md#reconciliation)
- Create and install: the create wizard calls `POST /api/v1/servers`; one transaction runs the guards (idempotency replay, the host's operating system, host availability, currency balance), inserts the server and its override profile, then the effects (port allocation, owner grant, currency debit, idempotency record) and stores the `server_install` command, so a rolled back create leaves nothing behind (`servers/create.rs`). The operating system guard reads the game's systems again and keeps them from changing until the server is stored; `catalog/systems.rs` holds that rule for every path. The host availability guard locks the host row and enforces the host's server limits and resource reserves; the currency debit and its ledger row commit with the server. Deleting a server refunds its charge once when the removal completes, and an ownership transfer moves the charge together with the owner (402 and no change when the new owner cannot pay): [currency and hosts](#currency-and-host-allotment). Install runs as `server_install`: Steam games through SteamCMD as `gameweaver-steam` with the Steam Guard pause, manual games from a file the host pulls from the server (or an allowlisted vendor URL) with hash check, safe extraction and rollback. Config files are rendered on the server from the effective definition and pushed with `config_apply`; launch values (ports, names, passwords, limits) are pushed sealed and compared by hash for drift. See [game-definitions.md](game-definitions.md#config-push)
- Install that waits for a file: version checks and downloads of manual games run only while the game has a server (`GameFileRepo::wanted_checks`; one that is being deleted does not count), so the first install often finds no file. The command then stays `queued` with a row in `install_waits` that holds it back from the dispatcher, until the check has downloaded the file, the check failed or the time limit passed. `catalog/manual/game_checks.rs` runs one check per game at a time in all server processes, for the hourly job and for waiting installs. The plan, the license check and the record of the sent profile are made when the file is there. The rules are at the top of `servers/install_wait.rs`
- Console: the shim feeds Woven, which cleans, de-duplicates and batches lines into `console_lines` events. The server keeps a 2,000-line buffer per server and publishes on `console:{id}` (and `console:{id}:{step}` for extra launch steps). Input and RCON go back as short-lived `console_input` and `rcon_command` commands
- Files and logs: the file manager queues `file_*` commands; content moves over the transfer routes with single-use 60 second tokens, never in frames. Logs come from `log_fetch` limited to files the definition names
- Backups: `backup_create` makes a tar and zstd archive under the host's `backups_root`; the server records size and hash in `backups`, enforces retention and runs `backups.schedule`. Restore verifies the hash before any file changes. Downloads pull `backup_read` chunks
- Game catalog: the job `catalog.sync` fetches the signed catalog repository, checks it, keeps it as the copy in use and applies its entries to the games that follow them, one transaction per game. An entry that would leave a server with a new issue is not applied. Then it adds the games that are missing, when `catalog.auto_add` is on; the job `catalog.add_all` does the same when somebody asks: [game-definitions.md](game-definitions.md#catalog-sync)
- Texts of games: the job `games.images` also asks the Steam store for the texts of games that follow a catalog. `catalog.details_source` decides between them and the entry, and a text that is in neither source stays: [game-definitions.md](game-definitions.md#texts-of-a-game)
- Install discovery: when a `server_install` succeeds for a server whose game's default profile has no launch step for the host's OS, or whose catalog entry nobody ran on it yet, `catalog::discovery` (started in `main`, watching finished commands) queues a read-only `discovery_scan` as the system actor. Woven walks the server directory inside its `Confined` root, reads only small configuration files owned by trusted accounts and reports candidate files; the server stores them as a pending `discovery_reports` row, ranks executables and configuration files on read and never runs anything. A person with `game.manage` previews and accepts chosen suggestions, which are added to the default profile through the normal profile rules (`api/discovery.rs`): [woven-content.md](woven-content.md#install-discovery-scan), [protocol.md](protocol.md#command-queue)
- Mods: `mod_install` and `mod_uninstall` place workshop items (through SteamCMD) or game files only inside the definition's mod directory; the server tracks them in `server_mods` and checks for updates hourly
- Delete: `DELETE /api/v1/servers/{id}` queues `server_stop` and `server_uninstall`. Woven stops every launch step, removes the server's launch files and `<servers_root>/<id>` through a confined handle (links removed, never followed) and forgets the server; backups under `backups_root` stay. Only when the uninstall succeeds does the server remove the row and run the removal hooks (currency refund, transfer token revocation, backup deletion when asked); a failure clears the deletion and the server stays. See [woven-content.md](woven-content.md#uninstall)
- Telemetry: Woven reports host inventory on connect and host and per-server metrics every 15 seconds; the server keeps live samples on `host:{id}` and `server:{id}` and per-minute rollups with retention jobs
- Scheduled tasks: the `server_schedules.dispatch` job runs due per-server schedules (restart, command, RCON, backup, update, cleanup) by queueing the same commands as the API, as the schedule's creator with permissions re-checked
- Updates: signed manifests are verified by the component and by the privileged update helper, see [security.md](security.md#update-signing) and [release.md](release.md)

### Storage

| Where | What |
| --- | --- |
| Server database (`gw-db`, SQLite by default, PostgreSQL optional) | Accounts, sessions, roles and grants, audit, jobs, settings, IP rules, secrets (envelope encrypted), hosts and certificates, commands, games, profiles, servers, ports, backups, schedules, mods, metrics rollups; see [database.md](database.md) |
| Server data dir | `gameweaver.db` (SQLite), the key encryption key `kek` unless `security.kek_file` or another source is configured, the first-run setup token, self-signed TLS material under `tls/`, manual game files under `files/`, transfer staging under `transfers/`. The internal Woven CA lives in the database |
| Woven state dir | `identity/` (client key and certificate, CA, enrolled server, local sealing key), `woven.db` (servers, outbox, local secrets, settings, mod records; restored on update rollback) and `runtime.db` (runtime records, journal, boot and reconcile state; never rolled back): [woven.md](woven.md#local-state) |
| Host game directories | `servers_root/<server>/` (game files, console log, `.gameweaver/` bookkeeping) and `backups_root/<source server>/<backup>.tar.zst` |

## Trust boundaries

```mermaid
flowchart TB
    subgraph Net[Untrusted network]
        Browser[Browser]
        Third[Third-party hosts: SteamCMD, game files, vendor URLs, version checks]
        Dest[Webhook and Discord destinations, mail relay]
    end
    subgraph SrvHost[Server host]
        Server[gw-server]
        DB[(Database and KEK)]
        SH[gw-update-helper, root or LocalSystem]
    end
    subgraph GameHost[Game host]
        Woven[gw-woven]
        WH[gw-update-helper, root or LocalSystem]
        Shim[gw-shim]
    end
    subgraph Untrusted[Untrusted code]
        Game[Game servers, mods]
    end
    subgraph CI[CI and release]
        Build[Build and package jobs] --> Sign[Signing jobs, environment production]
        Sign --> Registry[Release registry]
        Mirror[Mirror job, environment github]
    end
    GitHub[GitHub: mirror, releases]
    Browser -->|IP rules, session or token, CSRF, route policy| Server
    Server --> DB
    Woven <-->|mutual TLS 1.3, internal CA pinned at enrollment| Server
    Server -->|SSRF-guarded client| Third
    Server -->|outbound policy, signed webhook bodies| Dest
    Server -->|spool files only| SH
    Woven -->|spool files only| WH
    Woven -->|HMAC proof, confined reads| Shim
    Shim --> Game
    Registry -->|signed manifest, signed packages| Server
    Mirror -->|main, develop, v* tags| GitHub
    GitHub -->|signed manifest, signed packages| Server
```

- Browser to server: IP allow and deny rules before anything else, then sessions, CSRF protection and authorization on every resource. The client address comes only from the socket peer or, for a peer in `http.trusted_proxies`, from its forwarding header ([request path](#request-path-of-the-browser-listener)).
- Server to Woven: mutual TLS 1.3 with certificates from the server's internal CA, which Woven pins at enrollment. A rogue Woven or a rogue server is refused, a revoked host is closed, and every inbound frame is attributed to the host of the certificate, never to an id in the payload ([security.md](security.md#woven-listener)).
- Server and Woven to the update source: release builds check GitHub and ask the GitLab registry when GitHub gives no answer; `0.1.0` and servers set to it check the GitLab registry only. Neither host is trusted: updates are signed and verified before install, by the component and again by the privileged update helper, whose trust state is authoritative ([security.md](security.md#update-signing)).
- Server and Woven to the update helper: the component can only start its own helper (polkit rule or service DACL) and pass nothing but files in its spool. The helper reads the spool without following links or writing there, re-verifies the signed manifest and artifact with its embedded keys and its own trust state, and selects the artifact by its root-owned `install-kind` file and compiled target ([ADR 0004](adr/0004-privileged-update-helper.md)).
- Woven to game processes: game servers, their mods and the shim are untrusted code. They run as `gameweaver-game`, and Woven reads game-writable files only through confined, link-refusing reads ([ADR 0002](adr/0002-game-process-isolation.md)).
- CI to release artifacts: release signing and build integrity. Only four `main`-only jobs in environment `production` can read the minisign and rpm signing keys (`scripts/ci/check-environment-scope.sh`); the Woven bundle is signed before the server packages that carry it are built, and `SHA256SUMS` and both update manifests after every package exists ([release.md](release.md#packaging-signing-and-sbom)). A release dry run (a web pipeline on `develop`) signs with a throwaway key made in the job, holds no production-scoped variable and writes only to the `gameweaver-dryrun` packages ([release.md](release-dry-run.md)).
- CI to GitHub: GitLab is the source and GitHub holds a copy. Only jobs of environment `github` on protected branches get `WT_GITHUB_MIRROR_TOKEN`, which reaches every repository of its account; `scripts/lib/github.sh` confines it to this one, and no build reads anything from the mirror ([ci.md](ci.md#github-mirror)). Whoever controls the GitHub repository can withhold a release but not forge one, because the signing keys never leave the signing jobs.
- Third-party downloads (SteamCMD, game files, vendor URLs, version-check hosts): fetched through the SSRF-guarded client or an allowlist and verified by hash before use.
- Server to notification destinations: webhook and Discord URLs are chosen by Admins with `settings.manage`, sealed at rest, vetted against the outbound policy when saved and on every request (https only unless the host is on `net.allowed_private_hosts`, private and reserved addresses refused, no redirects followed, replies read up to 16 KiB and discarded). Account owners of a server or host may add personal channels under the same checks; they receive only events about entities their owner owns. Webhook bodies are signed with HMAC-SHA-256 under a per-channel secret ([realtime.md](realtime.md#notification-channels)).

### Release and signing path

```mermaid
flowchart LR
    Merge[develop to main merge] --> Prep[release:prepare: version, notes]
    Prep --> Build[Build jobs on digest-pinned images]
    Build --> W1[Wave 1: Woven packages]
    W1 --> Bundle[woven-bundle.json] --> SignB[release:sign-woven-bundle]
    SignB --> W2[Wave 2: server packages carry the signed bundle]
    W2 --> Asm[release:assemble: both update manifests, SHA256SUMS]
    Asm --> Sign[release:sign]
    Sign --> Pub[release:publish: registry, tag, release page, latest pointer]
    Pub -.-> Clients[Server, Woven, install scripts verify with the embedded keys]
```

The signing key is the only secret that decides what clients install. It reaches two `main`-only jobs through environment `production`, the rpm key two more, and the dry run and develop pipelines use throwaway keys the release binaries do not trust. Clients never trust the registry or the runner: they trust the two public keys embedded at build time, so a replaced file fails verification. Job order: [ci.md](ci.md#packaging-and-signing); files and verification: [release.md](release.md#packaging-signing-and-sbom); key custody and compromise: [release-keys.md](release-keys.md).

## Server module map

`crates/gw-server` is a library plus a thin binary (`src/main.rs`). Modules in `src/`:

| Module | Responsibility |
| --- | --- |
| `cli` | `run`, `config check`, `healthcheck` and `version` commands |
| `config` | Layered TOML and `GW__SECTION__KEY` configuration; `config/secrets.rs` loads `_file` secrets |
| `telemetry` | Log set-up, `x-request-id` middleware and request spans that never record headers or query strings |
| `error` | `ApiError` with stable codes; the request-context middleware adds `request_id` to every error body |
| `client_ip` | `ClientIp` resolver for throttling, audit and IP rules; honors `http.trusted_proxies` only |
| `app` | `AppState`, router layers (body limit, timeout, tracing), serve loop and graceful shutdown |
| `api` | Router composition root; each feature adds one `.merge(...)` line. `api/health.rs` serves `/healthz` and `/readyz`. The module also owns the OpenAPI document (`api/openapi.rs`), built from `#[utoipa::path]` handlers and checked against the route table by tests, and the shared list extractor (`api/list.rs`) |
| `http` | Serves the web UI (embedded `web/dist` in release, read from disk in debug or from `http.web_dir` / `GW_WEB_DIR`); adds CSP and security headers to every response; sends HSTS only over https; terminates TLS directly when `[http.tls]` is set (aws-lc-rs provider); applies the IP allow and deny rules and automatic blocks before routing (`http/ipfilter.rs`) |
| `crypto` | Envelope encryption of secrets at rest: KEK location and creation, rotation, and `SecretStore` |
| `database` | Opens the database and runs migrations at startup; `DbProbe` is the database readiness probe |
| `auth` | Local accounts with Argon2id passwords; sessions with hashed session ids, idle and absolute expiry and rotation; CSRF middleware as the innermost router layer; `CurrentSession` and `MaybeSession` extractors; `SessionHub` broadcasts `SessionRevoked` events when sessions end. MFA lives in `auth/mfa.rs` (TOTP, recovery codes, a gate run by the route guard on every request and socket) and `auth/stepup.rs` (fresh MFA within 10 minutes for sensitive groups). API tokens live in `auth/tokens.rs`: `Authz::resolve` accepts `Authorization: Bearer gw_...` as the token's owner with grants from the cache intersected with the token's scopes. Identity-provider sign-in lives in `auth/oidc/` and creates sessions through the same MFA gate. |
| `account emails` | `auth::{password_reset,email_verification,invitations}` queue mail through `EmailService` with sealed tokens, answer requests before any lookup and require verified SMTP; routes in `api/account_email.rs` |
| `audit` | Audit events: AuditSink API, database sink with a bounded queue and batch writer, change diffs with secret redaction, retention job |
| `jobs` | Background job scheduler: interval, daily and cron schedules in the configured time zone, one run per job via a database lease, run history with progress and log |
| `events` | In-process event bus with per-topic sequence numbers and access rules |
| `ws` | Browser WebSocket at /api/ws: session-bound, origin-checked, bounded |
| `notifications` | In-app notifications and their retention; `Dispatcher` fans an event out to in-app, email (through the email outbox) and webhook and Discord channels, instance-wide or personal (`channels.rs`, `dispatch.rs`, `email_channel.rs`, `templates.rs`); `audience.rs` resolves the entity owner plus the accounts watching it (`server_watches`, `host_watches`, set through `api/watches.rs`) that can still view it, so administrators are told only about what they own or watch, and the producers are the crash handler in `servers/events.rs`, backup settlement in `servers/backups.rs` and the host presence watcher `hosts/offline.rs` (data flow: a state change in Woven or the hub -> producer -> `Audience` (owner + watchers) -> `Dispatcher` -> bell, email outbox, delivery queue); `delivery.rs` is the supervised worker that sends queued channel deliveries through the SSRF-guarded client with retries and per-channel rate limits; `webhook.rs` signs and sends: [realtime.md](realtime.md#notification-channels) |
| `settings` | Runtime settings: typed definitions registered per feature, a memory snapshot read by handlers, live updates through the event bus and a 2 s change poll across processes, environment overrides that lock a key |
| `rbac` | Central authorization: API modules return rbac::Routes with a policy per method and path; the router guard refuses routes without a policy (deny by default); `Authorized<verb>` and Authz extractors; grant cache; ceiling and superset rules; role and grant management |
| `cli_admin` | `gw-server admin` recovery commands (`reset-password`, `reset-mfa`) |
| `cli_ip_rules` | `gw-server ip-rules` recovery commands (`list`, `clear [--auto-only]`, `allow <cidr>`) that change the rules in the database; a running server applies them on its next refresh |
| `email` | SMTP settings, durable outbound queue with retries (5 attempts, the delay doubling from 1 minute), templates and a staged SMTP check; `lettre` over `rustls` (`aws-lc-rs`); the outbox worker is a supervised task started in `main`; SMTP status is derived from sealed configuration digests |
| `woven` | Everything Woven-facing: internal CA and certificate issuance (`ca.rs`), enrollment tokens and host lifecycle (`hosts.rs`, `enroll.rs`), the listener (`listener.rs`: TLS 1.3, optional client certificates enforced per route), one session per host (`session.rs`), `WovenHub` (`hub.rs`: send, inbound subscriptions, presence), the durable command queue (`commands.rs`, `dispatcher.rs`), host telemetry (`telemetry.rs`), game file downloads (`downloads.rs`), the bundled Woven and its update source (`bundle.rs`, `update_source.rs`) and first-install downloads (`install.rs`): [protocol.md](protocol.md) |
| `servers` | Game servers: `ServerService` (create, actions, delete, PATCH, passwords, favorites), the ordered create hooks (`create.rs`), desired state sync, console buffer, ports and launch values, limits and drift, config push, install plans, files, logs, metrics, backups, schedules, idempotency and Steam accounts; `servers::start` registers its entity lookups and sources |
| `catalog` | Games and profiles (install discovery in `discovery.rs`: suggestion ranking, applying accepted suggestions, the finished-command watcher): validation and usage registries, Steam sync and version checks (`steam/`), the server's own copies of game images and the images admins upload (`images/`), manual games and version checks (`manual/`), the game catalog in use (`collection.rs`, `builtin.rs`) and its signed sync (`repo_sync/`), catalog export and import, portable profile and game documents, and the catalog repository tools behind `gw-server catalog` |
| `currency` | The optional server tokens currency: `ledger.rs` (signed ledger rows and the materialized balance, always in one transaction, checked arithmetic), `policy.rs` (settings, the price of a server and the create guard and effect), `mod.rs` (the `Currency` service behind the API, the refund on removal and the cost move inside an ownership transfer); routes in `api/currency.rs` |
| `users` | Account preferences (`preferences.rs`) and avatar processing (`avatar.rs`); the admin account list and lookup in `api/users_admin.rs` over the `gw-db` `UserDirectory` |
| `demo` | Only with the `demo` cargo feature, which no release or dist build enables: `gw-server demo seed` fills a throwaway database and keeps three fake hosts connected for the documentation screenshots ([testing.md](testing.md#documentation-screenshots)) |
| `hosts` | Host allotment: `allotment.rs` (visibility, limits and reserves, the `hosts.default_visibility` setting) and `availability.rs` (whether a server fits a host now: the create guard and the create-options verdicts); routes in `api/host_allotment.rs` |
| `mods` | Mod targets from the definition's `ModSpec`, workshop and game-file sources, settling from finished commands, the `mods.update_check` job |
| `service` | Running as an OS service: `HostHooks` (the stop request and the ready signal from the service host into the run loop), the Windows service in `windows.rs` (SCM entry, `service install\|uninstall\|start\|stop\|status`, directory and key file ACLs, install-kind and update helper registration): [windows-packaging.md](windows-packaging.md); on Linux `systemd.rs` reports `READY=1`, feeds the unit's watchdog and reports `STOPPING=1`: [linux-packaging.md](linux-packaging.md) |
| `updates` | Server self-update: the `updates.check` job and manifest cache (`check.rs`), pre-check, apply, rollback and boot duties (`self_update.rs`), `update-state.json` and phases (`progress.rs`), maintenance mode (`maintenance.rs`), the helper's published status (`helper_status.rs`), snapshots, restores and PostgreSQL tools (`db_snapshot.rs`, `db_restore.rs`, `pg_tools.rs`) and `gw-server backup` and `restore` (`backup.rs`); routes in `api/updates.rs` |

Startup order (`main.rs`): config -> telemetry -> update boot duties (`updates::self_update::prepare_boot`: a pending database restore runs before any migration) -> database open and migrate -> KEK locate or create and check against the database -> audit sink and `AppState` with database and secrets -> auth state -> `woven::start` (internal CA, hub, command service) -> settings -> IP rules load and refresher (`http::ipfilter::start`) -> `servers::start` -> `mods::start` -> `updates::start` (maintenance while an update is open) -> job scheduler -> email worker -> notification delivery worker -> host offline watcher -> Woven listener bind -> update health check and status watcher -> serve -> close database on shutdown. `config check` does not connect to the database.

Readiness checks implement `app::ReadinessProbe` and are registered with `AppState::with_probe`.

The server connects through `gw-db` at startup, runs migrations, and refuses to start on a database stamped by a newer version. See [database](database.md).

AppState.rbac holds the grant cache and the EntityLookup registry; features register an EntityLookup per entity kind and call rbac::manage::grant_owner_in when they create an entity. ApiError::Coded carries stable error codes such as grant_exceeds_actor, last_admin and version_conflict.

### Currency and host allotment

- Currency: `games.currency_cost` prices a server. `Config::price` is zero while `currency.enabled` is off, for a free game and for a host the creator owns (unless `currency.charge_own_hosts`). The `CurrencyBalance` guard (order 300) refuses a create the balance cannot cover with 402 `insufficient_currency`; the `CurrencyDebit` effect (order 300) takes the price with a conditional `UPDATE ... WHERE balance >= price` and writes the `create` ledger row in the create transaction, so concurrent creates cannot overdraw. The refund and the ownership move are rows that point at the charge through `refund_of`, which is unique, so a charge is returned or moved once. A move changes the two balances in the order of their account ids, so moves in opposite directions cannot deadlock. `GET /api/v1/servers/create-options` carries `cost` and `affordable` per host from the same `Currency::quote`
- Ownership transfer: `Rbac::check_transfer` checks the actor and reads the owner; `OwnerTransfer::apply_in` reads the owner again in the transaction and moves the owner grant. One transaction holds the lock on the server or host row, the owner grant and the owner column, plus the cost for a server (`servers/ownership.rs`) or the other edits of the same `PATCH` for a host (`api/hosts.rs`). When the owner changed in between, the transaction rolls back with 409 `conflict`; naming the current owner changes and records nothing. Cached grants are dropped and the audit events queued after the commit. Like every audit event they are not part of the transaction, so a crash at that moment loses them, while the ledger rows keep who moved a cost and the owner grant who created it. A new owner change goes through the same path, with the entity's row locked first
- Host allotment: a host is `private` (the default, for new and migrated hosts: only accounts with a grant) or `public` (any signed-in account may create servers on it, no grant needed); the `hosts.default_visibility` setting changes the default for newly enrolled hosts. The `HostAvailability` guard (order 200) locks the host row (`SELECT ... FOR UPDATE` on PostgreSQL, the single SQLite writer otherwise), then checks `max_servers`, `max_servers_per_user` and the free resources of the latest live sample against the game's `requires.min_ram_mb` and `min_disk_gb` plus the host's reserves, and refuses with 409 `host_server_limit`, `host_user_limit`, `host_not_enough_ram`, `host_not_enough_disk` or `host_not_enough_cpu`. Create options runs the same `verdict` for every host and returns the reason; a private host without a grant is not listed at all, so its name does not leak. A host without a live sample is not refused for resources
- Trust: all servers on a host share one trust boundary with the host owner (shared game user and `servers_root`), so a public host lets other accounts' servers and mods read and change each other's and the owner's files. Switching a host to public needs `confirm_public` in the API and a confirmation with the trust warning in the UI. API tokens never take the public path; they keep the grants they carry

### Self-update

An update of the server or Woven is applied like this:

1. The server or Woven downloads a signed release and checks it
2. It places the release in its spool and starts its update helper
3. The helper verifies it again with its own keys and trust state, and refuses anything older than a release it has seen
4. The helper keeps the installed version, stops the service, installs and starts it again
5. The service reports healthy on the new version and the update is confirmed; after 2 minutes (server) or 6 minutes (Woven) without that, the previous version is restored, with the database snapshot when one was taken, and the failed version is not installed automatically again

| Detail | Where |
| --- | --- |
| Update check, apply, Woven bundle and push, database restore | [self-update.md](self-update.md) |
| What runs as root or SYSTEM, who may start it, spool rules, helper records and log, `seed-package` | [ADR 0004](adr/0004-privileged-update-helper.md) |
| Signatures, trust state and the fallback address | [security.md](security.md#update-signing) |

The `updates` module checks for releases, drives the server's own update and rollback through the privileged helper ([ADR 0004](adr/0004-privileged-update-helper.md)) and restores database snapshots. The helper's published status (`<state>/status/server.json`) is the only source of truth for an attempt; the server's `update-state.json` in the data dir holds its own phases up to the hand-over and a mirror afterward, and losing or editing it only loses the service-side log.

### Windows install layout

The zip install (`install.ps1`, the NSIS installer shares the layout) puts the binaries in `%ProgramFiles%\Gameweaver\<Server|Woven>`, writable only by SYSTEM and Administrators, and the state in `%ProgramData%\Gameweaver` with a protected DACL per directory. The service accounts are the virtual accounts `NT SERVICE\GameweaverServer` and `NT SERVICE\GameweaverWoven`; they get read on the install directory and the configuration, modify on their data and nothing on each other. The update spool `Server\updates` is a separate directory outside `paths.data_dir`, because the update helper reads it as SYSTEM by path chain. Trust: `install.ps1` verifies a downloaded release with the checker stamped into it before anything is extracted, and server mode pins the server's CA before it sends the enrollment token. Layout, ACL and verification details: [windows-packaging.md](windows-packaging.md).

### Linux install layout

The tarball install (`install.sh`, ADR 0004 for the helper) puts the binaries in `/opt/gameweaver/{bin,libexec}`, root-owned and never writable by a service account, with `install-kind` containing `tarball` and, for the server, the signed Woven bundle in `share/woven-bundle/`. The accounts are the system users `gameweaver`, `gameweaver-woven`, `gameweaver-game` and `gameweaver-steam`. Configuration is in `/etc/gameweaver` and `/etc/gameweaver-woven`, owned by root (neither unit has `ConfigurationDirectory=`, so a compromised service cannot rewrite its key, URL or CA pin); state is in the units' `StateDirectory=`. `gameweaver-server.service` is `Type=notify` with a watchdog; Woven's `gw-game@` units run outside its cgroup, so an upgrade restarts only the component's own unit. Trust: the script verifies a downloaded release with the checker whose SHA-256 is stamped into it before extracting anything, and server mode pins the server's CA before it sends the enrollment token. Layout, stamping and verification details: [linux-packaging.md](linux-packaging.md). The `.deb` and `.rpm` packages (nfpm; `gameweaver-server`, `gameweaver-woven` and the shared `gameweaver-update-helper`) install the same units, accounts and polkit rules under `/usr/bin`, `/usr/libexec/gameweaver` and `/usr/share/gameweaver/woven-bundle` with `install-kind` `deb` or `rpm`; the update helper applies their updates with `dpkg -i` and `rpm -U` (ADR 0004), and their maintainer scripts never stop `gw-game@` units on upgrade.

## Background jobs

`jobs::registry::register` is the append-only job list. The scheduler runs each job once across processes through a database lease and records run history (`GET /api/v1/jobs`, `/api/v1/jobs/{name}/runs`).

- Lease: the run raises a counter in `job_locks` every 10 seconds and takes no further step when the last confirmed renewal is 45 seconds old. Another process removes the row only after it watched the counter stand still for 60 seconds on its own steady clock, so a changed clock or a paused process never leads to two runs at once. SQLite supports one server process, and a job that writes there holds the only connection for renewals, so a job goes on without one (`LeaseTimes::fenced`). The run of a stopped server is marked `interrupted` and its job is free again after about a minute (`jobs/lease.rs`)
- Progress: a job reports through `ctx.progress` (`stage`, `advance`, `message`, `count`, `info`, `warn`, `error`). The calls change memory only, so a job may report inside a transaction; a task of its own stores and publishes what is new at most once a second. Report only when there is something to do: a run that reports nothing writes no progress and no log
- Text filter: every log line, message and error goes through `jobs/filter.rs`, which hides secrets, sign-in data and queries of web addresses, IP addresses and paths, and hides when in doubt. The message of a run passes it again when it is read, because versions before 0.5.0 stored it unfiltered. Write versions as `version 1.2.3.4`, otherwise four numbers count as an address
- Cancel: `POST /api/v1/jobs/runs/{id}/cancel` fires `ctx.cancel`, as a shutdown and the time limit do. A job that ends within 10 seconds still reports what it did; any other is stopped. Once the work has ended, a cancel gets `job_not_running`
- Shutdown: all jobs together get 3 seconds to end (`SchedulerOptions::shutdown_grace`) and 2 more to record it. That has to stay below what waits for the server: 5 seconds for a Windows service when the system shuts down, 10 in Docker, 30 in the systemd unit. Work that must not be lost or done twice therefore records its step in the transaction that does it, as the scheduled backups do
- Access: runs need `jobs.manage`; `Job::audience` opens the runs of catalog jobs to holders of `game.manage`, for reading only

Jobs by area:

| Area | Jobs |
| --- | --- |
| Housekeeping | `sessions.cleanup`, `jobs.prune`, `audit.retention`, `notifications.retention`, `email.retention`, `hosts.enroll_tokens_cleanup` |
| Woven and commands | `commands.lease_expiry` (every 15 s), `commands.retention`, `hosts.metrics_retention` |
| Catalog | `catalog.sync`, `catalog.add_all` (on demand), `steam.sync`, `steam.version_check`, `manual.version_check`, `catalog.upstream`, `games.images`, `profiles.cleanup` |
| Servers | `servers.metrics_retention`, `backups.schedule`, `server_schedules.dispatch` (every minute), `mods.update_check` |
| Updates | `updates.check` (every 12 h), `updates.woven_auto_rollout` (every minute) |

`Schedule::OnDemand` is for a job that only runs when somebody starts it. `JobScheduler::trigger_with` hands a run an input (`ctx.input`, memory only, so audit what was asked); `JobScheduler::request` starts a job soon, after the run that goes on, and any number of requests before that lead to one run.

Work outside a job that may run only once at a time uses the same leases under a key of its own (`jobs/exclusive.rs`), such as `manual.version_check:<game id>` for the check of one game.

The dispatcher, the Woven listener, the settings refresher, the email outbox worker and the notification delivery worker are supervised tasks started in `main`, not scheduled jobs.

## Realtime

The browser holds one WebSocket (`/api/ws`) per tab. Features publish typed events on topics (`server:{id}`, `host:{id}`, `console:{id}[:{step}]`, `game:{id}`, `jobs`, `job:{run_id}`, `settings`, `notifications:{user}`, `system`) on an in-process bus, with a sequence number per topic. A subscriber that falls behind, or reconnects past the replay window or across a server restart, receives `resync_required` and refetches over REST. Details: [realtime.md](realtime.md).

## Web feature map

`web/` is a React SPA (TanStack Router file routes, TanStack Query, a WebSocket manager): [web.md](web.md). Routes are in `web/src/routes/`, feature code in `web/src/features/`.

| Area | Routes | Features and shared code |
| --- | --- | --- |
| Shell and navigation | `__root.tsx`, `_authed.tsx` (session guard), `_authed/$.tsx` (404) | `features/shell` (app bar, bottom bar, drawers, banners, connection banner), `app/nav.ts` |
| Sign-in and recovery | `login`, `login_.sso`, `mfa`, `account.mfa`, `register`, `setup`, `forgot-password`, `reset-password`, `verify-email`, `accept-invitation` | `features/auth` |
| Dashboard | `_authed/index` | `features/dashboard` |
| Servers | `_authed/servers/index`, `new`, `$serverId` | `features/servers`, `wizard` (create), `console`, `metrics`, `schedules` |
| Hosts | `_authed/hosts/index`, `$hostId` | `features/hosts`, `metrics` |
| Games and profiles | `_authed/games/*`, `_authed/profiles/*` | `features/games`, `profiles` |
| Account | `_authed/account/*` (index, security, preferences, themes, currency, notifications, notification-channels) | `features/account`, `currency`, `theme` |
| Notifications | `_authed/notifications`, `account/notification-channels`, `admin/notification-channels` | `features/notifications` |
| Administration | `_authed/admin/*` (settings, users, roles, audit, jobs, ip-rules, security, email, auth-providers, troubleshoot, updates, notification-channels) | `features/admin`, `people` (grants, user picker), `email`, `updates` |
| Shared | - | `components/{ui,status,safe,data,layout}`, `lib/api` (generated REST client), `lib/ws`, `lib/protocol` (generated frame types), `lib/format` |

Navigation entries are append-only in `app/nav.ts`; each entry names the global verb that shows it, and the server enforces the same verb on every route.

## Generated references

| Reference | Source | Where to read it |
| --- | --- | --- |
| Rust API (rustdoc) | Doc comments of every workspace crate; `missing_docs` is a workspace lint, so clippy `-D warnings` rejects undocumented public items | The `docs:rustdoc` artifact of a `develop` or merge request pipeline, or `cargo doc --workspace --no-deps --open`: [ci.md](ci.md#rustdoc) |
| REST API (OpenAPI) | `#[utoipa::path]` handlers merged in `crates/gw-server/src/api/openapi.rs` | `web/src/lib/api/gen/openapi.json` and `GET /api/openapi.json` on a running server: [api.md](api.md) |
| Wire types | `gw-protocol` | `web/src/lib/protocol/gen`: [protocol.md](protocol.md) |
