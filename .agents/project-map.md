# Project map

Where things live, so agents find what they need without re-scanning the tree.
Keep it current: one line per significant area, `path - what lives here / when to look here`. Update it in the same change that adds, moves or repurposes a path.

## Areas

- AGENTS.md - read-first index for developers and coding agents
- .agents/ - this map and non-commit-specific memories/
- Cargo.toml, Cargo.lock, rust-toolchain.toml - Rust workspace manifest, lockfile and pinned toolchain
- .cargo/config.toml - cargo aliases and build env (ts-rs export dir, AWS_LC_SYS_NO_JITTER_ENTROPY)
- rustfmt.toml, clippy.toml, deny.toml, cliff.toml, osv-scanner.toml - formatter, lint, dependency policy, changelog and vulnerability scan config
- justfile - development entry point; run `just --list`
- .editorconfig, .node-version - editor settings and pinned Node version
- crates/gw-protocol - Woven <-> server and browser WS wire types (serde, ts-rs)
- crates/gw-common - confined paths, atomic writes, hashing, safe archive extraction, owner-only file ACLs (Windows), SSRF-guarded outbound HTTP client (net feature)
- crates/gw-common/src/net/ - SSRF-guarded outbound HTTP client (net feature): address classes and allowlist (ssrf.rs), connect-time vetting resolver (resolver.rs), redirect policy, body caps
- crates/gw-gamedef - game definitions, profile layering, placeholders, config formats (INI/XML/JSON/raw)
- crates/gw-query - A2S and Minecraft SLP query clients
- crates/gw-update - signed manifest, minisign verification, verified download, swap primitives, update records and trust state
- crates/gw-update-helper - privileged update helper (root oneshot unit or SYSTEM helper service) that verifies and applies updates and rollbacks
- crates/gw-db - repository traits, sqlx SQLite/PostgreSQL, migrations per dialect
- crates/gw-db/migrations/ - per-dialect SQL migrations (sqlite/, postgres/), timestamp-named; each item adds its own files
- crates/gw-db/src/repo/ - repository traits and SQL per table (users, pending_registrations, sessions, secrets, roles, grants, audit, job_runs, notifications, settings, mfa, email_outbox, api_tokens, identity_providers, identity_links, email_tokens, invitations); repo/mod.rs is the append-only module list
- crates/gw-server - axum server: api, auth, rbac, audit, jobs, events, ws, settings, woven, catalogue, servers, updates, http, service
- crates/gw-server/src/auth/ - accounts, password hashing, sessions, CSRF, login throttle, first-run setup
- crates/gw-server/src/auth/mfa.rs, auth/stepup.rs - TOTP second factor (gate, enrolment, verification, recovery codes, reset) and step-up checks per auth.stepup.* group
- crates/gw-server/src/auth/tokens.rs - API tokens: gw_<id>_<secret> format, bearer authentication (scopes intersected with live grants), minting with ceiling and step-up, revocation, bearer and cookie rules
- crates/gw-server/src/auth/{password_reset,email_verification,invitations,email_tokens,registration}.rs - emailed password reset requests, email confirmation and change, invitations, shared TTLs, limits and token compare, self-registration (auth.registration_enabled) with a pending_registrations sign-in gate and 24 h cleanup
- crates/gw-server/src/auth/oidc/ - identity-provider sign-in: browser flow and callback (flow.rs), ID token and JWKS (idtoken.rs), provider kinds and Admin operations (providers.rs), Discord and Spotify profiles
- crates/gw-server/src/api/tokens.rs, api/service_accounts.rs, api/oidc.rs - /api/v1/me/tokens, /api/v1/service-accounts, provider sign-in and identity-provider admin routes
- crates/gw-server/src/api/account_email.rs - /auth/forgot, /auth/verify-email[/resend], /me/email, /invitations routes
- crates/gw-server/src/rbac/ - central authorization: verb catalogue (append-only catalog.rs), route policy table and guard, Authz extractors, ceiling, grant cache, role and grant management
- crates/gw-server/src/jobs/ - Job trait, Schedule, JobScheduler, store and clock; registry.rs is the append-only job list
- crates/gw-server/src/events/ - in-process event bus (bus.rs), topic registry and per-topic access rules (topics.rs, append-only)
- crates/gw-server/src/ws/ - browser WebSocket GET /api/ws (browser.rs) and connection limits (mod.rs)
- crates/gw-server/src/notifications/ - Notifier, validation, retention job
- crates/gw-server/src/settings/ - runtime settings store: types.rs (definitions and kinds), registry.rs (append-only register list), builtin.rs (core definitions), mod.rs (snapshot, apply, refresher); env override GW_SETTING__<GROUP>__<NAME>
- crates/gw-server/src/email/ - SMTP email: settings.rs (smtp.* definitions), transport.rs (staged check and send over lettre and rustls), outbox.rs (queue worker and retention job), templates.rs, status.rs (derived SMTP status), limiter.rs
- crates/gw-server/src/api/openapi.rs - OpenAPI document, spec route and route-versus-operation drift tests
- crates/gw-server/src/bin/gen_openapi.rs - writes web/src/lib/api/gen/openapi.json
- crates/gw-protocol/src/browser.rs - browser WebSocket and notification wire types; generated TypeScript in web/src/lib/protocol/gen/browser/
- crates/gw-protocol/src/{envelope,version,command,event,inventory,metrics,limits}.rs - Woven <-> server wire protocol (frame, handshake, commands, events, limits); generated TypeScript in web/src/lib/protocol/gen/woven/; tests/roundtrip.rs
- web/src/lib/api/gen/, web/src/lib/protocol/gen/ - generated and committed: openapi.json, schema.d.ts and ts-rs protocol types; regenerate with just gen
- crates/gw-server/src/audit/ - AuditSink, DbAuditSink (queue plus batch writer), diff and redaction, retention job
- crates/gw-server/src/cli_admin.rs - gw-server admin recovery commands (reset-password, reset-mfa)
- crates/gw-server/tests/support/ - shared integration test helpers: authz.rs (allow/deny/404 table runner), ws.rs (live WebSocket client), fake_idp.rs (in-process OIDC and OAuth provider), smtp.rs (fake SMTP server)
- crates/gw-server/src/http/ - SPA serving (embedded web/dist), security headers and CSP, direct TLS
- crates/gw-server/src/crypto/ - envelope encryption of secrets at rest, KEK location and creation, rotation, SecretStore
- crates/gw-server/src/database.rs - database open and migrate at startup, database readiness probe
- crates/gw-server/config/ - server.example.toml, the annotated config reference example
- dev/ - development-only config such as server.dev.toml (loopback, plain HTTP)
- crates/gw-woven - Woven host service: service, conn, state, exec, runtime, steamcmd, install, console, backup, files, update
- crates/gw-shim - per-server supervisor binary owning game stdio and console log; runtime IPC types shared with Woven
- crates/gw-testkit - fake Woven, helper binaries, test fixtures (dev only)
- fuzz/ - cargo-fuzz targets (separate workspace)
- web/ - React SPA (pnpm, Vite, TanStack Router/Query): src/{app,routes,features,components,lib,styles,test}, e2e/
- keys/ - release-signing.pub (minisign public key embedded in server and Woven), optional release-signing-next.pub
- packaging/ - linux/ (install.sh, polkit/), systemd/ (incl. gw-game@.service, gameweaver-update@.service), nfpm/, windows/ (install.ps1, nsis/), docker/, examples/ (reverse proxy configs for nginx, Caddy, HAProxy, Traefik)
- scripts/ - development, setup and human-run scripts (setup-dev, dev, screenshots, setup-gitlab-project, verify-release)
- scripts/ci/ - pipeline scripts shared with local runs (check, test, build, package, sign, release, codegen (gen.sh, check-codegen.sh))
- scripts/lib/ - shared shell and PowerShell helpers
- .gitlab-ci.yml, .gitlab/ci/ - pipeline split by concern
- .gitlab/merge_request_templates/ - merge request templates
- ci/image-pins.env - digest-pinned images for release jobs
- ci/tool-versions.env - pinned CI tool versions shared by the linux and windows preflights
- docs/ - human-only docs: user/, dev/ (conventions.md, adr/, security/, api.md, realtime.md), images/screenshots/, screenshots.md
- temp/ - agent scratch, plans, never committed
