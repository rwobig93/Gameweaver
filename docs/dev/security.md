# Security scanning

Scanner coverage, the gaps GitLab Free leaves, how the scheduled audit is set up, how secrets are encrypted at rest, how authentication and sessions work, and how authorization is enforced

## Threat model and residual risks

[security/threat-model.md](security/threat-model.md) maps every threat per trust boundary to its control, code and test, and lists the controls that still lack a test. [security/residual-risks.md](security/residual-risks.md) holds the open, proposed and accepted risks with the owner decisions behind them. [security/hardening-report.md](security/hardening-report.md) records the `systemd-analyze security` scores of the Linux units, what was tightened and the owner checks of the OS hardening. Update both when a control changes.

## Coverage

| Scanner | Covers | Runs | Job | Gate |
|---|---|---|---|---|
| Semgrep SAST (GitLab template) | web TypeScript and JavaScript | MR, main and develop pushes, web runs | `semgrep-sast` | `security:gate`, High and above |
| Secret Detection (GitLab template) | all files, recent history | MR, main and develop pushes, web runs | `secret_detection` | `security:gate`, any finding |
| clippy `-D warnings` | Rust code | MR, main and develop pushes | `lint:rust` | job fails |
| cargo-deny licenses, bans, sources | Rust dependencies | MR, main and develop pushes | `lint:rust` | job fails |
| cargo-deny advisories | Rust dependencies | daily schedule, main pushes, develop pushes (warning only) | `audit:cargo-deny` | job fails; `release:publish` needs it |
| osv-scanner | `Cargo.lock`, `web/pnpm-lock.yaml` | daily schedule, main pushes, develop pushes (warning only) | `audit:osv` | job fails; `release:publish` needs it |

## Gaps on GitLab Free

- SAST on Free is the basic Semgrep scan with a downloadable JSON report. Rust is covered only by GitLab Advanced SAST, which Free does not include, so Rust has no SAST. Compensation: clippy `-D warnings`, cargo-deny, and the fuzz and property tests.
- Secret Detection on Free produces the JSON report only.
- Dependency Scanning is Ultimate only. osv-scanner and cargo-deny replace it.
- There is no merge request security widget. `security:gate` reads the JSON reports and fails the pipeline, listing rule, file and line. It never prints the matched text.

## Scheduled advisory audit

Advisories change without a commit, so `audit:cargo-deny` and `audit:osv` run on the daily schedule as well as on code changes. They run in every `main` pipeline, where `release:publish` needs both, so a release is never published while a dependency has a known advisory. On `develop` pushes they run with `allow_failure: true` (a warning that shows a new advisory before the merge to `main`); merge requests skip them. The release dry run runs them too. The daily schedule fails when a security update is needed.

Create the schedule in the project (CI/CD, Schedules, New schedule):

1. Description: `Daily advisory audit`
2. Interval pattern: custom `0 5 * * *`, timezone UTC
3. Target branch: `develop`
4. Activate it, and create it as the project owner so failure emails go to the owner

A manual run of the schedule (Play) executes only the scheduled jobs (`audit:*`, `container:rescan`).

## Ignores

Every ignore needs a reason and an expiry date, and is reviewed when it lapses.

- `deny.toml`: `ignore = [{ id = "RUSTSEC-YYYY-NNNN", reason = "...", expiry = "YYYY-MM-DD" }]` under `[advisories]`
- `osv-scanner.toml`: a `[[IgnoredVulns]]` table with `id`, `effectiveUntil` and `reason`

An expired entry stops applying, so the finding returns and the audit fails.

## Secrets at rest

User-facing behaviour (key locations, backup, restore, rotation) is in [docs/user/security.md](../user/security.md). This section covers the design and the contract for code that stores secrets.

### Envelope encryption

| Piece | Choice | Why |
| --- | --- | --- |
| Cipher | AES-256-GCM from `aws-lc-rs` (`LessSafeKey`) | aws-lc-rs is already the only crypto provider ([ADR 0001](adr/0001-tls-crypto-provider.md)); a second AES implementation would add crates without adding safety |
| Randomness | keys and nonces from `getrandom` (the OS generator), never aws-lc's RNG | aws-lc zeroises its per-thread DRBG at process exit, and on Windows a thread still drawing from it then aborts the process (`0xC0000409`); `RandomizedNonceKey` draws from that RNG, so it is not used |
| Data key (DEK) | 32 random bytes per seal | a DEK encrypts one value, so random 96-bit nonces never repeat under a key |
| DEK wrap | AES-256-GCM under the KEK with a random nonce, stored as `nonce \|\| ciphertext \|\| tag` | rotation rewraps DEKs without decrypting values; one wrap per stored secret stays far below the 2^32 random-nonce limit |
| Binding | AAD = length-prefixed `table`, `row_id`, `column`; its SHA-256 is stored as `aad_hash` and also authenticates the DEK wrap | a sealed value copied to another row or column fails to open |
| Key id | first 8 bytes of a domain-separated SHA-256 of the KEK, hex | detects a wrong or rotated KEK without revealing it |
| KEK file | 64 hex characters on every OS; mode 0400 on Unix, protected DACL for `SYSTEM`, `Administrators` and the owner on Windows | a backed-up KEK restores on new hardware; the file permissions keep other local users out |

Rows live in `secrets(id, key_id, wrapped_dek, nonce, ciphertext, aad_hash, created_at)`; `secret_kek` records the active key id. Owning rows store `secrets.id`.

### aws-lc randomness on Windows

rustls handshakes and the self-signed certificate (rcgen) still draw from aws-lc's random generator. On Windows, aws-lc-sys 0.48.0 aborts the process (`0xC0000409`) in two known ways: a thread draws after the exit-time zeroisation has begun (related upstream issue [aws/aws-lc#3818](https://github.com/aws/aws-lc/issues/3818)), or the process's first draw runs while the CPU jitter entropy source fails its start-up checks (`tree_jitter_initialize_once`), which the library tests hit in about 1 run in 10 under parallel load. Mitigations: `main` shuts the tokio runtime down and joins its threads before returning, certificate generation runs on one thread that lives until the process exits, nothing on the blocking pool draws from aws-lc, and the certificate test runs in `tests/it/tls.rs`, away from the CPU-heavy library tests. The jitter abort can still hit the first handshake or the first certificate on a busy host; building aws-lc-sys with `AWS_LC_SYS_NO_JITTER_ENTROPY=1` removes it, seeding from the operating system generator instead. Builds set `AWS_LC_SYS_NO_JITTER_ENTROPY=1` in `.cargo/config.toml`, so aws-lc is compiled without CPU jitter entropy and seeds its DRBG from the OS generator; any build that bypasses the repository's cargo config (for example a container build from another directory) must set the same variable.

### Where the code lives

- `crates/gw-server/src/crypto/aead.rs` - AES-256-GCM key with `getrandom` nonces, and the random source for key material
- `crates/gw-server/src/crypto/envelope.rs` - seal, open and rewrap of one value; no I/O
- `crates/gw-server/src/crypto/kek.rs` - key material, KEK sources and lookup order, file creation (0400 on Unix, owner-only DACL on Windows)
- `crates/gw-server/src/crypto/mod.rs` - `SecretStore`, start-up key checks, rotation
- `crates/gw-common/src/acl.rs` - the only FFI for the owner-only file ACL; `gw-server` stays free of `unsafe`
- `crates/gw-db/src/repo/secrets.rs` - `SecretRepo`, ciphertext storage only

### Store a secret from a feature

Take the store from `AppState::secrets()` and bind every secret to the column that references it:

```rust
let binding = SecretBinding::new("servers", &server_id, "rcon_password_secret_id");
let secret_id = store.seal(&binding, &password).await?;
let password = store.open(&secret_id, &binding).await?; // secrecy::SecretString
```

To commit the secret with its owning row, seal first with `SecretStore::seal_row`, then call `SecretStore::insert_in` and the owner's `*_in` write inside one `Db::tx`. The closure passed to `Db::tx` cannot borrow from the caller, so move clones in; `SecretStore` is cheap to clone.

Delete the secret in the same transaction that deletes or replaces the owning row.

### Start-up checks

The server refuses to start when the KEK does not wrap every stored secret, when the KEK is missing but secrets exist, or when no KEK exists and none can be written. It generates a KEK only when the database holds no secrets. `secret_kek` tracks the active key id.

### Hygiene rules

- Key material is held in `zeroize` buffers and secret values in `secrecy::SecretString`; `Debug` for every secret-bearing type prints `[redacted]`.
- Decryption failures log the secret id, table and column, never ciphertext or plaintext.
- Never log a KEK, a DEK or an opened value, and never copy the KEK into `data_dir`.
- Draw key material and nonces with `getrandom`, not `aws_lc_rs::rand` or `RandomizedNonceKey`.

## Authentication and sessions

User-facing behaviour is in [docs/user/security.md](../user/security.md) and [docs/user/accounts.md](../user/accounts.md). This section covers the design and the contracts other features build on.

### Where the code lives

