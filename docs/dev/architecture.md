# Architecture

## Crates

| Crate | Responsibility |
| --- | --- |
| `gw-protocol` | Wire types shared by server, Woven and web client |
| `gw-common` | Shared helpers, the FFI-permitted Windows modules and the SSRF-guarded outbound HTTP client (`net` feature) |
| `gw-gamedef` | Game definitions, profiles and effective configuration |
| `gw-query` | Game server query probes |
| `gw-update` | Update manifest parsing and signature verification |
| `gw-db` | Repository traits with SQLite (default) and PostgreSQL backends |
| `gw-server` | Server binary: HTTP API, web UI hosting, orchestration |
| `gw-woven` | Woven host service binary |
| `gw-testkit` | Shared test fixtures and helpers |

TLS uses rustls with aws-lc-rs as the only crypto provider: [ADR 0001](adr/0001-tls-crypto-provider.md).

Game servers run under a per-server shim owned by the OS service manager so they survive Woven restarts and updates: [ADR 0003](adr/0003-persistent-game-processes.md). They run as the low-privilege account `gameweaver-game`, which cannot reach Woven state, backups or SteamCMD files: [ADR 0002](adr/0002-game-process-isolation.md).

Unsafe code is denied workspace-wide. Only `gw-woven`, `gw-shim` and `gw-common` may opt in, using `#[allow(unsafe_code)]` on dedicated FFI modules and a `// SAFETY:` comment on every `unsafe` block.

## Data flow

Placeholder: the diagram shows the intended topology and will be refined as components land. Woven opens the connection to the server, so game hosts need no inbound ports.

```mermaid
flowchart LR
    Browser[Browser] -->|HTTPS| Server[gw-server]
    Server -->|TLS, Woven-initiated| Woven[gw-woven]
    Woven --> Game[Game server processes]
    Server --> DB[(SQLite or PostgreSQL)]
```

## Trust boundaries

- Browser to server: sessions, CSRF protection and authorisation on every resource.
- Server to Woven: authenticated, encrypted channel; a rogue Woven or a rogue server must not be accepted.
- Server and Woven to the update source: updates are signed and verified before install.
- Woven to game processes: game servers and their mods are treated as untrusted code.
- CI to release artifacts: release signing and build integrity.
- Third-party downloads (SteamCMD, game files, jars from manifests): verified before use.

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
| `api` | Router composition root; each feature adds one `.merge(...)` line. `api/health.rs` serves `/healthz` and `/readyz` The module also owns the OpenAPI document (api/openapi.rs), built from `#[utoipa::path]` handlers and checked against the route table by tests. |
| `http` | Serves the web UI (embedded `web/dist` in release, read from disk in debug or from `http.web_dir` / `GW_WEB_DIR`); adds CSP and security headers to every response; sends HSTS only over https; terminates TLS directly when `[http.tls]` is set (aws-lc-rs provider) |
| `crypto` | Envelope encryption of secrets at rest: KEK location and creation, rotation, and `SecretStore` |
| `database` | Opens the database and runs migrations at startup; `DbProbe` is the database readiness probe |
| `auth` | Local accounts with Argon2id passwords; sessions with hashed session ids, idle and absolute expiry and rotation; CSRF middleware as the innermost router layer; `CurrentSession` and `MaybeSession` extractors; `SessionHub` broadcasts `SessionRevoked` events when sessions end. MFA lives in `auth/mfa.rs` (TOTP, recovery codes, a gate run by the route guard on every request and socket) and `auth/stepup.rs` (fresh MFA within 10 minutes for sensitive groups). API tokens live in `auth/tokens.rs`: `Authz::resolve` accepts `Authorization: Bearer gw_...` as the token's owner with grants from the cache intersected with the token's scopes. Identity-provider sign-in lives in `auth/oidc/` and creates sessions through the same MFA gate. |
| `account emails` | `auth::{password_reset,email_verification,invitations}` queue mail through `EmailService` with sealed tokens, answer requests before any lookup and require verified SMTP; routes in `api/account_email.rs` |
| `audit` | Audit events: AuditSink API, database sink with a bounded queue and batch writer, change diffs with secret redaction, retention job |
| `jobs` | Background job scheduler: interval, daily and cron schedules in the configured time zone, one run per job via a database lease, run history |
| `events` | In-process event bus with per-topic sequence numbers and access rules |
| `ws` | Browser WebSocket at /api/ws: session-bound, origin-checked, bounded |
| `notifications` | In-app notifications and their retention |
| `settings` | Runtime settings: typed definitions registered per feature, a memory snapshot read by handlers, live updates through the event bus and a 2 s change poll across processes, environment overrides that lock a key |
| `rbac` | Central authorization: API modules return rbac::Routes with a policy per method and path; the router guard refuses routes without a policy (deny by default); `Authorized<verb>` and Authz extractors; grant cache; ceiling and superset rules; role and grant management |
| `cli_admin` | `gw-server admin` recovery commands (`reset-password`, `reset-mfa`) |
| `email` | SMTP settings, durable outbound queue with retries, templates and a staged SMTP check; `lettre` over `rustls` (`aws-lc-rs`); the outbox worker is a supervised task started in `main`; SMTP status is derived from sealed configuration digests |

Startup order: config -> telemetry -> database open and migrate -> KEK locate or create and check against the database -> `AppState` with database and secrets -> serve -> close database on shutdown. `config check` does not connect to the database.

Readiness checks implement `app::ReadinessProbe` and are registered with `AppState::with_probe`.

The server connects through `gw-db` at startup, runs migrations, and refuses to start on a database stamped by a newer version. See [database](database.md).

AppState.rbac holds the grant cache and the EntityLookup registry; features register an EntityLookup per entity kind and call rbac::manage::grant_owner_in when they create an entity. ApiError::Coded carries stable error codes such as grant_exceeds_actor, last_admin and version_conflict.

## Realtime

The browser holds one WebSocket (`/api/ws`) per tab. Features publish typed events on topics (`server:{id}`, `host:{id}`, `jobs`, `notifications:{user}`, `system`) on an in-process bus, with a sequence number per topic. A subscriber that falls behind, or reconnects past the replay window or across a server restart, receives `resync_required` and refetches over REST. Details: [realtime.md](realtime.md).
