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

Outside `crates/`: `web/` is the React SPA (embedded into `gw-server` in release builds), `packaging/` holds the systemd units, polkit rules, tmpfiles configuration, the server Dockerfile and compose example (distroless, non-root, carries the Woven bundle; see [release.md](release.md#server-image)) and reverse proxy examples, `keys/` the release public keys, `scripts/` the development and CI scripts. The full layout is [.agents/project-map.md](../../.agents/project-map.md).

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
| Woven HTTPS routes | Same listener. `POST /woven/v1/enroll` and `GET /woven/v1/install/files/{name}` (bundle files for install scripts) take an enrollment token and need no certificate; the others need an admitted certificate: `POST /woven/v1/renew`, `GET /woven/v1/files/{file_id}` (manual game files), `PUT` and `GET /woven/v1/transfers/{id}` (file manager content), `POST /woven/v1/steam/source` (SteamCMD login for a command the host holds) | Bulk bytes and credentials that must not travel in frames |
| Woven to shim | Unix socket or named pipe; peer checked against the runtime record, then a mutual HMAC proof with a per-launch secret | Console lines up, stdin and stop requests down: [woven.md](woven.md#game-server-shim-and-runtime-ipc) |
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

The client address is resolved once per request by `client_ip::ClientIpResolver`, the same resolver throttling, audit and sessions use. The socket peer is the client unless the peer is in `http.trusted_proxies`; then the right-most `X-Forwarded-For` entry (or `Forwarded: for=`, when there is no `X-Forwarded-For`) that is not itself a trusted proxy is the client, and an unparsable entry keeps the peer. Forwarding headers from any other peer are ignored, raise the `proxy_misconfigured` flag behind the Admin proxy banner and log a rate-limited warning. A client is local only when the resolved address is loopback and the request carried no forwarding header, so a same-host proxy missing from `http.trusted_proxies` never makes remote clients local. Details: [security.md](security.md#ip-rules).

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
    H->>Q: settle (succeeded, failed or cancelled)
    H->>W: receipt, Woven drops the outbox rows
    S-->>B: events on /api/ws (server:{id})
```

The states, leases, retries and expiry are in [protocol.md](protocol.md#lifecycle).

- Server actions: a handler calls `ServerService`, which checks permissions, writes the desired state and enqueues a command in the durable `commands` table. The dispatcher claims it per server in order and sends it over the session; Woven journals, acks, runs the handler and answers `progress` and `result`. Both sides repeat harmlessly: results sit in Woven's outbox until the server receipts them. A lapsed lease requeues or expires the command. Details: [protocol.md](protocol.md#command-queue) and [woven.md](woven.md#executor)
- Desired state: the server sends `desired_state_sync` on connect and on change. Woven's reconciler re-attaches to running shims after a restart or host reboot, restarts crashed servers under a crash-loop policy and reports `server_state` events: [woven.md](woven.md#reconciliation)
- Create and install: the create wizard calls `POST /api/v1/servers`; one transaction runs the guards (idempotency replay, host availability, currency balance), inserts the server and its override profile, then the effects (port allocation, owner grant, currency debit, idempotency record) and stores the `server_install` command, so a rolled back create leaves nothing behind (`servers/create.rs`). The host availability guard locks the host row and enforces the host's server limits and resource reserves; the currency debit and its ledger row commit with the server. Deleting a server refunds its charge once when the removal completes, and an ownership transfer moves the charge to the new owner before the owner changes (402 and no change when the new owner cannot pay): [currency and hosts](#currency-and-host-allotment). Install runs as `server_install`: Steam games through SteamCMD as `gameweaver-steam` with the Steam Guard pause, manual games from a file the host pulls from the server (or an allowlisted vendor URL) with hash check, safe extraction and rollback. Config files are rendered on the server from the effective definition and pushed with `config_apply`; launch values (ports, names, passwords, limits) are pushed sealed and compared by hash for drift. See [game-definitions.md](game-definitions.md#config-push)
- Console: the shim feeds Woven, which cleans, de-duplicates and batches lines into `console_lines` events. The server keeps a 2,000-line buffer per server and publishes on `console:{id}` (and `console:{id}:{step}` for extra launch steps). Input and RCON go back as short-lived `console_input` and `rcon_command` commands
- Files and logs: the file manager queues `file_*` commands; content moves over the transfer routes with single-use 60 second tokens, never in frames. Logs come from `log_fetch` limited to files the definition names
- Backups: `backup_create` makes a tar and zstd archive under the host's `backups_root`; the server records size and hash in `backups`, enforces retention and runs `backups.schedule`. Restore verifies the hash before any file changes. Downloads pull `backup_read` chunks
- Install discovery: when a `server_install` succeeds for a server whose game's default profile has no launch step for the host's OS, `catalogue::discovery` (started in `main`, watching finished commands) queues a read-only `discovery_scan` as the system actor. Woven walks the server directory inside its `Confined` root, reads only small configuration files owned by trusted accounts and reports candidate files; the server stores them as a pending `discovery_reports` row, ranks executables and configuration files on read and never runs anything. A person with `game.manage` previews and accepts chosen suggestions, which are added to the default profile through the normal profile rules (`api/discovery.rs`): [woven.md](woven.md#install-discovery-scan), [protocol.md](protocol.md#command-queue)
- Mods: `mod_install` and `mod_uninstall` place workshop items (through SteamCMD) or game files only inside the definition's mod directory; the server tracks them in `server_mods` and checks for updates hourly
- Delete: `DELETE /api/v1/servers/{id}` queues `server_stop` and `server_uninstall`. Woven stops every launch step, removes the server's launch files and `<servers_root>/<id>` through a confined handle (links removed, never followed) and forgets the server; backups under `backups_root` stay. Only when the uninstall succeeds does the server remove the row and run the removal hooks (currency refund, transfer token revocation, backup deletion when asked); a failure clears the deletion and the server stays. See [woven.md](woven.md#uninstall)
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

- Browser to server: IP allow and deny rules before anything else, then sessions, CSRF protection and authorisation on every resource. The client address comes only from the socket peer or, for a peer in `http.trusted_proxies`, from its forwarding header ([request path](#request-path-of-the-browser-listener)).
- Server to Woven: mutual TLS 1.3 with certificates from the server's internal CA, which Woven pins at enrollment. A rogue Woven or a rogue server is refused, a revoked host is closed, and every inbound frame is attributed to the host of the certificate, never to an id in the payload ([security.md](security.md#woven-listener)).
- Server and Woven to the update source: release builds check GitHub and ask the GitLab registry when GitHub gives no answer; `0.1.0` and servers set to it check the GitLab registry only. Neither host is trusted: updates are signed and verified before install, by the component and again by the privileged update helper, whose trust state is authoritative ([security.md](security.md#update-signing)).
- Server and Woven to the update helper: the component can only start its own helper (polkit rule or service DACL) and pass nothing but files in its spool. The helper reads the spool without following links or writing there, re-verifies the signed manifest and artifact with its embedded keys and its own trust state, and selects the artifact by its root-owned `install-kind` file and compiled target ([ADR 0004](adr/0004-privileged-update-helper.md)).
- Woven to game processes: game servers, their mods and the shim are untrusted code. They run as `gameweaver-game`, and Woven reads game-writable files only through confined, link-refusing reads ([ADR 0002](adr/0002-game-process-isolation.md)).
- CI to release artifacts: release signing and build integrity. Only four `main`-only jobs in environment `production` can read the minisign and rpm signing keys (`scripts/ci/check-environment-scope.sh`); the Woven bundle is signed before the server packages that carry it are built, and `SHA256SUMS` and both update manifests after every package exists ([release.md](release.md#packaging-signing-and-sbom)). A release dry run (a web pipeline on `develop`) signs with a throwaway key made in the job, holds no production-scoped variable and writes only to the `gameweaver-dryrun` packages ([release.md](release.md#release-dry-run)).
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
| `client_ip` | `ClientIp` resolver for throttling, audit and IP rules; honours `http.trusted_proxies` only |
| `app` | `AppState`, router layers (body limit, timeout, tracing), serve loop and graceful shutdown |
| `api` | Router composition root; each feature adds one `.merge(...)` line. `api/health.rs` serves `/healthz` and `/readyz`. The module also owns the OpenAPI document (`api/openapi.rs`), built from `#[utoipa::path]` handlers and checked against the route table by tests, and the shared list extractor (`api/list.rs`) |
| `http` | Serves the web UI (embedded `web/dist` in release, read from disk in debug or from `http.web_dir` / `GW_WEB_DIR`); adds CSP and security headers to every response; sends HSTS only over https; terminates TLS directly when `[http.tls]` is set (aws-lc-rs provider); applies the IP allow and deny rules and automatic blocks before routing (`http/ipfilter.rs`) |
| `crypto` | Envelope encryption of secrets at rest: KEK location and creation, rotation, and `SecretStore` |
| `database` | Opens the database and runs migrations at startup; `DbProbe` is the database readiness probe |
| `auth` | Local accounts with Argon2id passwords; sessions with hashed session ids, idle and absolute expiry and rotation; CSRF middleware as the innermost router layer; `CurrentSession` and `MaybeSession` extractors; `SessionHub` broadcasts `SessionRevoked` events when sessions end. MFA lives in `auth/mfa.rs` (TOTP, recovery codes, a gate run by the route guard on every request and socket) and `auth/stepup.rs` (fresh MFA within 10 minutes for sensitive groups). API tokens live in `auth/tokens.rs`: `Authz::resolve` accepts `Authorization: Bearer gw_...` as the token's owner with grants from the cache intersected with the token's scopes. Identity-provider sign-in lives in `auth/oidc/` and creates sessions through the same MFA gate. |
| `account emails` | `auth::{password_reset,email_verification,invitations}` queue mail through `EmailService` with sealed tokens, answer requests before any lookup and require verified SMTP; routes in `api/account_email.rs` |
| `audit` | Audit events: AuditSink API, database sink with a bounded queue and batch writer, change diffs with secret redaction, retention job |
| `jobs` | Background job scheduler: interval, daily and cron schedules in the configured time zone, one run per job via a database lease, run history |
| `events` | In-process event bus with per-topic sequence numbers and access rules |
| `ws` | Browser WebSocket at /api/ws: session-bound, origin-checked, bounded |
| `notifications` | In-app notifications and their retention; `Dispatcher` fans an event out to in-app, email (through the email outbox) and webhook and Discord channels, instance-wide or personal (`channels.rs`, `dispatch.rs`, `email_channel.rs`, `templates.rs`); `audience.rs` resolves the entity owner plus the accounts watching it (`server_watches`, `host_watches`, set through `api/watches.rs`) that can still view it, so administrators are told only about what they own or watch, and the producers are the crash handler in `servers/events.rs`, backup settlement in `servers/backups.rs` and the host presence watcher `hosts/offline.rs` (data flow: a state change in Woven or the hub -> producer -> `Audience` (owner + watchers) -> `Dispatcher` -> bell, email outbox, delivery queue); `delivery.rs` is the supervised worker that sends queued channel deliveries through the SSRF-guarded client with retries and per-channel rate limits; `webhook.rs` signs and sends: [realtime.md](realtime.md#notification-channels) |
| `settings` | Runtime settings: typed definitions registered per feature, a memory snapshot read by handlers, live updates through the event bus and a 2 s change poll across processes, environment overrides that lock a key |
| `rbac` | Central authorization: API modules return rbac::Routes with a policy per method and path; the router guard refuses routes without a policy (deny by default); `Authorized<verb>` and Authz extractors; grant cache; ceiling and superset rules; role and grant management |
| `cli_admin` | `gw-server admin` recovery commands (`reset-password`, `reset-mfa`) |
| `cli_ip_rules` | `gw-server ip-rules` recovery commands (`list`, `clear [--auto-only]`, `allow <cidr>`) that change the rules in the database; a running server applies them on its next refresh |
| `email` | SMTP settings, durable outbound queue with retries, templates and a staged SMTP check; `lettre` over `rustls` (`aws-lc-rs`); the outbox worker is a supervised task started in `main`; SMTP status is derived from sealed configuration digests |
| `woven` | Everything Woven-facing: internal CA and certificate issuance (`ca.rs`), enrollment tokens and host lifecycle (`hosts.rs`, `enroll.rs`), the listener (`listener.rs`: TLS 1.3, optional client certificates enforced per route), one session per host (`session.rs`), `WovenHub` (`hub.rs`: send, inbound subscriptions, presence), the durable command queue (`commands.rs`, `dispatcher.rs`), host telemetry (`telemetry.rs`), game file downloads (`downloads.rs`), the bundled Woven and its update source (`bundle.rs`, `update_source.rs`) and first-install downloads (`install.rs`): [protocol.md](protocol.md) |
| `servers` | Game servers: `ServerService` (create, actions, delete, PATCH, passwords, favourites), the ordered create hooks (`create.rs`), desired state sync, console buffer, ports and launch values, limits and drift, config push, install plans, files, logs, metrics, backups, schedules, idempotency and Steam accounts; `servers::start` registers its entity lookups and sources |
| `catalogue` | Games and profiles (install discovery in `discovery.rs`: suggestion ranking, applying accepted suggestions, the finished-command watcher): validation and usage registries, Steam sync and version checks (`steam/`), the server's own copies of game images (`images/`), manual games and version checks (`manual/`), built-in games, catalogue export and import, portable profile and game documents |
| `currency` | The optional server tokens currency: `ledger.rs` (signed ledger rows and the materialised balance, always in one transaction, checked arithmetic), `policy.rs` (settings, the price of a server and the create guard and effect), `mod.rs` (the `Currency` service behind the API, the refund on removal and the cost move on ownership transfer); routes in `api/currency.rs` |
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

- Currency: `games.currency_cost` prices a server. `Config::price` is zero while `currency.enabled` is off, for a free game and for a host the creator owns (unless `currency.charge_own_hosts`). The `CurrencyBalance` guard (order 300) refuses a create the balance cannot cover with 402 `insufficient_currency`; the `CurrencyDebit` effect (order 300) takes the price with a conditional `UPDATE ... WHERE balance >= price` and writes the `create` ledger row in the create transaction, so concurrent creates cannot overdraw. The refund and the ownership move are rows that point at the charge through `refund_of`, which is unique, so a charge is returned or moved once. `GET /api/v1/servers/create-options` carries `cost` and `affordable` per host from the same `Currency::quote`
- Host allotment: a host is `private` (the default, for new and migrated hosts: only accounts with a grant) or `public` (any signed-in account may create servers on it, no grant needed); the `hosts.default_visibility` setting changes the default for newly enrolled hosts. The `HostAvailability` guard (order 200) locks the host row (`SELECT ... FOR UPDATE` on PostgreSQL, the single SQLite writer otherwise), then checks `max_servers`, `max_servers_per_user` and the free resources of the latest live sample against the game's `requires.min_ram_mb` and `min_disk_gb` plus the host's reserves, and refuses with 409 `host_server_limit`, `host_user_limit`, `host_not_enough_ram`, `host_not_enough_disk` or `host_not_enough_cpu`. Create options runs the same `verdict` for every host and returns the reason; a private host without a grant is not listed at all, so its name does not leak. A host without a live sample is not refused for resources
- Trust: all servers on a host share one trust boundary with the host owner (shared game user and `servers_root`), so a public host lets other accounts' servers and mods read and change each other's and the owner's files. Switching a host to public needs `confirm_public` in the API and a confirmation with the trust warning in the UI. API tokens never take the public path; they keep the grants they carry

### Self-update

The `updates` module checks for releases, drives the server's own update and rollback through the privileged helper ([ADR 0004](adr/0004-privileged-update-helper.md)) and restores database snapshots. The helper's published status (`<state>/status/server.json`) is the only source of truth for an attempt; the server's `update-state.json` in the data dir holds its own phases up to the hand-over and a mirror afterwards, and losing or editing it only loses the service-side log.

Update check flow (job `updates.check`, every 12 h, and `POST /api/v1/updates/check`):

1. With `updates.check_enabled` off nothing is fetched. Otherwise the SSRF-guarded client GETs the manifest and `<url>.minisig2` (no telemetry, no install id). The default URL is set at build time (`GW_UPDATE_MANIFEST_URL`, `manifest-github.json` of the newest GitHub release in release builds). When it gives no answer, the address in `GW_UPDATE_FALLBACK_MANIFEST_URL` (the GitLab pointer) is asked; a refused answer is final ([which outcome is which](security.md#fallback-address-of-the-update-check)). A value an admin sets in `updates.manifest_url` always wins and is the only address; a build without a default checks only once an admin sets the URL. GitHub answers with redirects: at most three are followed and each target is checked again
2. When the signature does not match the manifest, both are fetched once more, because a release can be published between the two requests. `gw_update::verify` checks the signature with the embedded keys, the schema, the `release` scope and the version policy against the trust state in the helper's published status. A manifest that is not newer is shown as the latest release; one that is refused offers nothing and alerts holders of `system.update` in-app (once a day per error)
3. The verified bytes go to `update-check.json` in the data dir with the address that answered and why the default one did not, so Apply re-verifies exactly what the admin saw. The `release` Woven source reads the same file, so it follows the fallback too
4. A new version dispatches `update_available` once per version to enabled accounts holding a global `system.update`, through the notification `Dispatcher` (preferences apply). With `updates.auto_install` on, the job starts an apply, which never sends the no-database-rollback acknowledgement and skips versions that failed before

Self-update flow (`POST /api/v1/updates/apply`, step-up `updates`):

1. Pre-check, before anything is downloaded, stopped or snapshotted: install kind from the root- or Administrators-owned `install-kind` file (Docker and unmanaged installs get 409 `docker_install` or `self_update_unavailable` with instructions), the cached manifest re-verified, failed versions (409 `version_previously_failed` unless `confirm_failed_version`), PostgreSQL client tools of the server's major version from `updates.pg_bin_dir` or root-owned `PATH` entries and the role's privileges (409 `pg_tools_missing` or `pg_restore_not_permitted` unless `ack_no_db_rollback`), and free disk space
2. Download into the helper spool (`/var/lib/gameweaver/updates` on Linux, `%ProgramData%\Gameweaver\Server\updates` on Windows): manifest, signature, the server artifact, the `gameweaver-update-helper` package for deb and rpm, and for deb, rpm and NSIS the installed release's package with its signed `SHA256SUMS` as `previous-*`, from the host of the new package: the directory `<version>/` or `v<version>/` in its URL is replaced by the installed version (best effort; the update keeps the manifest it was started with, so its files come from one host; a failed download changes nothing and names the next step; without the installed release's package the helper uses its cached copy, which `install.sh` and `gw-update-helper seed-package` fill at install time and every confirmed update refreshes, or refuses before stopping anything)
3. Maintenance mode: mutating `/api/` requests get 503 `maintenance` (sign-out excepted), the job scheduler pauses and the Woven ingest closes
4. Snapshot: SQLite `VACUUM INTO`, PostgreSQL `pg_dump --format=custom --schema=<schema>`, with the newest audit time as the high-water mark; older snapshots are pruned to `updates.keep_snapshots` after a confirmed update
5. `update-request.json` (with `health_timeout_secs` from `updates.health_timeout_secs`) and the helper start (`systemctl start --no-block gameweaver-update@server.service` or `StartService GameweaverUpdateServer`). From here the server polls the published status
6. Boot of the new version: `updates::self_update::prepare_boot` runs before `database::open`. For an applied attempt the server stays in maintenance, checks its listener and database and writes `health.json`; the helper confirms or rolls back. A non-terminal attempt whose helper is not running starts the helper again (recover mode)
7. Rollback (`POST /api/v1/updates/rollback`): with the snapshot within 7 days of the confirmation (file present, hash matching); after that binary only, with the acknowledgement, and only when the update ran no migrations

Woven bundle flow (`woven/bundle.rs`, `woven/update_source.rs`, `woven/install.rs`):

1. Every server package carries `woven-bundle/` (Woven and helper packages, `install.sh`, `install.ps1`, a `gw-verify` per target, `woven-bundle.json` and its signature) in a root- or Administrators-owned folder chosen by the install kind, or `updates.woven_bundle_dir` from the config file. Updates and rollbacks replace it with the server, so its version always matches the running server
2. After start-up, in the background (readiness never waits), `bundle::start` reads the helper's revoked keys, checks the manifest with `verify_bundle` (`woven-bundle` scope, exactly the running version) and the size and SHA-256 of every listed file, opening everything with the helper's spool rules. The result (`verifying`, `verified`, `missing`, `invalid`) lives on `WovenState` and is shown by `GET /api/v1/updates/woven-bundle`; a missing or invalid bundle notifies holders of `system.update`
3. `SourceTargets` replaces the default update-target provider. With `updates.woven_source = server` a host is offered the bundle's version; with `release`, the release found by the update check. `updates.woven_release_fallback` offers the cached release when the bundle cannot serve a host. Offering never fetches from the release host; pushing a release target does (step 5)
4. Woven updates and first installs read files only through `BundledWoven::open`, which re-hashes the open handle. First installs come from `GET /woven/v1/install/files/{name}` (token-gated, see [protocol.md](protocol.md)) or the signed-in `GET /api/v1/hosts/woven-installers/{name}` for offline copies

5. Woven update push (`woven/updates.rs`, `POST /api/v1/hosts/{id}/woven-update` and the bulk route, `host.manage` per host, step-up `updates`): `Pusher` resolves the host's target again and refuses a changed or unavailable one with 409, takes the bundle's manifest and signature (source `server`) or the cached release manifest re-verified (`release`, audited `release_fallback` for a fallback target), and enqueues `woven_update {manifest, signature, artifact_key, artifact_url}` with `expect_version`. A release package is fetched in the background into `<data dir>/woven-release/<version>/` through the SSRF-guarded client and verified against the manifest; only the newest version is kept. Hosts download from `GET /woven/v1/updates/{version}/{key}` on the Woven listener, which answers only the host with an active matching command (404 otherwise), serves the bundle through `BundledWoven::open` or the cache re-hashed per open, and allows four downloads at a time (503 with `Retry-After` beyond). Woven verifies again, drains, snapshots `woven.db` and hands over to its helper ([woven.md](woven.md#self-update)); the server settles the command from the next `hello`
6. Automatic rollout (`woven/auto_rollout.rs`, job `updates.woven_auto_rollout` every minute, `updates.woven_auto_update`): once the running version is confirmed (the server helper's attempt confirmed, or no update attempt, which means the start passed readiness) and the bundle is verified at it, a rollout row waits 30 minutes from the start, then pushes through `Pusher` as the system actor `auto_update`: a canary of one until a host succeeded, then batches of 5, each after the previous finished. Failed or expired pauses and notifies `system.update` holders, `busy` requeues (3 pushes), fallback and release targets are never pushed. State lives in `woven_auto_rollouts` and `woven_auto_rollout_hosts`, so a restart resumes; maintenance or an open server attempt holds it, a server rollback, the `release` source or the setting turned off cancel it. Routes: `GET /api/v1/updates/woven-auto-rollout`, `POST .../resume`, `POST .../cancel`

The Woven listener closes a connection after 120 s in which it neither sent nor received a byte (`IdleIo` in `woven/listener.rs`): writes reset the deadline like reads, and a write that cannot make progress counts as idle, so a slow but moving download of an update, install file or game file is never cut, while a stalled peer is.

Database restore (`updates::db_restore`, run by the old version before it migrates when the published status asks for it, and by `gw-server restore`):

1. Audit rows from the snapshot's high-water mark (less a minute) are exported from the current database into a 0600 file next to the snapshot, reused if a crashed restore left one
2. SQLite: the snapshot is copied, its hash checked, `-wal` and `-shm` removed and the copy renamed over the database file. PostgreSQL: the schema is renamed to `<schema>_pre_restore_<time>`, `pg_restore --single-transaction --no-owner --exit-on-error` recreates it, and the renamed schema is dropped on success or renamed back on failure; nothing outside the schema is touched. A restore that died after the rename is repaired at the start of the next restore: when the live schema is missing and exactly one `<schema>_pre_restore_<time>` exists it is renamed back first. `database.pg_schema = "public"` is refused by the pre-check and the restore
3. Migrations run; exported rows the restored database lacks are re-appended unchanged and listed in `update_carried_audit`; `update.db_restored` is audited
4. Every session is deleted and API tokens revoked after the snapshot are revoked again; successful auth-state changes since the snapshot (`user.*`, `role.*`, `grant.*`, MFA, tokens, identity links, providers, registration) are kept in `update_db_restores.undone` and shown on the Updates page until dismissed
5. The restore is recorded by snapshot hash (unique) and the helper's `restore.json` is written, so a second boot never restores twice. Woven sessions get `db_restored_since_last_session` once per restore (`woven_restore_notices`) and replay their outbox

### Windows install layout

The zip install (`install.ps1`, the NSIS installer shares the layout) puts the binaries in `%ProgramFiles%\Gameweaver\<Server|Woven>`, writable only by SYSTEM and Administrators, and the state in `%ProgramData%\Gameweaver` with a protected DACL per directory. The service accounts are the virtual accounts `NT SERVICE\GameweaverServer` and `NT SERVICE\GameweaverWoven`; they get read on the install directory and the configuration, modify on their data and nothing on each other. The update spool `Server\updates` is a separate directory outside `paths.data_dir`, because the update helper reads it as SYSTEM by path chain. Trust: `install.ps1` verifies a downloaded release with the checker stamped into it before anything is extracted, and server mode pins the server's CA before it sends the enrollment token. Layout, ACL and verification details: [windows-packaging.md](windows-packaging.md).

### Linux install layout

The tarball install (`install.sh`, ADR 0004 for the helper) puts the binaries in `/opt/gameweaver/{bin,libexec}`, root-owned and never writable by a service account, with `install-kind` containing `tarball` and, for the server, the signed Woven bundle in `share/woven-bundle/`. The accounts are the system users `gameweaver`, `gameweaver-woven`, `gameweaver-game` and `gameweaver-steam`. Configuration is in `/etc/gameweaver` and `/etc/gameweaver-woven`, owned by root (neither unit has `ConfigurationDirectory=`, so a compromised service cannot rewrite its key, URL or CA pin); state is in the units' `StateDirectory=`. `gameweaver-server.service` is `Type=notify` with a watchdog; Woven's `gw-game@` units run outside its cgroup, so an upgrade restarts only the component's own unit. Trust: the script verifies a downloaded release with the checker whose SHA-256 is stamped into it before extracting anything, and server mode pins the server's CA before it sends the enrollment token. Layout, stamping and verification details: [linux-packaging.md](linux-packaging.md). The `.deb` and `.rpm` packages (nfpm; `gameweaver-server`, `gameweaver-woven` and the shared `gameweaver-update-helper`) install the same units, accounts and polkit rules under `/usr/bin`, `/usr/libexec/gameweaver` and `/usr/share/gameweaver/woven-bundle` with `install-kind` `deb` or `rpm`; the update helper applies their updates with `dpkg -i` and `rpm -U` (ADR 0004), and their maintainer scripts never stop `gw-game@` units on upgrade.

## Background jobs

`jobs::registry::register` is the append-only job list. The scheduler runs each job once across processes through a database lease and records run history (`GET /api/v1/jobs`). Jobs by area:

| Area | Jobs |
| --- | --- |
| Housekeeping | `sessions.cleanup`, `jobs.prune`, `audit.retention`, `notifications.retention`, `email.retention`, `hosts.enroll_tokens_cleanup` |
| Woven and commands | `commands.lease_expiry` (every 15 s), `commands.retention`, `hosts.metrics_retention` |
| Catalogue | `steam.sync`, `steam.version_check`, `manual.version_check`, `catalogue.upstream`, `games.images`, `profiles.cleanup` |
| Servers | `servers.metrics_retention`, `backups.schedule`, `server_schedules.dispatch` (every minute), `mods.update_check` |
| Updates | `updates.check` (every 12 h), `updates.woven_auto_rollout` (every minute) |

The dispatcher, the Woven listener, the settings refresher, the email outbox worker and the notification delivery worker are supervised tasks started in `main`, not scheduled jobs.

## Realtime

The browser holds one WebSocket (`/api/ws`) per tab. Features publish typed events on topics (`server:{id}`, `host:{id}`, `console:{id}[:{step}]`, `game:{id}`, `jobs`, `settings`, `notifications:{user}`, `system`) on an in-process bus, with a sequence number per topic. A subscriber that falls behind, or reconnects past the replay window or across a server restart, receives `resync_required` and refetches over REST. Details: [realtime.md](realtime.md).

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
| Rust API (rustdoc) | Doc comments of every workspace crate; `missing_docs` is a workspace lint, so clippy `-D warnings` rejects undocumented public items | The `docs:rustdoc` artifact of a `develop` pipeline, or `cargo doc --workspace --no-deps --open`: [ci.md](ci.md#rustdoc) |
| REST API (OpenAPI) | `#[utoipa::path]` handlers merged in `crates/gw-server/src/api/openapi.rs` | `web/src/lib/api/gen/openapi.json` and `GET /api/openapi.json` on a running server: [api.md](api.md) |
| Wire types | `gw-protocol` | `web/src/lib/protocol/gen`: [protocol.md](protocol.md) |