- `crates/gw-server/src/auth/mod.rs` - `AuthState` (shared per process), `AuthError`, `OpaqueToken`, timestamps
- `crates/gw-server/src/auth/password.rs` - Argon2id hashing on the blocking pool behind a semaphore, the dummy hash for unknown accounts, the password policy
- `crates/gw-server/src/auth/session.rs` - cookie policy, `Sessions`, the `CurrentSession` and `MaybeSession` extractors, `SessionHub`
- `crates/gw-server/src/auth/csrf.rs` - CSRF middleware for every state-changing `/api/` request
- `crates/gw-server/src/auth/throttle.rs` - in-memory token buckets with exponential backoff
- `crates/gw-server/src/auth/setup.rs` - setup token file and first-admin creation
- `crates/gw-server/src/auth/accounts.rs` - sign-in, password change, reset links, enable and disable
- `crates/gw-server/src/api/auth.rs` - the `/api/v1` routes
- `crates/gw-server/src/cli_admin.rs` - `gw-server admin ...` recovery commands
- `crates/gw-server/src/audit/` - `AuditSink`, `AuditEvent` (`mod.rs`), the durable `DbAuditSink` (`sink.rs`), field diffs and redaction (`diff.rs`), retention (`retention.rs`)
- `crates/gw-db/src/repo/users.rs`, `crates/gw-db/src/repo/sessions.rs` - accounts, reset tokens, the setup claim and sessions

### Decisions

| Concern | Choice | Why |
| --- | --- | --- |
| Password hash | Argon2id v19 PHC string, default m=64 MiB, t=3, p=1; floor m=19 MiB, t=2 enforced by config validation | OWASP floor; parameters travel with the hash so a changed config rehashes at the next sign-in |
| Unknown account | Verify against a dummy hash computed with the live parameters, and run the same pending-registration lookup as for an existing account (with an id no account has) | Sign-in timing does not reveal whether an account exists |
| Session id | 256 random bits in the cookie; only its SHA-256 is stored | A database copy cannot be replayed as cookies |
| Cookie | `__Host-gw_session`, `Secure; HttpOnly; SameSite=Lax; Path=/` when `public_url` is `https://`; `gw_session` without `Secure` on plain HTTP, flagged by `insecure_cookie` in `GET /api/v1/session` | `__Host-` blocks subdomain cookie injection; Lax keeps top-level OIDC callbacks working |
| Lifetimes | Idle 30 min, absolute 7 days, checked by string comparison of fixed-width UTC timestamps; `last_seen_at` is written at most once a minute | No per-request write storm on SQLite |
| Rotation | `rotate_in` replaces the id hash in place on password change; sign-in always creates a new session and deletes the one presented | Defeats fixation and keeps the absolute expiry |
| CSRF | `X-GW-CSRF: 1` on `POST`, `PUT`, `PATCH`, `DELETE` under `/api/`; a body must be `application/json`; `Origin`, when sent, must equal `public_url` (or the `Host` when unset); `Sec-Fetch-Site: cross-site` is refused | The custom header forces a CORS preflight the server never answers |
| Throttle | Per IP (IPv6 by /64): burst 5, one per 12 s. Per account, attempts in flight and failures: burst 10, one per minute. A violation blocks for the refill time doubled per repeat, capped at 15 min | Backoff instead of lockout, so an attacker cannot lock a victim out for long |
| Setup race | `setup_claim` has a singleton primary key inserted in the same transaction as the admin | Of two concurrent setups exactly one commits |
| Randomness | Tokens and salts come from the OS CSPRNG through `getrandom` | aws-lc's CPU jitter entropy setup can abort the process on Windows when it first runs under CPU load; secret-bearing values use the OS generator |

### Use the session from a feature

Take `CurrentSession` as a handler argument; it returns 401 without a valid session and caches the lookup for the request:

```rust
async fn handler(State(state): State<AppState>, current: CurrentSession) -> Result<Json<Value>, ApiError> {
    // current.user, current.session, current.key
}
```

`CurrentSession` only proves who the caller is. Permission checks go through `Authz`; see [Authorization](#authorization). `MaybeSession` tolerates anonymous callers and is only for `Policy::Public` routes such as sign-out.

### Revoke sessions

Anything that changes credentials or disables an account deletes the affected rows inside its own transaction with `SessionRepo::delete_for_user_in`, then calls `Sessions::published_user_revocation` after the commit. Role and grant changes never end, revoke or rotate a session; they apply live through the grant cache (see [Authorization](#authorization)). Long-lived connections subscribe with `state.auth.hub.subscribe()` and receive `SessionRevoked::{Session, User, Rotated}`. Revocations made by the recovery CLI run in another process and only reach the database, so connections must also re-check their session periodically.

### Throttle a new route

Call `state.auth.throttle.hit_ip(Scope::..., ip)` for every attempt, then reserve the account before checking the credential with `reserve_account(Scope::..., account)` (or `reserve_accounts` for several keys, such as account and session, all or nothing). The returned `Attempt` counts as a failure while the check runs: call `succeed()` on a right credential, `fail()` on a wrong one, and `release()` only when the credential was never judged (for example a database error). Dropping it unsettled keeps it counted. Never check the limit and record the failure in separate steps, because concurrent requests from many addresses all pass a read-only check. Take the address from the `ClientIp` extractor only, never from headers.

### Accept uploads

The CSRF middleware refuses `multipart/form-data` except under the prefixes in `MULTIPART_PREFIXES` in `auth/csrf.rs`. Upload routes add their prefix there.

### Audit

Call `state.auth.audit(AuditEvent::new(action, actor)...)` from a handler or service. Events never carry passwords, tokens or hashes.

- `DbAuditSink` (`audit/sink.rs`) is the server's sink. `record` writes the `gw_audit` log line and pushes onto a bounded queue (4096) that one writer task drains in batches of up to 128 rows per transaction, retrying a failed batch twice. A full queue drops routine events and counts them (`dropped()`); security events (`AuditEvent::is_security`: any non-success outcome and the `auth.`, `user.`, `role.`, `grant.`, `token.`, `mfa.`, `setting.` and `ip_rule.` prefixes) wait up to 2 s on a helper task instead. `shutdown()` flushes and stops the writer and runs before the database closes
- The recovery CLI runs in its own process and uses a `DbAuditSink` next to the stderr sink, flushed before exit, so its rows land in the same table
- `LogAuditSink` and `StderrAuditSink` remain for tests and tools without a database; `FanoutAuditSink` combines sinks
- Field changes go through `audit::diff::diff(entity, &before, &after)`. Secret fields are redacted by name: `ENTITY_SECRETS` lists them per entity type (add a line when an entity gets a secret field), and any field whose name contains `password`, `secret`, `token`, `hash`, `rcon`, `sealed` and similar is redacted regardless. The sink runs `diff::scrub` over `changes` again as a last defence. `diff::secret_changed(field)` builds the changes of a replaced secret when only the fact matters
- The request id is attached from a task-local set by `telemetry::request_context`; events created outside a request carry none
- Stored text is escaped (`escape_text`) and capped; the table has no CHECK on `actor_type` or `outcome`, schema changes are additive only (nullable columns or tables), and a trigger refuses `UPDATE`. `INSERT ... ON CONFLICT (id) DO NOTHING` lets a restore re-append rows
- The recovery CLI is stored as actor type `system` with display `local-cli`; unauthenticated callers use type `anonymous`
- Retention: `audit.retention_days` (default 365, `0` keeps everything), applied by `AuditRetention` (`audit/retention.rs`) at start and every 6 hours, recording `audit.purge`
- The route guard records `authz.denied` for every 403 from a route policy. Refusals raised inside handlers are audited with a specific action where they happen (for example `Rbac::refuse`); a handler that returns 403 itself should do the same
- `GET /api/v1/audit` (`api/audit.rs`, `audit.read`) pages with `cursor` (the last id, time-ordered `UUIDv7`); the repository is `gw-db/src/repo/audit.rs`

### Recovery CLI trust boundary

`gw-server admin` works on the database directly, so host access is the trust boundary: anyone with the config file, the data directory and database write access can take over any account, and with the KEK can also open every sealed secret, including second-factor secrets once they are stored. Password reset itself needs no KEK.

### Browser WebSocket

The WebSocket upgrade takes the session from the cookie only and never from the URL. Because browsers send cookies on cross-site WebSocket handshakes and cannot add the CSRF header, `Origin` must be present and equal the origin of `http.public_url` (the `Host` when unset), and `Sec-Fetch-Site: cross-site` is refused. A socket is bound to its session: sign-out, sign-out-everywhere, password change and account disable close it with code 4401; a rotated session id moves it to the new id; and each socket re-checks its session every 15 seconds without counting as session activity, so revocations made by the recovery CLI or another instance also close it. Messages and frames are limited to 64 KiB, a connection holds at most 64 subscriptions, 16 sockets per account and 1024 in total are admitted, inbound messages are rate limited, and idle sockets close after 60 seconds.

### Second factor (TOTP)

- The gate runs on every request in `rbac::routes` from live enrollment plus `EffectiveGrants.require_mfa`, so role changes apply without signing anyone out. Exempt routes use `Policy::Enrollment` or `Policy::SecondFactor`; logout is always allowed.
- Sessions record `mfa_satisfied`, `mfa_verified_at` and `mfa_enrollment_required`. A successful verification rotates the session id; confirming or disabling MFA ends the account's other sessions.
- TOTP secrets are 20 random bytes from `getrandom`, sealed through `SecretStore` and bound to `user_mfa.totp_secret_id`; a trigger removes orphaned secrets. Recovery codes are stored as domain-separated SHA-256 and compared in constant time.
- Replay protection is an atomic `last_used_step` update with one step of skew. Attempts are throttled with `Scope::Mfa` per address, account and session.
- Step-up asks only accounts with MFA for a verification within the last 10 minutes; `auth.stepup.*` writes need the Admin role plus a fresh code. Identity-provider sign-ins satisfy MFA only when the provider is trusted and its `amr` or `acr` claims match.
- Open WebSockets are closed with code 4403 when MFA becomes required; the session stays valid. `mfa.*` audit events are security events; gate refusals are not audited, to avoid flooding the log.
- Starting an enrollment (`POST /api/v1/me/mfa/totp/begin`) proves ownership of the account first. An account with a password must send it, checked with `Passwords::verify` under `hit_ip` and `reserve_account` on `Scope::PasswordChange`; a wrong or missing password is a 400 validation and a denied `mfa.enroll_begin` audit event. An account without a password needs `sessions.reauthenticated_at` within `REAUTH_MAX_AGE` (5 minutes), else 403 `reauth_required`. `reauthenticated_at` is set when a provider sign-in creates the session and by the provider re-authentication callback; `mfa_verified_at` does not count.

### API tokens

- Tokens look like `gw_<8-character id>_<43-character secret>` (256 bits from `getrandom`). Only the SHA-256 of the whole token is stored, compared in constant time and looked up by the id.
- On every request a token's grants are the owner's cached grants intersected with the token's scopes (`EffectiveGrants::restricted_to`); levels, ownership and Admin survive only when the scopes cover all their verbs. Grant changes apply live.
- Only `Authorization: Bearer` counts. Bearer requests skip the `X-GW-CSRF` header but keep the `Origin`, `Sec-Fetch-Site` and JSON checks; a request with both a bearer token and a session cookie is refused with 400 `ambiguous_credentials`; session-bound handlers answer 403 `session_required` to bearer requests.
- Minting and revoking need a browser session, the target-account ceiling and step-up (`tokens` group). Lifetimes are 1 to 365 days (default 90), with at most 50 active tokens per account.
- Failed bearer attempts are throttled per address (`Scope::Token`); the owner's account is never locked. Disabling an account revokes its tokens in the same transaction.
- Audit actions `token.create`, `token.revoke` and `token.auth` (denied) carry the token id, never the token.
- A token that keeps the owner's Admin role (its scopes cover every verb) is admin level: minting returns a `token_full_access` warning, token lists flag `admin_level`, and the `token.create` audit summary notes `admin_level`. Tokens still skip step-up; the UI must show the warning and ask for an acknowledgement.

### Account emails

- Reset, confirmation and invitation tokens are 256-bit OS-random, stored as SHA-256, single use and short-lived (30 minutes for an emailed reset, 24 hours for confirmation and email change, 7 days for an invitation), and travel only as sealed outbox secrets. Admin-issued and CLI reset links keep 1 hour.
- `POST /api/v1/auth/forgot` and `/auth/verify-email/resend` answer `202` before any lookup, whether or not the account exists, and are throttled per client address (`Scope::Mail`) and per target address (3 per 30 minutes, surplus dropped silently). Anonymous callers get the same answer when SMTP is not ready; Admins get `409 smtp_not_ready`.
- Invitations obey the grant ceiling when created and again when accepted, against the inviter's current verbs, and need a fresh second factor in the `users_roles` step-up group.
- An email change needs the password, applies only after the new address confirms, revokes the account's other sessions and notifies the old address.
- `POST /api/v1/auth/register` answers `404` while closed (setting off or `auth.sso_only` on) and otherwise `202` before any lookup, whether or not the name or address is taken. It is throttled per client (`Scope::Mail`) and per address (3 per 30 minutes, surplus dropped). The account is created in the background only when SMTP is verified and both are free, and nothing is mailed to an existing address. It has no roles and is blocked from signing in by a `pending_registrations` row; a blocked sign-in is verified like any other and answers and throttles as a wrong password. The pending-registration lookup runs on every sign-in, also for unknown names, so the existing and unknown paths make the same hash and database work. Confirming through `verify-email` clears the row, and `sessions.cleanup` removes accounts still pending after 24 hours. Enabling `auth.registration_enabled` is Admin-only and needs verified SMTP (`409 smtp_not_ready`).

## Authorization

User-facing behaviour is in [docs/user/permissions.md](../user/permissions.md). Every API route is deny by default: a route without a declared policy is refused, and a principal without a matching grant is refused.

### Where the code lives

- `crates/gw-server/src/rbac/catalog.rs` - the verb catalogue and entity levels; append new verbs here
- `crates/gw-server/src/rbac/routes.rs` - `Routes` builder, the route table and the guard middleware
- `crates/gw-server/src/rbac/policy.rs` - `Policy` per route and `decide`, the single allow, deny or hide decision
- `crates/gw-server/src/rbac/principal.rs` - `Principal`, `EffectiveGrants`, the `Authz` and `Authorized<V>` extractors
- `crates/gw-server/src/rbac/scope.rs` - `Scope`, `ScopeKind` and the `EntityLookups` registry
- `crates/gw-server/src/rbac/ceiling.rs` - the grant ceiling: nobody confers or acts beyond their own grants
- `crates/gw-server/src/rbac/cache.rs` - per-user grant cache with a TTL of at most 30 s and `invalidate`
- `crates/gw-server/src/rbac/manage.rs` - `Rbac`: role, assignment, grant and ownership changes, `grant_owner_in`, `Rbac::target_account`
- `crates/gw-server/src/api/roles.rs`, `crates/gw-server/src/api/grants.rs` - the `/api/v1` routes
- `crates/gw-db/src/repo/roles.rs`, `crates/gw-db/src/repo/grants.rs` - `roles`, `role_permissions`, `user_roles` and `grants`

### Decisions

| Concern | Choice | Why |
| --- | --- | --- |
| Route coverage | Modules return `Routes`, which records a `Policy` per method and path; the guard looks up `MatchedPath` and refuses (403, logged as an error) any route missing from the table. `tests/it/authz_routes.rs` compares the router's paths with the table | A forgotten check fails closed and fails a test |
| Check order | Disabled account, then Woven principal (never passes user verbs), then global verbs, then grants on the entity and its host, then deny | One function, `rbac::policy::decide`, behind every check |
| Not found or forbidden | The caller gets 404 when it cannot view the entity, 403 when it can view it but lacks the verb | Entity ids do not leak |
| Admin | The built-in Admin role; holders get every verb, including verbs added later, without stored rows. Replaces the `users.is_admin` column, which the RBAC migration copies into `user_roles` and drops | One mechanism for every permission check |
| Last Admin | Removing the Admin role or disabling an account locks the Admin role row, then refuses with 409 `last_admin` if no other enabled user account would hold it; service accounts do not count | Concurrent removals cannot both pass |
| Ceiling | `rbac::ceiling`: conferred verbs must be held by the actor at that scope; the Admin role and the Admin level need Admin (or ownership for the level); acting on another account needs a superset of its grants | Delegated managers cannot escalate or take over stronger accounts |
| Live changes | Role assignments, role edits and deletions, and global and entity grants never end, revoke or rotate a session; the writer drops the affected cache entries after its transaction commits, so the same session's next request is allowed or denied under the new grants. Open WebSockets re-authorize each subscription and every delivered event through the grant cache; role and grant changes apply to the next event and end only the affected subscriptions (`unsubscribed`), the user stays signed in and no session revocation is published. | Permission changes apply without signing anyone out; a session id carries no privileges because grants are resolved per request |
| Caching | `EffectiveGrants` load once per request, so a request already in flight finishes with the grants it started with. The cross-request cache keeps an entry at most 30 s (`cache::MAX_TTL`); every change made by this process drops it after the commit, and a load that overlaps an invalidation is not cached. Long-lived connections re-check grants through the cache instead of keeping the ones they started with. Every cache invalidation is also published on a change feed (`GrantCache::subscribe`) that wakes open sockets; `EventBus::access_changed` uses the same invalidation. A change written by another process is picked up when the cached entry expires (at most 30 seconds). | Immediate within one process; another server process on the same database applies a change at most 30 s after the commit |

### Protect a new route

Declare the route with its policy instead of calling `Router::route`:

```rust
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/servers", list, Policy::Authenticated)
        .post("/v1/servers/{id}/start", start, Policy::Scoped(&[Verb::ServerStart]))
}
```

- `Policy::Global(verb)` routes take `Authorized<verb::Name>`; the extractor checks the verb before the handler runs
- `Policy::Scoped(verbs)` routes take `Authz`, resolve the entity (404 if missing) and call `authz.authorize(verb, Some(&scope))`; servers pass `Scope::server(id).on_host(host_id)` so host grants apply
- List endpoints filter rows with `authz.can_view` or `authz.grants.verbs_at`
- New verbs go at the end of the `verbs!` list in `rbac/catalog.rs`, with the scopes and levels that include them
- A feature that creates an entity calls `rbac::manage::grant_owner_in` in the same transaction and registers an `EntityLookup` for its kind on `state.rbac.entities`
- A change that affects grants outside `Rbac` calls `rbac::cache::invalidate`
- When a handler takes `CurrentSession`, add its operation id to `openapi::SESSION_ONLY` so the OpenAPI document does not offer bearer auth for it.

### Act on another account

Endpoints that change another account (password reset, second-factor reset, session reset, disable, email change) call `Rbac::target_account(&authz, id, action, ip)` first. It returns 404 for an unknown account and 403 `grant_exceeds_actor`, audited as denied, when the actor's grants are not a superset of the target's.

## IP rules

User-facing behaviour, the settings and the recovery commands are in [docs/user/security.md](../user/security.md#limit-which-addresses-can-reach-gameweaver). This section covers where the filter sits and the decisions behind it.

### Where the code lives

- `crates/gw-server/src/http/ipfilter.rs` - `enforce` middleware, `RuleSet` and `Verdict`, `IpFilter` (rule snapshot, hit counters, failure log, clock), automatic blocks, settings, the refresher task (`start`)
- `crates/gw-server/src/client_ip.rs` - `ClientIpResolver` and `IpNet` (parsing, normalisation, containment)
- `crates/gw-server/src/api/ipfilter.rs` - `GET`, `POST /api/v1/ip-rules` and `DELETE /api/v1/ip-rules/{id}` (`settings.manage`), the lockout guard
- `crates/gw-server/src/cli_ip_rules.rs` - `gw-server ip-rules list|clear|allow`
- `crates/gw-db/src/repo/ip_rules.rs` - the `ip_rules` table
- `web/src/features/admin/ip-rules/` - the admin page

### Request path

`enforce` is the outermost layer after the security headers, request context, header redaction and trace span, and runs before the body limit, the CSRF check, routing, session lookup and the authorization guard (see [architecture.md](architecture.md#request-path-of-the-browser-listener)). It only sits on the browser listener; the Woven listener authenticates hosts by client certificate instead. With no rules stored, or `security.ip_rules.enabled` off, it passes every request without resolving the address.

### Client address behind a reverse proxy

`enforce` calls `AppState::client_ip.resolve(peer, headers)`, the resolver every other feature uses; it never reads forwarding headers itself. Only a peer inside `http.trusted_proxies` may name the client: the right-most `X-Forwarded-For` entry that is not a trusted proxy wins (`Forwarded: for=` when no `X-Forwarded-For` is present), so a client cannot prepend an address, and an unparsable entry keeps the proxy's address. Headers from any other peer are ignored and set `proxy_misconfigured` (the Admin banner, `setup.proxy_misconfigured` in `GET /api/v1/session`) with a warning in the log at most once a minute. Addresses are compared in canonical form, so an IPv4-mapped IPv6 peer matches IPv4 rules.

### Decisions

| Concern | Choice | Why |
| --- | --- | --- |
| Local exemption | A client passes every rule when its resolved address is loopback and no `X-Forwarded-For` or `Forwarded` header was sent | Keeps the host a recovery path; a same-host proxy missing from `trusted_proxies` forwards remote clients from loopback with a header, so they never count as local |
| Precedence | Local, then deny (manual or automatic), then allowlist mode; deny wins over allow | Deny by default: a deny can carve a range out of an allowed network, and no allow rule can lift a block |
| Missing peer address | Refused once any rule exists | Fail closed; production always attaches `ConnectInfo` |
| Refusal body | `403` with the generic `forbidden` code and message | Says nothing about the rules or the address |
| Mapped ranges | An IPv4-mapped IPv6 range with a prefix under 96 is rejected at parse time (`IpNet::from_str`, `IpNet::with_prefix`) | Peers are canonicalised to IPv4 before matching, so such a range could neither match its own address nor be read as IPv4 without widening it; rejecting never changes what a rule matches |
| Rule storage | One row per `(cidr, action)`, `cidr` normalised (host bits cleared, IPv4-mapped IPv6 as IPv4) | Equal ranges compare and deduplicate; matching never depends on how a range was typed |
| Rule cache | An `Arc<RuleSet>` snapshot swapped after every API change and every 10 s refresh, which also flushes hit counters and deletes expired manual rules and automatic rules expired more than a day ago | No database read per request; changes from the CLI process apply within one refresh; expiry is checked against the clock on each request, so it is exact |
| Automatic blocks | Login failures (wrong credentials or throttled) and refused registrations (`400`, `429`) are counted per address, IPv6 per /64, in a sliding window kept in memory (at most 50,000 addresses); the failure past the threshold upserts a deny for the address's `/32` or `/64` | Failures are counted in the API handlers after the sign-in throttle decided, so one place sees both; the per-/64 key matches the throttle's keying |
| Repeat offenders | The automatic row is kept for a day after it expires; a new block within that day doubles the last block's length, up to `security.autoblock.max_block_secs` | Persistent attackers get longer blocks without a separate history table |
| Exemptions from automatic blocks | Local clients and addresses covered by a manual allow rule; at most 10,000 live automatic blocks | Avoids blocking the operator's own network through a shared NAT; bounds memory and matching cost under a botnet |
| Lockout guard | Every API change is simulated against the caller's resolved address; a change that turns the caller from admitted to refused needs `confirm_lockout` and is audited as confirmed | The UI warns before the change applies; the server check covers API clients and races |
| Recovery | Local clients, `gw-server ip-rules` (database writes picked up on the next refresh) and `GW_SETTING__SECURITY__IP_RULES__ENABLED=false` | Each works when the others cannot: no shell on the host, no direct loopback access, or a damaged rule table |
| Audit | `ip_rule.create`, `ip_rule.delete`, `ip_rule.auto_block` (actor `system` `ip-autoblock`), `ip_rule.clear` (CLI); the `ip_rule.` prefix counts as security for the audit queue | Rule changes survive a full audit queue like other access-control changes |

An open browser WebSocket keeps the address it connected from and is closed with code 1008 (`address refused`) at its next periodic check (15 seconds) once a rule refuses that address (`http::ipfilter::refuses`, which does not count hits).

Creating or removing a rule needs a fresh second factor in the `users_roles` step-up group and notifies the Admins; changing any `security.*` setting needs the same and counts as security-relevant (admin notice, security audit flag). Requests from local clients are counted per minute over the last hour while rules are in effect (`IpFilter::local_bypassed`) and shown on the IP rules page, because a same-host proxy that sends no forwarding header makes every visitor local.

### Tests

- `crates/gw-server/src/http/ipfilter.rs` and `client_ip.rs` unit tests: precedence, expiry, normalisation, /64 keying, the failure window and doubling
- `crates/gw-server/tests/it/ip_rules.rs`: deny and allowlist enforcement before routing, spoofed forwarding headers from untrusted peers, trusted-proxy forwarding, the 21st failure creating a block that expires on time on a paused clock, the lockout guard, input validation, the CLI against a running refresher, and the `authz_cases` rows
- `crates/gw-server/tests/it/ip_rules_local_proxy.rs` (captures the log, nextest only): a forwarded request from loopback in allowlist mode is refused, raises `proxy_misconfigured` and logs the warning
- `crates/gw-db/tests/it/ip_rules_repo.rs`: `IpRuleRepo` conformance on both backends

## Background jobs

- There is no unauthenticated job dashboard: `GET /api/v1/jobs`, `POST /api/v1/jobs/{name}/run` and `PATCH /api/v1/jobs/{name}` all require the global `jobs.manage` verb.
- Manual starts (`job.run`, including refused ones) and setting changes (`job.update`) are audited with the actor and client address.
- Each job runs at most once at a time per process and, through a `job_locks` lease, across server instances.
- Run history is pruned after 30 days by the `jobs.prune` job.
- Run messages are single-line and capped at 500 characters; job error text is stored as-is, so jobs must not put secrets in errors.

## Runtime settings

- Sensitive settings are sealed through `SecretStore` and never appear in API responses (shown as `********`) or in audit changes.
- PATCH enforces `admin_only` and a per-key required verb (`updates.*` also needs `system.update`); a request with any refused key writes nothing.
- Settings forced by `GW_SETTING__` environment variables are read-only through the API (409 `setting_forced`), and an unknown or invalid override stops the server at start.
- Changes to `auth.*` and `net.*` settings notify the Admins; settings events carry keys only, never values.
- Every changed key is audited as `setting.update`, and `setting.*` events are security events that survive audit queue pressure.

## Content-Security-Policy

- Every response carries `default-src 'none'` with `script-src 'self'` and `style-src 'self'`; the policy is built in `crates/gw-server/src/http/headers.rs`.
- `style-src-elem 'self' 'unsafe-inline'` allows the inline `<style>` elements that Radix (react-remove-scroll-bar, Select viewport) and xterm.js inject; `style-src-attr 'none'` keeps inline `style` attributes blocked. Scripts never get `unsafe-inline`.
- Injected `<style>` rules cannot load anything from another host because `img-src` is `'self' data:`, `font-src` is `'self'`, `manifest-src 'self'` serves the web app manifest and everything else falls to `default-src 'none'`.
- No setting adds a host to the policy. Game images from Steam or an admin's link are fetched by the server, which serves its own copy ([game images](#game-images)).
- `web/e2e/csp-smoke.spec.ts` fails on any violation from these components under the exact policy.

## API document

`/api/openapi.json` requires a session unless `api.public_spec` is true. The document lists routes and field names, with no examples or secrets.

## Outbound email

- The SMTP password is a sealed runtime setting (`smtp.password`): masked in the API and redacted in the audit trail.
- Validate and test make the server connect to a host an Admin names. They require `settings.manage` plus the Admin role, are rate limited per account (test 5 and validate 10 per 10 minutes) and are audited. Connection failures return one fixed message with no refused, filtered or timeout distinction; sign-in and send failures show only the server's reply line. Private hosts are allowed so LAN relays work.
- The stored password is reused for an unsaved check only while the host, port, TLS mode and username match the saved ones.
- TLS: `starttls` is required with no downgrade, `implicit` is TLS from the first byte, and `insecure_plain` must be chosen explicitly. Certificates are verified against bundled public roots and the host name, with `aws-lc-rs` only.
- One-time tokens are sealed in the outbox, rendered at send time and deleted once the message is sent or has failed. Message bodies are never logged, template variables are escaped, links are built only from `http.public_url`, and control characters are stripped from subjects.
- A change to any `smtp.*` setting needs fresh MFA (the `secrets` step-up group) and notifies every Admin.
- Certificates are verified against the bundled public roots plus the optional Admin-only `smtp.ca_certificate` (PEM `CERTIFICATE` blocks only; keys and other items are refused on save; at most 64 KiB and 10 certificates; trusted for SMTP only). `smtp.trust_all_certificates` skips certificate and host name verification for `implicit` and `starttls`, so the relay is not authenticated; handshake signatures are still verified with `aws-lc-rs`. It logs a warning on every connection setup and is reported as `certificate_verification_off` by the SMTP status and validate endpoints. Changing either setting is an `smtp.*` change: fresh MFA (`secrets` step-up), Admin notification and a status reset, and both are part of the status digest.

## Outbound HTTP (SSRF policy)

Every server-side fetch made for a user goes through `gw_common::net::NetClient`. URLs must be `https` (`http` only for allowlisted hosts) without userinfo, and may be limited to caller hosts. Addresses are filtered at connect time inside the `reqwest::dns::Resolve` resolver, which returns only vetted addresses, so DNS rebinding cannot swap in a second answer; IP-literal URLs skip DNS and get the same rules from the URL check. Loopback, RFC 1918, CGNAT, unique-local and site-local addresses are private and allowed only through `net.allowed_private_hosts`; unspecified, link-local (including cloud metadata), documentation, benchmark, multicast, reserved and non-global IPv6 ranges are always refused, and IPv4-mapped, IPv4-compatible, NAT64 and 6to4 addresses are judged by the embedded IPv4 address. Allowlist name entries cover resolution and allow `http`; address and CIDR entries cover IP-literal URLs only. Redirects follow at most 3 hops, each re-checked; identity-provider requests (discovery, key set, token, profile) follow none, so a 3xx can never make the server resend a client secret or code, and discovery endpoints go through the same URL check. `64:ff9b:1::/48` (local-use NAT64) is always refused. System proxy variables are ignored; with an explicit proxy the filter sees only the proxy address. Timeouts are 10 seconds, bodies are capped per request, and TLS is rustls with the `aws-lc-rs` provider and the platform verifier.

Notification channels (`notifications/channels.rs`, `delivery.rs`, `webhook.rs`) use the same client: an Admin with `settings.manage` supplies the URL, so it is checked when saved (`check_destination`, plus the Discord host and path shape) and again by `NetClient` on every request, with no redirects (a 3xx is a failed delivery). The URL and the webhook signing secret are one sealed secret bound to the channel row; the API never returns them and the audit log records only that a field changed. Failure text on a channel is one of a fixed set of messages (blocked, timeout, connect, HTTP status) and never carries the URL, headers or reply body. A webhook is signed with HMAC-SHA-256 over `<timestamp>.<body>`; receivers should reject old timestamps. Email notifications go only to the address of the subscribed account once verified, and links use `http.public_url`, never the request host.

### Game images

`catalogue/images/` fetches the images of games: the defaults from Steam, and the links that holders of `game.manage` set.

- Every hop must be `https` without credentials or a port on an allowed host: Steam's image hosts for the defaults, `ui.allowed_image_hosts` for links. The guarded client follows no redirects by itself; `fetch.rs` follows at most 3 and applies the same rule to each
- `net.allowed_private_hosts` applies to links only; the requests for the defaults never reach a private address
- File names in Steam's answer are checked to stay below the folder of that app before they become an address
- A download is limited to 8 MiB, 8192 pixels per side and 16 megapixels. The format is decided by the content (PNG, JPEG or WebP), and the size is checked before any pixel is decoded (`media.rs`, shared with avatars)
- Every picture is encoded again as a JPEG, so metadata and trailing data are gone. The original bytes are never stored or served
- Files are named by the SHA-256 of their content below `game-images` in the data directory; a name from the database is checked to be a hash before it becomes a path
- All copies together take at most 512 MiB
- The route needs `game.view`, like the game itself, and answers with a fixed content type and `nosniff`

## Identity providers

- The browser flow uses PKCE `S256`, a state bound to the browser cookie (single use, 10 minutes, stored only as hashes), a nonce derived by HMAC from the cookie key and the state, and an exact redirect URI from `http.public_url`. Any failed callback consumes the state.
- ID tokens are accepted only with `RS256`, `ES256` or `EdDSA`, verified with `jsonwebtoken` on `aws-lc-rs` against a JWKS taken only from the issuer's discovery document (cached 1 hour, refetched on an unknown `kid` with a 30 second cooldown), with issuer, audience, expiry and nonce checks.
- Accounts are never linked by email. Auto-provisioning needs a verified, unused email and grants no default roles; group-to-role mapping touches only the mapped roles, never removes the sole enabled Admin, and applies live through the grant cache.
- Provider sign-ins create sessions only through `Sessions::create_with(.., SignIn::IdentityProvider { .. })`, so the MFA gate applies. A provider satisfies MFA only when it is trusted, names `required_amr` or `required_acr` (a provider with neither is refused and never counts) and the token's `amr` or `acr` matches; Re-authentication (`prompt=login`, `max_age=0`, `auth_time` within 5 minutes) is offered for every enabled OIDC or Google provider and proves presence, which unlocks second-factor enrollment; only a provider trusted for MFA whose token matches the required `amr` or `acr` also makes the second factor fresh. Discord and Spotify cannot force a re-login, so a fresh sign-in through them is the re-authentication.
- A generic OIDC `picture` claim is fetched only on the first sign-in of an account without an avatar, over https through the SSRF-guarded client, within the avatar size limit and re-encoded by `avatar::process`; failures never affect the sign-in.
- Client secrets are sealed through `SecretStore`, never returned and redacted from the audit log; credential changes (including `enabled`, `allow_auto_provision` and the MFA trust fields) need step-up (`secrets` group), mapping changes need the `users_roles` group, and every change notifies the Admins. `auth.sso_only` is a convenience, not a security boundary: the local form stays reachable with `local: true`.

## Woven PKI

User-facing steps are in [docs/user/install-woven.md](../user/install-woven.md). The server runs a private certificate authority that only Woven hosts and the Woven listener trust.

### Where the code lives

- `crates/gw-server/src/woven/ca.rs` - CA creation and loading, CSR validation, client and listener certificate issuance, `renewal_due`
- `crates/gw-server/src/woven/hosts.rs` - enrollment tokens, `authenticate_peer`, disable and delete with revocation, the token cleanup job
- `crates/gw-server/src/woven/enroll.rs` - the unauthenticated `/woven/v1/enroll` and peer-authenticated `/woven/v1/renew` routes, mounted on the Woven listener, not on `/api`
- `crates/gw-server/src/api/hosts_enroll.rs` - token creation, disable and delete under `/api/v1/hosts`
- `crates/gw-db/src/repo/{hosts,enroll_tokens,woven_certs}.rs` - `hosts`, `enroll_tokens`, `woven_ca` and `woven_certs`

### Decisions

| Concern | Choice | Why |
| --- | --- | --- |
| CA | ECDSA P-256, 10 years, path length 0, created on first start. The PKCS#8 key is sealed through `SecretStore` (binding `woven_ca`/`<id>`/`key`); it is opened only to sign and zeroized after use | The key never rests in plaintext and a database copy alone cannot sign |
| Fingerprint | Lowercase hex SHA-256 of the CA's SubjectPublicKeyInfo DER, 64 characters (`--ca-sha256`) | Survives re-issuing the CA certificate with the same key; checked against the stored value on every load |
| Tokens | 256-bit OS-random, shown once, stored only as SHA-256; 1 to 1440 minutes (default 30); at most 20 unused per account; consumed by a single conditional `UPDATE`, so two racing requests cannot both succeed | No plaintext at rest and no double use |
| Refusals | Wrong, used, expired and malformed tokens, and a disabled token creator, all get the same 401 `enrollment refused`; the attempt is audited as anonymous and denied | No oracle on token state |
| CSR | At most 8 KiB PEM; the key itself must be P-256 (uncompressed point, ECDSA-SHA256 signature) or Ed25519, whatever the signature algorithm claims; the signature must verify; the only requested extensions allowed are non-CA basic constraints, key usage and an EKU of client authentication alone. Requested names, other extensions and any CA request are refused | Only the public key is taken from the CSR; everything else in the certificate comes from the server |
| Client certificate | CN = host id, no SAN, 90 days starting 5 minutes back for clock skew, `clientAuth` only, key usage `digitalSignature`, random positive 128-bit serial recorded in `woven_certs` | One identity per host; serials let revocation work without a CRL |
| Listener certificate | Signed by the CA with a fresh key, SANs from `woven.public_host` (else the host of `http.public_url`) plus loopback, `serverAuth` only, one year, held in memory and reissued per process and at two thirds of its lifetime | A changed public host takes effect at the next start without a stored key |
| Peer check | After the TLS handshake the listener calls `authenticate_peer`: the serial must exist, belong to the host in the CN, be unrevoked and unexpired, and the host must exist and be enabled | A disabled or deleted host is refused at its next connection even though its certificate still chains |
| Renewal | `/woven/v1/renew` needs an authenticated peer and is allowed once two thirds of the current certificate's lifetime has passed (409 `renewal_not_due` before). The host's enabled state is re-checked in the issuing transaction. The previous certificate stays valid until it expires | A host cannot mint certificates at will; an in-flight renewal cannot outlive a disable |
| Revocation | Disable and delete set `revoked_at` on every certificate of the host in the same transaction, then announce the host id on `WovenState::subscribe_revocations`, which the session hub uses to close the live session | Immediate cut-off without CRLs or OCSP |
| Abuse limits | Enroll bodies are capped at 16 KiB; each client address gets 20 enroll attempts a minute, counted before the body is parsed. The address is the TCP peer; forwarded headers are ignored on the Woven listener | Bounded work for an unauthenticated endpoint |
| Step-up | Token creation and host deletion call `require_fresh_mfa(.., OperationGroup::Hosts)`; disabling is protective and does not | A stolen session cannot add or silently remove hosts |
| Logging | Tokens and CSR bodies never reach logs, audit summaries or error bodies; the request types redact them in `Debug` | `tests/it/hosts_enroll_logs.rs` checks this |

### Rotate the CA

The schema supports several trusted CAs at once: `woven_ca` rows that are not retired form the bundle returned as `ca_bundle_pem`, and exactly one is `active` (signs new certificates). There is no rotation command yet; the procedure is:

1. Insert a new CA row, not active, with its sealed key. Restart the server: the bundle now carries both CAs, and every enrollment and renewal hands hosts the two-CA bundle
2. Wait until every host has renewed at least once (at most 60 days with the 90-day lifetime), so every host trusts the new CA
3. In one transaction, clear `active` on the old CA and then set it on the new one (a unique index allows one active row), then restart. New client certificates and the listener certificate are signed by the new CA; old client certificates still chain to the old CA, which is still trusted
4. Wait until every certificate signed by the old CA has expired or been renewed (at most 90 days), then set `retired_at` on the old row and restart. Hosts drop it from their bundle at their next renewal

Woven pins the fingerprint only at enrollment; after that it trusts the bundle it was given, so the overlap is what keeps hosts connected. A compromised CA key cannot use this slow path: disable every host, retire the CA, start with a new CA and re-enroll the hosts with new tokens.

## Woven listener

The listener on `woven.bind` (`crates/gw-server/src/woven/listener.rs`) carries enrollment, renewal and the session WebSocket. The session protocol is in [protocol.md](protocol.md#sessions).

| Concern | Choice | Why |
| --- | --- | --- |
| TLS | TLS 1.3 only, ALPN `http/1.1`, aws-lc-rs; no plain HTTP or TLS 1.2 on the port | No downgrade path on the host channel |
| Client certificates | `WebPkiClientVerifier` over the CA bundle with `allow_unauthenticated()`: offered and verified, not required at TLS level | Enrollment must work before a host has a certificate |
| Route enforcement | A middleware runs `authenticate_peer` on every request that presented a certificate and attaches `WovenPeer`; `/woven/v1/ws` answers 401 without it, 503 when the check cannot run, and upgrades only to send `reject` `revoked` to a disabled or revoked host of this CA | Admission is checked per request against `hosts.enabled` and `woven_certs.revoked_at`, not just per handshake or resumed session |
| Revocation | The hub closes the live session when a host id is announced on `subscribe_revocations`, re-checks every session after a lagged announcement, every 5 minutes, and once right after a session registers | A disable takes effect immediately, and a revocation that races a connect is not missed |
| Listener certificate | Resolved per handshake from `WovenState::cached_server_identity`; an hourly task calls `server_identity()` to reissue it at two thirds of its life | Rotation without a restart |
| Connection limits | 256 pending handshakes, 10-second handshake timeout, 4096 established connections, 120 seconds without inbound bytes closes a connection, 30-second request timeout, 16 KiB bodies | Bounded work for unauthenticated peers |
| Diagnostics | An expired or not yet valid certificate is attributed to its host only after its chain verifies at a time inside its validity; other handshake failures are kept by peer address (last 64) | A forged certificate cannot write diagnostics for a host it names |
| Logging | Frame contents, certificates and keys are never logged; malformed frames are counted, not echoed | Frames can carry console output, file data and config secrets |
| Forwarded addresses | Ignored; the TCP peer is the client address | A forwarded header on this port could only be spoofed. With proxy passthrough every host shares the proxy's enrollment rate bucket |

### Woven channel tests

The trust model above is pinned by negative tests; a failing one blocks the merge. `crates/gw-server/tests/it/woven_security.rs` drives the real listener with the fake Woven from `crates/gw-testkit/src/fake_woven.rs` (forged certificates come from `crates/gw-testkit/src/pki.rs`) and lists in its module doc the cases proven elsewhere.

| Protection | Test |
| --- | --- |
| Used, expired, wrong and malformed tokens get one 401 body | `hosts_enroll.rs` `used_expired_wrong_and_malformed_tokens_get_the_same_401` |
| Refusals take the same time whatever the token state | `woven_security.rs` `refused_tokens_cost_the_same_time` |
| 20 enroll attempts a minute per address; forwarded headers do not reset it | `hosts_enroll.rs` `enrollment_is_throttled_per_address_and_bodies_are_capped`, `woven_security.rs` `forwarded_headers_do_not_reset_the_enrollment_limit` |
| A client certificate of another CA, or a self-signed copy of a host's certificate, fails the TLS handshake | `woven_listener.rs` `a_certificate_from_another_ca_is_refused`, `woven_security.rs` `a_self_signed_copy_of_a_host_certificate_is_refused_at_tls` |
| Disabled, revoked and deleted hosts are refused on reconnect; a disable ends the live session within a second | `woven_listener.rs` `disabled_and_revoked_hosts_get_reject_revoked`, `woven_security.rs` `disabling_a_host_ends_its_session_within_a_second_and_bars_reconnects` |
| Answers and server states for another host's work are dropped and audited | `woven_security.rs` `a_host_cannot_answer_for_or_report_on_another_hosts_work`, `woven_commands.rs` `answers_from_another_host_are_dropped_and_audited` |
| Oversized and binary frames, and more than 16 unknown or server-only frames, end only the sending session | `woven_security.rs` `bad_frames_end_only_the_sending_session` |
| A flood above the inbound rate disconnects only the flooding host | `woven_security.rs` `a_flood_disconnects_only_the_flooding_host` |
| An old protocol or release gets `update_required`, whatever release it claims | `woven_listener.rs` `a_protocol_mismatch_gets_update_required`, `woven_security.rs` `a_spoofed_release_does_not_pass_an_old_protocol` |
| Woven refuses a listener certificate that does not chain to the pinned CA or the stored bundle | `crates/gw-woven/tests/it/server_trust.rs` |

## Lifecycle security tests

The game life cycle (console and RCON, files, backups, SteamCMD, mods, schedules, the detached runtime) is pinned by tests that fail when a guard is removed. Per-route allow, deny and 404 rows live with each feature; the files below add the cross-feature and OS-level cases.

### Static guards

`crates/gw-woven/tests/it/static_guards.rs` scans the production code of `gw-woven` and `gw-shim` (comment lines, test files and everything after an inline `#[cfg(test)] mod` are skipped, so code placed after one is not scanned). Each guard lists the files that may use the construct with a reason; a new file fails the guard, and an entry without a match fails too. Add an entry only with a justification.

| Guard | Rule |
| --- | --- |
| Ambient filesystem | `std::fs` and `tokio::fs` only in the listed files; server directories go through `gw_common::paths::Confined` |
| Process creation | `Command::new` only in the listed launchers (isolation, `steamcmd/relay.rs`, `service/systemd.rs`, `metrics_server.rs`, `install/requirements.rs`); `gw-shim` only in `supervisor.rs` |
| No shell | no `"sh"`, `"/bin/sh"`, `"/bin/bash"`, `"bash -c"`, `"cmd /c"`, `.arg("-c")` or `.arg("/c")` |
| Secrets in formats | `Sensitive::expose()` never inside a log, `format!` or `write!` statement (the SteamCMD runscript line is the one listed exception); both `Sensitive` types print a fixed text |

### Tests

| Protection | Test |
| --- | --- |
| Hostile peers on the runtime IPC (malformed, truncated, misordered and Woven-only frames, a claimed launch of another server) close only their connection; a squatter never gets a proof | `crates/gw-woven/tests/it/lifecycle_security_ipc.rs` |
| Wrong pid, unit, creation time, MAC, unknown launch and an oversized frame | `crates/gw-woven/src/runtime/ipc_server.rs` tests |
| A runtime record whose process changed identity is never signalled | `runtime/native/tests.rs`, `runtime/native/step_tests.rs` |
| Hard-linked and foreign-owned files are refused by the file manager, log reads and backup creation (Linux and Windows) | `crates/gw-woven/tests/it/lifecycle_security_files.rs` |
| The game user cannot reach Woven state or SteamCMD files; SteamCMD never runs as the game user; polkit allows only `gw-game@<uuid>.service` and `-s1` to `-s3` | `crates/gw-woven/tests/it/lifecycle_security_packaging.rs` |
| Secrets in commands never reach `Debug` output | `crates/gw-woven/tests/it/lifecycle_security_secrets.rs` |
| A stranger reaches no console, RCON, file or backup route and queues nothing on the host; a revoked grant closes the console subscription and voids that account's transfer tokens; a deleted server voids its tokens; the password API never returns a value | `crates/gw-server/tests/it/lifecycle_security_access.rs` |
| Backup restore needs `server.backup` on source and target; orphans belong to their recorded owner and Admins | `crates/gw-server/tests/it/backups_api.rs` |
| A Steam account of another user is refused (422) and a dispatch after an ownership transfer fails with `steam_account_forbidden` without opening the password | `crates/gw-server/tests/it/steam_accounts_api.rs` |
| Passwords stay out of argv, environment and logs of SteamCMD; configuration passwords stay out of responses, stored commands and the log | `steamcmd/runner/tests.rs`, `crates/gw-server/tests/it/servers_config.rs` |
| Hostile paths and executables in definitions | `crates/gw-gamedef/tests/it/hostile_definitions.rs`, `launch.rs` tests |
| DNS rebinding and redirects to private addresses or unlisted hosts | `crates/gw-common/src/net/tests.rs`, `crates/gw-woven/src/install/tests.rs`, `catalogue_security.rs` |

The Windows named-pipe, hard-link and ownership cases run in `test:rust-windows` with the rest of these binaries.

### Isolation user (manual record)

Running a game or SteamCMD as the isolation user needs root and systemd, so no automated test does it in the default run (`crates/gw-shim/tests/it/systemd.rs` is root-only and covers the unit mechanics). After a change to the units or the isolation code, run them on a Linux host as root and record the result in the merge request: the game process runs as `gameweaver-game`, cannot read `backups_root`, `/var/lib/gameweaver-woven`, the SteamCMD runscript directory or sentry files, and SteamCMD runs as `gameweaver-steam` with its per-account home.

## Catalogue untrusted input

The catalogue reads input from Steam and its SteamCMD mirror, version-check hosts, an optional upstream catalogue, uploads, imported bundles and original exports. Definitions, overlays and placeholders are covered in [game-definitions.md](game-definitions.md); this section lists what is validated and which tests pin it.

| Input | Control | Test |
| --- | --- | --- |
| Paths in definitions, overlays and legacy exports | `gw_common::paths::validate_relative`: relative only, no `..`, drive, UNC, `:` (ADS), device names, trailing dots or spaces, control, format (bidi, zero width) and line separator characters, lookalikes of `.` `/` `\` `:`, 1024 bytes and 64 components; also applied to the Linux path when only Windows is used | `hostile_definitions.rs` `hostile_paths_are_refused_in_every_definition_field`, `catalogue_security.rs` `a_hostile_original_export_converts_without_unsafe_paths_or_leaks` |
| Launch interpreters, JVM options, environment | Interpreter enum allowlist, explicit JVM option allowlist (everything else, including `-XX:Flags` and `-D` class loader properties, is refused), denied environment names, `extra_args` and new resources admin-only | `hostile_definitions.rs` `only_allowlisted_interpreters_parse`, `jvm_options_outside_the_allowlist_are_refused`, `raw_args_need_an_admin_in_definitions_and_overlays` |
| Placeholder values | Per-context escaping or rejection (INI, JSON, XML, raw, argv, batch, env); secrets masked in `Debug` and absent from errors | `hostile_definitions.rs` placeholder tests |
| Version-check and upstream fetches | `gw_common::net::NetClient` for every request: https only, connect-time address vetting, 3 redirects each re-checked, per-game `allowed_download_hosts`, 5 MiB response cap, query strings never in errors | `catalogue_security.rs` `version_check_*`, `redirects_to_internal_targets_are_refused`, `dns_rebinding_gets_no_second_chance`, `the_upstream_refuses_internal_urls` |
| Bundles and portable documents | Size cap after decompression, strict parsing with unknown fields refused, per-game validation, `extra_args` stripped without `settings.manage`, one transaction | `catalogue_security.rs` `bundle_bombs_are_cut_off_at_the_cap`, `hostile_games_in_a_bundle_are_rejected_one_by_one` |
| Uploads | Server-generated UUID paths, file name kept as cleaned metadata, cap enforced while streaming, one current file | `catalogue_security.rs` `upload_filenames_are_metadata_and_never_paths`, `concurrent_set_current_calls_never_leave_two_current_files` |
| Authorization and CSRF | Every catalogue write is `game.manage` (profiles `profile.edit` or a grant); form content types and cross-site requests are refused; multipart only on the upload route | `catalogue_security.rs` `catalogue_routes_*`, `catalogue_writes_refuse_cross_site_form_posts`, `woven_downloads_are_denied_to_unrelated_hosts_and_games` |

### Fixed findings

Every finding of the review has a regression test; none is open. The suffix list for S4-7 is a small built-in list, not the full public suffix list.

| Id | Severity | Fix | Test |
| --- | --- | --- | --- |
| S4-1 | low | `validate_relative` refuses lookalikes of `.`, `/`, `\` and `:` (a targeted denylist, `gw_common::text::is_path_lookalike`; other non-ASCII names stay valid because game files use them) | `hostile_definitions.rs` `unicode_lookalike_paths_are_refused` |
| S4-2 | low | `validate_relative` refuses bidi, zero width and other Cf format characters and U+2028, U+2029 (`gw_common::text`) | `hostile_definitions.rs` `format_characters_in_paths_are_refused` |
| S4-3 | medium | JVM options are an explicit allowlist (memory, GC selection and tuning, encoding, module options); `-XX:Flags`, `-XX:VMOptionsFile`, `-XX:+Unlock...`, `-D` class loader, policy and library properties and every other option are refused | `hostile_definitions.rs` `dangerous_jvm_xx_and_property_options_are_refused` |
| S4-4 | low | denied environment names cover the loader, locale, allocator, interpreter and shell variables, the `BASH_FUNC_` and `_JAVA_` prefixes and `SYSTEMROOT`, `WINDIR`, `PROMPT`; `LD_LIBRARY_PATH` stays allowed on purpose | `hostile_definitions.rs` `loader_injection_environment_names_are_refused` |
| S4-5 | low | readiness regexes are compiled with a 1 MiB size limit, so repetition bombs are refused | `hostile_definitions.rs` `regex_repetition_bombs_are_refused` |
| S4-6 | low | INI, raw, argument and environment contexts reject U+0085, U+2028, U+2029 and Cf format characters in values and literals | `hostile_definitions.rs` `unicode_line_separators_are_rejected_in_line_contexts` |
| S4-7 | medium | `allowed_download_hosts` wildcards need two labels after `*.` and may not cover a known multi-label public suffix (`*.co.uk`, `*.github.io`) | `catalogue_security.rs` `download_host_wildcards_over_public_suffixes_are_refused` |
| S4-8 | low | `csv_cell` neutralises a formula after leading blanks and format characters | `catalogue_security.rs` `csv_cells_with_leading_blanks_cannot_start_a_formula` |
| S4-9 | low | upload file names lose Cf format characters | `catalogue_security.rs` `upload_filenames_lose_bidi_and_format_characters` |

## Update signing

Every update is verified on the device that installs it, by the component (server or Woven) and again by the privileged update helper. The panel only relays signed manifests and artifacts, so a compromised panel cannot push unsigned code. Key custody, rotation and the compromise playbook are in [release-keys.md](release-keys.md); the release flow is in [release.md](release.md#release-keys).

### Where the code lives

| Path | Role |
| --- | --- |
| `crates/gw-update/src/manifest.rs` | Manifest schema, scopes and kind-aware artifact keys |
| `crates/gw-update/src/keys.rs` | Embedded release keys (current and next), key IDs, `keys.json` statements |
| `crates/gw-update/src/verify.rs` | Signature, scope, replay, version, major-jump and floor checks |
| `crates/gw-update/src/trust.rs` | Anti-rollback trust state and `rollback_allowed` |
| `crates/gw-update/src/download.rs` | Size- and hash-checked staging |
| `crates/gw-update/src/swap.rs` | Binary swap and rollback, called only by the helper |
| `crates/gw-update/src/records.rs` | Update request, health and restore reports, helper state and published status |
| `crates/gw-update-helper/` | Privileged helper: spool rules, apply, health wait, rollback and recover, and `seed-package`, which verifies an installed package against a signed `SHA256SUMS` or bundle manifest before caching it as the rollback source ([ADR 0004](adr/0004-privileged-update-helper.md)) |
| `crates/gw-verify/` | Standalone checker for the install scripts |
| `keys/` | Committed public keys |

### Decisions

- Signatures are minisign 2 SLH-DSA-SHA2-128s (post-quantum), verified with `minisign-verify`. Detached `.minisig2` files are about 10.6 KB, so signature reads allow 16 KiB and manifests 1 MiB
- Every binary embeds two keys from `keys/`: the current release key and the next key. A missing next key is a compile error. The `test-keys` feature swaps in the test keys under `crates/gw-update/tests/fixtures/keys/` and is never enabled in release builds
- Verification order: size limits, signature by an embedded key that is not revoked, schema, scope, not older than the effective highest-seen version, newer than installed, at most one major version above the installed major, not below the effective floor. Manifests never expire and `released_at` is informational
- Two kinds of manifest share one schema and differ by `scope`: `release` (`manifest.json` and `manifest-github.json`, the same release with https URLs on GitLab and on GitHub) and `woven-bundle` (`woven-bundle.json` inside the server packages, bare file names). A server self-update accepts only `release`; a Woven update accepts both. `verify_bundle` checks the server's own bundle: `woven-bundle` scope and exactly the server's version
- Artifact keys are `<component>-<kind>-<target-triple>`, for example `woven-deb-x86_64-unknown-linux-musl`. Kinds must match the target OS (deb, rpm and tarball on Linux, zip and nsis on Windows). The helper selects the artifact with its root-owned `install-kind` file and its compiled target, never values from a request, so a server cannot make the helper apply a package of another kind
- Bundle-only entries `install-sh`, `install-ps1` and `verifier-<target>` let first installs fetch the scripts and checker from the server. `artifact_for` never returns them and a `release` manifest that lists them fails the schema check
- The server verifies its own bundle at start, in the background (`crates/gw-server/src/woven/bundle.rs`): it opens the bundle folder with the update helper's spool rules (no symbolic links, junctions or hard-linked files), checks `woven-bundle.json` with `verify_bundle` against the helper's revoked keys, then the size and SHA-256 of every listed file. Any failure makes the whole bundle invalid, so nothing is served or offered from it. Every download re-hashes the file through the open handle; a file changed since the check marks the bundle `bundle_changed` until restart. A folder not owned by root or Administrators, or writable by others, is a warning on the Updates page, not a refusal. Hosts, the helper and the install scripts verify the manifest and artifacts again themselves; the server's check only decides what it offers
- First-install downloads (`/woven/v1/install/files/{name}`, see [protocol.md](protocol.md)) are gated by a live enrollment token, admitted without consuming it and capped at 32 requests per token in `enroll_token_downloads`; every refusal is byte-identical to a refused enrollment so the route reveals nothing about tokens
- No update host is trusted or pinned: the signature decides, so the same rules hold for GitHub, GitLab and an address an admin sets. Every request is https, follows at most three redirects and checks each hop like the first address ([outbound policy](#outbound-http-ssrf-policy))
- A signature that does not match the manifest is fetched again once, both files together, because a release published between the two requests pairs files of two releases. A second mismatch is refused and alerts; so does a second fetch that fails, so cutting the connection cannot turn a refusal into a mere failed check. Unverified bytes are never used
- A release build checks GitHub first and asks GitLab only when GitHub gives no answer; a refused answer is final ([fallback address](#fallback-address-of-the-update-check)). An address set in `updates.manifest_url` is the only one asked
- Unknown artifact keys, http URLs, URLs with credentials, queries, fragments or dot segments, upper-case or short hashes, zero sizes and versions with build metadata fail the schema check

### Fallback address of the update check

Release builds have two addresses built in: `GW_UPDATE_MANIFEST_URL` (GitHub) and `GW_UPDATE_FALLBACK_MANIFEST_URL` (GitLab). The fallback adds availability and must not turn a refusal into an offer, so every outcome of the first address is either "no answer" or "refused" (`Miss` in `crates/gw-server/src/updates/check.rs`). Only "no answer" leads to the fallback. The dividing question: did the first address supply anything that a security rule turned down? If so, asking elsewhere would hide it.

| Outcome of the first address | Result | Why |
| --- | --- | --- |
| Name not found, connection refused or closed | No answer | Nothing was received |
| TLS failure, such as an untrusted certificate | No answer | The connection ends before any data. Somebody in the middle gains what blocking gives |
| Time limit reached (10 seconds per file while there is a fallback) | No answer | Nothing complete was received |
| HTTP error status, whatever the size of its page | No answer | 404 is normal while a release is not on GitHub yet. The status is read before the size limit applies |
| Body cut off | No answer | The part received is dropped unread. Same as blocking |
| Manifest arrives, its signature gives no answer | No answer | A manifest without a signature claims nothing and is dropped. Alerting would add nothing, because whoever can hold back the signature can hold back both files |
| Signature does not match, twice | Refused | The two files are fetched once more for a release published in between, from the same address |
| Signature does not match, then the second fetch brings nothing, is cut off or is refused | Refused | The mismatch stands, so cutting the connection cannot turn a refusal into "no answer" |
| Malformed or empty signature, unknown or revoked key, schema or scope error, replay, below the floor, major jump | Refused | Verification failed |
| Redirect or name that the outbound guard refuses, or more than three redirects | Refused | The address led to a forbidden destination, which no release host does |
| Manifest or signature over its size limit | Refused | It was an answer, and size is the first verification rule |
| Verified, not newer | Up to date | An answer. A withheld release looks the same (R11) |

- The fallback passes the same fetch rules, verification and trust state, and its refusals alert in the same way
- Releases reach GitLab before GitHub, so a fallback manifest older than a release that a check has already verified is refused as a replay. Otherwise blocking GitHub could swap a known release for an older one from a stale GitLab copy. A known release whose key has been revoked since does not count
- Somebody who blocks GitHub makes the server ask GitLab, which can offer only a signed release that passes every check. Somebody who alters its answers gets a refusal and an alert. Neither gains more than the withheld releases of R11, and withholding by blocking now takes both hosts
- A network that answers GitHub's name with a private or reserved address (a DNS filter) counts as refused and alerts. Set `updates.manifest_url` to the GitLab address there
- Never silent: the check result, the log and the API (`check.source`, `check.fallback_reason`) name the address that answered and why the first did not. When neither answers, one failure names both
- One update never mixes the hosts: it keeps the manifest it was started with and downloads from the addresses in it. A failed download stops before anything is changed and says what to do; it never switches host by itself

Tests: `crates/gw-server/tests/it/update_sources.rs`

### Trust state

- The trust state holds the highest manifest version and the highest `min_version_allowed` seen per signer key ID, revoked key IDs and failed versions. It is updated only from a fully verified manifest (`TrustState::record` takes a `Verified<Manifest>`)
- The authoritative copy lives only in the helper's root- or SYSTEM-only work dir. The service and Woven read the helper's published status (`status/<component>.json` next to the work dirs) for their own pre-checks; a compromised service can rewrite its copy, which only makes its own pre-checks wrong
- Effective highest-seen and floor are maxima over keys that are not revoked. Revoking a key drops every value it recorded, so versions a stolen key pushed up cannot lock out later releases, and the major-jump limit bounds how far it can push them before revocation
- `rollback_allowed` refuses a rollback target below the effective floor

### Key statements

A signed `keys.json` revokes an embedded key. It never adds trust: both keys it names must already be embedded, and the successor must be in a later slot than the revoked key. The signer must be the revoked key itself (planned retirement) or the successor (recovery after a compromise). A stolen current key can therefore retire itself but never revoke the next key.

```json
{"schema": 1, "product": "gameweaver", "revoke_key_id": "<current key ID>", "successor_key_id": "<next key ID>", "issued_at": "<RFC 3339 time>"}
```

### Update records

Records only grow optional fields and readers ignore unknown fields and accept newer `schema` numbers, because after a rollback an older binary reads records a newer one wrote. Attempt phases move `staged -> applied -> confirmed`, or on failure `applied -> restoring -> rolled_back` (`applied -> rolled_back` without a snapshot); a rollback action moves `staged -> restoring -> rolled_back` (`staged -> rolled_back` binary only). Any open phase may become `failed` and `staged` may become `interrupted`. `confirmed` and `rolled_back` need a health report for the expected version, and `rolled_back` after `restoring` needs a successful restore report for the same snapshot. Other jumps are refused.

### Install-time checker

`gw-verify` is the checker the install scripts run on hosts without minisign 2.0+.

- It depends only on `minisign-verify` and std (`crates/gw-verify/tests/it/deps.rs` guards this), forbids unsafe code and embeds the same two keys as `gw-update`
- CLI: `gw-verify verify <file> <signature>` and `gw-verify keys` (prints the version and both key IDs). There is no option for a key, key file or trusted comment, so a caller cannot point it at another key
- `verify` reads at most 1 MiB of the file (manifests and `SHA256SUMS`, never artifacts) and 16 KiB of the signature, and tries the current then the next key. Exit 0 prints the signer key ID; 1 means an invalid signature or a key that is not embedded; 2 means usage, I/O or size errors. Output never includes file contents
- It cannot see revocations, which live in the helper's trust state. The scripts trust a copy of it only through the SHA-256 stamped into them, so a server or registry that serves another binary cannot get it run
- Woven, the server and the helper never run it; they verify with `gw-update`
- `crates/gw-verify/tests/it/agree.rs` checks that both verifiers reach the same verdict and signer on every fixture

### Accepted risk

Manifests do not expire, so an attacker who can intercept the update fetch could withhold newer releases (freeze attack). TLS to the release hosts (GitHub by default, GitLab as the fallback) with system roots and the latest-known release date in the UI mitigate it; the owner accepted the risk for a self-hosted home app and confirmed it on 2026-12-25 for GitHub as the default. It is R11 in [residual-risks.md](security/residual-risks.md), with the other accepted risks of the update channel.
